//! One-shot saved Full access at the current server level's update barrier.
use super::*;
use horizon_client::chunk::Chunk;
use horizon_client::save::{ExistingFullRefusal, SaveDir};
use horizon_core::nbt::{JavaString, Tag};
use horizon_core::position::ChunkPos;
use horizon_core::ticks::SavedTick;
use mod_api::{
    ActiveEffect, BlockUpdateFlags, ExistingFullBlock, ExplosionInteraction, ExplosionSettings,
    LevelRef, SavedBlockEntityMarker, SavedBlockReadError, SavedBlockReplacement,
    SavedBlockReplacementEffect, SavedServerAttachmentGuard,
};
use std::{
    collections::VecDeque,
    sync::{Arc, Weak},
};

const MAX_WAITING: usize = 16;
const MAX_MARKER_BYTES: usize = 64 * 1024;
const MAX_SERVER_GUARD_FIELDS: usize = 8;
const MAX_PULSE_HALF_EXTENT: u8 = 8;
const RECEIPT_TICKS: u64 = 40;
type Result<T> = std::result::Result<T, SavedBlockReadError>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Residency {
    MaterialRead,
    Replacement,
    GuardedReplacement,
}

struct InstalledColumn {
    key: (i32, i32),
    entities: Vec<Tag>,
    initial_ticks: Option<(Vec<SavedTick>, Vec<SavedTick>)>,
}

#[derive(PartialEq)]
enum Request {
    Material,
    Replace {
        marker: SavedBlockEntityMarker,
        state: horizon_world::registry::BlockStateId,
        effect: Option<SavedBlockReplacementEffect>,
    },
}

impl Request {
    fn same_kind(&self, other: &Self) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }

    fn requires_running_tick(&self) -> bool {
        matches!(self, Self::Replace { effect, .. } if replacement_server_guard(effect.as_ref()).is_some())
    }
}

#[derive(Clone)]
enum Receipt {
    Material(ExistingFullBlock),
    Replace(SavedBlockReplacement),
}

struct Access {
    owner: &'static str,
    level: LevelRef,
    save: Weak<SaveDir>,
    pos: [i32; 3],
    expires: u64,
    request: Request,
    outcome: Option<Result<Receipt>>,
    observed: Option<u64>,
}

#[derive(Default)]
pub(super) struct SavedFullReads {
    reads: VecDeque<Access>,
    processing: bool,
}

impl SavedFullReads {
    fn prune(&mut self, now: u64) {
        self.reads.retain(|read| {
            read.expires >= now
                && read.observed.is_none_or(|tick| tick >= now)
                && read.save.strong_count() > 0
                && mod_api::__private::mod_dispatch_enabled(read.owner)
        });
    }

    fn enqueue(&mut self, work: Access, now: u64) -> Result<Option<Receipt>> {
        use SavedBlockReadError::{Busy, Stale};

        if let Some(index) = self.reads.iter().position(|entry| {
            entry.owner == work.owner
                && entry.level == work.level
                && entry.pos == work.pos
                && entry.request.same_kind(&work.request)
        }) {
            let entry = &mut self.reads[index];
            if !entry.save.ptr_eq(&work.save) {
                self.reads.remove(index);
                return Err(Stale);
            }
            if entry.request != work.request {
                return Err(Busy);
            }
            if let Some(result) = &entry.outcome {
                entry.observed = Some(now);
                return result.clone().map(Some);
            }
            return Ok(None);
        }
        if self.reads.len() + usize::from(self.processing) >= MAX_WAITING {
            return Err(Busy);
        }
        self.reads.push_back(work);
        Ok(None)
    }
}

impl Game<'_> {
    pub(super) fn level_materialize_saved_full_block(
        &mut self,
        level: LevelRef,
        pos: [i32; 3],
    ) -> Result<ExistingFullBlock> {
        let owner = self.saved_full_caller(level, pos)?;
        self.saved_full_reads.prune(self.ticks);
        if let Some(outcome) = self.saved_full_live_material(pos) {
            let read = self.saved_full_reads.reads.iter().position(|r| {
                r.owner == owner
                    && r.level == level
                    && r.pos == pos
                    && r.request == Request::Material
            });
            if let Some(read) = read {
                self.saved_full_reads.reads.remove(read);
            }
            return Ok(outcome);
        }
        match self.enqueue_saved_full(owner, level, pos, Request::Material)? {
            Some(Receipt::Material(material)) => Ok(material),
            None => Ok(ExistingFullBlock::Waiting),
            Some(Receipt::Replace(_)) => unreachable!("material query received a replacement"),
        }
    }

    pub(super) fn level_replace_owned_saved_full_block(
        &mut self,
        level: LevelRef,
        pos: [i32; 3],
        marker: &SavedBlockEntityMarker,
        state: horizon_world::registry::BlockStateId,
    ) -> Result<SavedBlockReplacement> {
        self.request_owned_saved_full_replacement(level, pos, marker, state, None)
    }

    pub(super) fn level_replace_owned_saved_full_block_with_effect(
        &mut self,
        level: LevelRef,
        pos: [i32; 3],
        marker: &SavedBlockEntityMarker,
        state: horizon_world::registry::BlockStateId,
        effect: SavedBlockReplacementEffect,
    ) -> Result<SavedBlockReplacement> {
        self.request_owned_saved_full_replacement(level, pos, marker, state, Some(effect))
    }

    fn request_owned_saved_full_replacement(
        &mut self,
        level: LevelRef,
        pos: [i32; 3],
        marker: &SavedBlockEntityMarker,
        state: horizon_world::registry::BlockStateId,
        effect: Option<SavedBlockReplacementEffect>,
    ) -> Result<SavedBlockReplacement> {
        use SavedBlockReadError::{Busy, ForeignAttachment};
        use SavedBlockReplacement::{Refused, Waiting};

        let owner = self.saved_full_caller(level, pos)?;
        if self.saved_full_reads.processing
            || !self.transactions.is_empty()
            || self.world.block_entities.defers_retirement()
        {
            return Err(Busy);
        }
        if marker.marker.namespace() != owner {
            return Err(ForeignAttachment);
        }
        if let Some(effect) = effect.as_ref() {
            use SavedBlockReplacementEffect::*;
            match effect {
                ZeroRadiusExplosion | GuardedZeroRadiusExplosion { .. } => {}
                AmbientLivingEffectThenZeroRadiusExplosion {
                    effect,
                    duration,
                    half_extent,
                    ..
                } if *duration > 0
                    && (1..=MAX_PULSE_HALF_EXTENT).contains(half_extent)
                    && mod_api::__private::effect_index(*effect)
                        .and_then(horizon_client_core::potions::effect_by_index)
                        .is_some() => {}
                _ => return Ok(Refused),
            }
        }
        if let Some(guard) = replacement_server_guard(effect.as_ref()) {
            if guard.attachment.namespace() != owner || guard.attachment.path().is_empty() {
                return Err(ForeignAttachment);
            }
            let mut encoded = mod_api::wire::Writer::new();
            encoded.limit(MAX_MARKER_BYTES);
            encoded.put(guard);
            if guard.expected_fields.is_empty()
                || guard.expected_fields.len() + guard.absent_fields.len() > MAX_SERVER_GUARD_FIELDS
                || encoded.error().is_some()
            {
                return Ok(Refused);
            }
        }
        let registry = self.pack.assets.registry;
        let carrier = marker.carrier.to_string();
        if marker.expected.is_empty()
            || registry.default_state(&carrier).is_none()
            || registry.state(state).is_none()
            || self.res.facts().get(state).name.as_ref() == carrier
        {
            return Ok(Refused);
        }
        let mut encoded = mod_api::wire::Writer::new();
        encoded.limit(MAX_MARKER_BYTES);
        encoded.put(&marker.expected);
        if encoded.error().is_some() {
            return Ok(Refused);
        }
        self.saved_full_reads.prune(self.ticks);
        let request = Request::Replace {
            marker: marker.clone(),
            state,
            effect,
        };
        match self.enqueue_saved_full(owner, level, pos, request)? {
            Some(Receipt::Replace(replacement)) => Ok(replacement),
            None => Ok(Waiting),
            Some(Receipt::Material(_)) => unreachable!("replacement received a material"),
        }
    }

    pub(super) fn level_cancel_owned_saved_full_block(
        &mut self,
        level: LevelRef,
        pos: [i32; 3],
    ) -> Result<bool> {
        let owner = self.saved_full_caller(level, pos)?;
        if !self.transactions.is_empty() || self.world.block_entities.defers_retirement() {
            return Err(SavedBlockReadError::Busy);
        }
        self.saved_full_reads.prune(self.ticks);
        let save = Arc::downgrade(&self.save);
        let requests = &mut self.saved_full_reads.reads;
        let index = requests.iter().position(|work| {
            work.owner == owner
                && work.level == level
                && work.pos == pos
                && work.save.ptr_eq(&save)
                && work.request != Request::Material
                && work.outcome.is_none()
        });
        Ok(index.is_some_and(|index| requests.remove(index).is_some()))
    }

    fn saved_full_caller(&self, level: LevelRef, pos: [i32; 3]) -> Result<&'static str> {
        use SavedBlockReadError::{InvalidPosition, Stale, Unavailable};

        let owner = mod_api::content::crash::current_native_mod()
            .filter(|owner| mod_api::__private::mod_dispatch_enabled(owner))
            .ok_or(Unavailable)?;
        if !self.level_handle_current(level) {
            return Err(Stale);
        }
        if !self.level_in_place(level) || self.world_root.as_os_str().is_empty() {
            return Err(Unavailable);
        }
        let [x, y, z] = pos;
        if !native_level_refs::chunk_in_world([x >> 4, z >> 4]) || !self.world.shape.contains_y(y) {
            return Err(InvalidPosition);
        }
        Ok(owner)
    }

    fn enqueue_saved_full(
        &mut self,
        owner: &'static str,
        level: LevelRef,
        pos: [i32; 3],
        request: Request,
    ) -> Result<Option<Receipt>> {
        self.saved_full_reads.enqueue(
            Access {
                owner,
                level,
                save: Arc::downgrade(&self.save),
                pos,
                expires: self.ticks.saturating_add(RECEIPT_TICKS),
                request,
                outcome: None,
                observed: None,
            },
            self.ticks,
        )
    }

    fn saved_full_live_material(&self, [x, y, z]: [i32; 3]) -> Option<ExistingFullBlock> {
        self.world.is_loaded_at(x, y, z).then(|| {
            let state = self.world.block(x, y, z);
            ExistingFullBlock::Present(self.res.facts().get(state).name.to_string())
        })
    }

    /// Normal streaming wins first. Process at most one queued access per level
    /// pass, outside mod callbacks and before block/entity simulation.
    pub(super) fn run_saved_full_read(&mut self) {
        if self.saved_full_reads.reads.is_empty()
            || self.saved_full_reads.processing
            || self.lan_acting.is_some()
            || !self.transactions.is_empty()
        {
            return;
        }
        let current_save = Arc::downgrade(&self.save);
        let dimension = self.dim.key();
        let running = self.level_pass.running == Some(true);
        let here =
            |read: &Access| read.level.dimension() == dimension && read.save.ptr_eq(&current_save);
        if !running {
            // The server tick counter still advances during freeze. Keep
            // guarded work ready for the first step and keep an unobserved
            // partial pulse receipt from being lost between steps.
            let level = self.level(self.dim.id());
            for read in &mut self.saved_full_reads.reads {
                let unobserved_pulse = read.observed.is_none()
                    && matches!(
                        &read.outcome,
                        Some(Ok(Receipt::Replace(SavedBlockReplacement::PreEffectOnly)))
                    );
                if here(read)
                    && Some(read.level) == level
                    && read.request.requires_running_tick()
                    && (read.outcome.is_none() || unobserved_pulse)
                {
                    read.expires = self.ticks.saturating_add(RECEIPT_TICKS);
                }
            }
        }
        self.saved_full_reads.prune(self.ticks);
        let Some(index) = self.saved_full_reads.reads.iter().position(|r| {
            here(r) && r.outcome.is_none() && (running || !r.request.requires_running_tick())
        }) else {
            return;
        };
        let mut read = self.saved_full_reads.reads.remove(index).unwrap();
        self.saved_full_reads.processing = true;
        let outcome = if !self.level_in_place(read.level) {
            Err(SavedBlockReadError::Stale)
        } else {
            self.finish_saved_full_access(&read)
        };
        if !matches!(outcome, Err(SavedBlockReadError::Busy)) {
            read.outcome = Some(outcome);
        }
        self.saved_full_reads.processing = false;
        self.saved_full_reads.reads.push_back(read);
    }

    fn finish_saved_full_access(&mut self, work: &Access) -> Result<Receipt> {
        use SavedBlockReadError::Unavailable;
        use SavedBlockReplacement::Changed;

        let Access {
            level,
            pos,
            request,
            ..
        } = work;
        match request {
            Request::Material => self
                .with_saved_full_columns(
                    *level,
                    *pos,
                    Residency::MaterialRead,
                    |_, _| Ok(true),
                    |game| game.saved_full_live_material(*pos).ok_or(Unavailable),
                )
                .map(|found| Receipt::Material(found.unwrap_or(ExistingFullBlock::Absent))),
            Request::Replace {
                marker,
                state,
                effect,
            } => {
                let carrier = marker.carrier.to_string();
                let server_guard = replacement_server_guard(effect.as_ref());
                if !self.matches_server_attachment(server_guard)? {
                    return Ok(Receipt::Replace(Changed));
                }
                let residency = if server_guard.is_some() {
                    if self.world.is_loaded_at(pos[0], pos[1], pos[2])
                        && !self.matches_live_full_replacement(
                            work,
                            &carrier,
                            marker,
                            server_guard,
                        )?
                    {
                        return Ok(Receipt::Replace(Changed));
                    }
                    Residency::GuardedReplacement
                } else {
                    Residency::Replacement
                };
                self.with_saved_full_columns(
                    *level,
                    *pos,
                    residency,
                    |game, chunk| {
                        game.matches_saved_full_marker(chunk, *pos, &carrier, marker, residency)
                    },
                    |game| {
                        game.replace_owned_full_block(
                            work,
                            &carrier,
                            marker,
                            *state,
                            effect.as_ref(),
                        )
                    },
                )
                .map(|found| Receipt::Replace(found.unwrap_or(Changed)))
            }
        }
    }

    fn matches_saved_full_marker(
        &self,
        chunk: &Chunk,
        pos: [i32; 3],
        carrier: &str,
        marker: &SavedBlockEntityMarker,
        residency: Residency,
    ) -> Result<bool> {
        let [x, y, z] = pos;
        if self
            .res
            .facts()
            .get(chunk.block(x & 15, y, z & 15))
            .name
            .as_ref()
            != carrier
        {
            return Ok(false);
        }
        let Some((_, entry)) = chunk.saved.as_ref().and_then(|saved| {
            saved
                .block_entity_attachments
                .iter()
                .find(|(at, _)| *at == (x, y, z))
        }) else {
            return Ok(false);
        };
        if !matches_owned_marker(entry, marker)? {
            return Ok(false);
        }
        let would_read_unloaded_neighbour = residency == Residency::Replacement
            && horizontal_neighbours(x, z).into_iter().any(|(nx, nz)| {
                (nx >> 4, nz >> 4) != (chunk.x, chunk.z) && !self.world.loaded(nx, nz)
            });
        if !chunk.entities.is_empty() || would_read_unloaded_neighbour {
            // Dormant entity admission is separate from terrain residency.
            // Unguarded requests retain their single-column behavior.
            return Err(SavedBlockReadError::Unavailable);
        }
        Ok(true)
    }

    fn matches_live_full_replacement(
        &self,
        work: &Access,
        carrier: &str,
        marker: &SavedBlockEntityMarker,
        server_guard: Option<&SavedServerAttachmentGuard>,
    ) -> Result<bool> {
        use SavedBlockReadError::{Busy, Stale, Unavailable};

        if !work.save.ptr_eq(&Arc::downgrade(&self.save)) || !self.level_in_place(work.level) {
            return Err(Stale);
        }
        if !mod_api::__private::mod_dispatch_enabled(work.owner) {
            return Err(Unavailable);
        }
        let pos = work.pos;
        let [x, y, z] = pos;
        let column = (x >> 4, z >> 4);
        let neighbouring_columns = horizontal_neighbours(x, z).map(|(x, z)| (x >> 4, z >> 4));
        if !self.transactions.is_empty()
            || self.world.carrier_fences.locks_cell(&pos)
            || self.world.block_entities.defers_retirement()
            || self.world.loaded_entities.iter().any(|(key, tags)| {
                !tags.is_empty() && (*key == column || neighbouring_columns.contains(key))
            })
        {
            return Err(Busy);
        }
        if !self.world.is_loaded_at(x, y, z)
            || !self.matches_server_attachment(server_guard)?
            || self
                .res
                .facts()
                .get(self.world.block(x, y, z))
                .name
                .as_ref()
                != carrier
        {
            return Ok(false);
        }
        let key = (x, y, z);
        let Some(entry) = self
            .world
            .block_entities
            .get(&key)
            .and_then(|_| self.world.block_entities.attachments(key))
        else {
            return Ok(false);
        };
        matches_owned_marker(entry, marker)
    }

    fn matches_server_attachment(
        &self,
        guard: Option<&SavedServerAttachmentGuard>,
    ) -> Result<bool> {
        let Some(guard) = guard else {
            return Ok(true);
        };
        let value = self
            .level
            .server_attachments
            .persisted_value(guard.attachment.namespace(), guard.attachment.path())
            .map_err(|_| SavedBlockReadError::ReadFailed)?;
        Ok(value.is_some_and(|current| {
            guard
                .expected_fields
                .iter()
                .all(|(field, expected)| current.get(field) == Some(expected))
                && guard
                    .absent_fields
                    .iter()
                    .all(|field| !current.contains_key(&JavaString::from(field.as_str())))
        }))
    }

    fn replace_owned_full_block(
        &mut self,
        work: &Access,
        carrier: &str,
        marker: &SavedBlockEntityMarker,
        state: horizon_world::registry::BlockStateId,
        effect: Option<&SavedBlockReplacementEffect>,
    ) -> Result<SavedBlockReplacement> {
        use SavedBlockReplacement::{Applied, Changed, PreEffectOnly, Refused};
        use SavedBlockReplacementEffect::AmbientLivingEffectThenZeroRadiusExplosion;

        let level = work.level;
        let pos = work.pos;
        let center = pos.map(f64::from);
        let server_guard = replacement_server_guard(effect);
        let current = |game: &Self| -> Result<bool> {
            Ok(
                game.matches_live_full_replacement(work, carrier, marker, server_guard)?
                    && (server_guard.is_none()
                        || horizontal_neighbours(pos[0], pos[2])
                            .into_iter()
                            .all(|(x, z)| game.world.loaded(x, z))),
            )
        };
        if !current(self)? {
            return Ok(Changed);
        }
        let attempted_pulse = if let Some(AmbientLivingEffectThenZeroRadiusExplosion {
            effect,
            duration,
            amplifier,
            half_extent,
            ..
        }) = effect
        {
            let extent = f64::from(*half_extent);
            let entities = self
                .level_entities_in(
                    level,
                    center.map(|x| x - extent),
                    center.map(|x| x + extent),
                )
                .ok_or(SavedBlockReadError::Unavailable)?;
            let pulse = ActiveEffect::new(
                *effect,
                i32::from(*duration),
                i32::from(*amplifier),
                true,
                true,
                true,
            );
            for entity in entities {
                if self.entity_level(entity) == Some(level)
                    && let Some(living) = self.living(entity)
                {
                    // The normal applicability listener can change the
                    // installation before the effect reaches the entity.
                    self.living_add_effect_if(living, &pulse, |game| current(game) == Ok(true));
                    if current(self) != Ok(true) {
                        return Ok(PreEffectOnly);
                    }
                }
            }
            true
        } else {
            false
        };
        // Exact live compare-and-set. This is already outside the caller's
        // transaction and uses the same mutation path as LevelRef::set_block.
        let changed = self.level_set_block(
            level,
            pos,
            state,
            BlockUpdateFlags::CLIENTS | BlockUpdateFlags::NEIGHBORS,
        );
        if changed != Ok(true) {
            return Ok(if attempted_pulse {
                PreEffectOnly
            } else {
                Refused
            });
        }
        if effect.is_some() {
            let _ = self.level_explode(
                level,
                None,
                center,
                0.0,
                false,
                ExplosionInteraction::Block,
                ExplosionSettings::default(),
            );
        }
        Ok(Applied)
    }

    fn with_saved_full_columns<T>(
        &mut self,
        level: LevelRef,
        pos: [i32; 3],
        residency: Residency,
        accept_saved: impl Fn(&Self, &Chunk) -> Result<bool>,
        apply: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<Option<T>> {
        use SavedBlockReadError::{Busy, ReadFailed, Unavailable};

        let [x, y, z] = pos;
        let target = (x >> 4, z >> 4);
        let guarded = residency == Residency::GuardedReplacement;
        let mut cols = Vec::new();
        if !self.world.is_loaded_at(x, y, z) {
            cols.push(target);
        }
        if guarded {
            for (nx, nz) in horizontal_neighbours(x, z) {
                let neighbour = (nx >> 4, nz >> 4);
                if neighbour != target && !self.world.loaded(nx, nz) {
                    cols.push(neighbour);
                }
            }
        }
        if cols.is_empty() {
            return apply(self).map(Some);
        }
        self.lan_update_streaming();
        if self.world.block_entities.defers_retirement()
            || cols.iter().any(|&key| self.streaming.owns_full_column(key))
        {
            return Err(Busy);
        }

        let save = Arc::clone(&self.save);
        let revision = save.saved_block_revision();
        let mut chunks = Vec::with_capacity(cols.len());
        for key in cols {
            let Some(prepared) = save
                .load_existing_full(
                    ChunkPos::new(key.0, key.1),
                    self.pack.assets.registry,
                    world_biomes!(self),
                )
                .map_err(|error| {
                    log::warn!("Horizon: cannot prepare saved full column {key:?}: {error}");
                    ReadFailed
                })?
            else {
                return if key == target {
                    Ok(None)
                } else {
                    Err(Unavailable)
                };
            };
            let chunk =
                match prepared.claim(&save, |at| self.world.chunks.contains_key(&(at.x, at.z))) {
                    Ok(Some(chunk)) => chunk,
                    Ok(None) => continue,
                    Err(ExistingFullRefusal::Stale) => return Err(Busy),
                    Err(ExistingFullRefusal::LegacyEntities) => return Err(Unavailable),
                    Err(ExistingFullRefusal::Read(_)) => return Err(ReadFailed),
                };
            if key == target && !accept_saved(self, &chunk)? {
                return Ok(None);
            }
            if guarded && !chunk.entities.is_empty() {
                return Err(Unavailable);
            }
            chunks.push(chunk);
        }
        if guarded && save.saved_block_revision() != revision {
            return Err(Busy);
        }

        // As with an ordinary ChunkLoad callback, old saved mobile entities
        // have not joined yet. Keep their exact entity-region record untouched
        // unless ownership transfers to ordinary residency.
        // An explicit save-all from either callback might see this temporary
        // terrain without its dormant mobile entities. Use the same save refusal
        // as the game's other incomplete entity visibility passes.
        let _save_pass = horizon_client::join_seq::visibility::PassLease::enter();
        let mut installed = Vec::with_capacity(chunks.len());
        for mut chunk in chunks {
            let key = (chunk.x, chunk.z);
            installed.push(InstalledColumn {
                key,
                entities: std::mem::take(&mut chunk.entities),
                initial_ticks: None,
            });
            self.streaming
                .install_saved_full_column(&mut self.world, chunk);
            self.world.entities_pending.insert(key);
        }
        self.sync_tick_chunks();
        if guarded {
            for column in &mut installed {
                column.initial_ticks = Some(self.saved_full_column_ticks(column.key));
            }
        }
        for column in &installed {
            let (x, z) = column.key;
            if guarded && (!self.level_in_place(level) || !Arc::ptr_eq(&save, &self.save)) {
                return Err(SavedBlockReadError::Stale);
            }
            self.native_chunk_load(self.dim.id(), [x, z], false);
        }
        let outcome = apply(self).map(Some);
        if guarded && (!self.level_in_place(level) || !Arc::ptr_eq(&save, &self.save)) {
            return outcome;
        }
        if let Err(error) = self.finish_saved_full_columns(level, installed)
            && residency == Residency::MaterialRead
        {
            return Err(error);
        }
        outcome
    }

    fn finish_saved_full_columns(
        &mut self,
        level: LevelRef,
        installed: Vec<InstalledColumn>,
    ) -> Result<()> {
        use SavedBlockReadError::{ReadFailed, Unavailable};
        // A load listener can add a viewed area or move an ordinary player.
        // Refresh the ordinary stream's ranges before deciding who owns each column.
        self.lan_update_streaming();
        let mut retiring = Vec::with_capacity(installed.len());
        let mut relight = HashSet::new();
        for column in installed {
            let key = column.key;
            let guarded = column.initial_ticks.is_some();
            let light_pending = self.world.light_edits.iter().any(|(pos, _, _)| {
                let source = (pos.0 >> 4, pos.2 >> 4);
                source == key
                    || (guarded && source.0.abs_diff(key.0) <= 1 && source.1.abs_diff(key.1) <= 1)
            }) || (guarded && self.world.dirty_light.contains(&key));
            if light_pending {
                relight.insert(key);
                // A neighbouring write can invalidate previously saved light
                // even when this column's own blocks still match the disk.
                if guarded && self.world.chunks.get(&key).is_some_and(|chunk| chunk.lit) {
                    self.world.modified.insert(key);
                }
            }
            if column
                .initial_ticks
                .as_ref()
                .is_some_and(|initial| *initial != self.saved_full_column_ticks(key))
            {
                // Scheduling alone does not mark the terrain dirty. Keep the
                // ticks even if ordinary residency adopts this column.
                self.world.modified.insert(key);
            }
            if self.streaming.owns_full_column(key)
                || self.world.block_entities.defers_retirement()
                || self.saved_full_column_has_entities(level, key)
            {
                if !column.entities.is_empty() {
                    self.world.queue_entity_nbt(key, column.entities);
                }
            } else {
                retiring.push(column);
            }
        }
        if retiring.is_empty() {
            return Ok(());
        }

        let dirty: Vec<_> = retiring
            .iter()
            .map(|column| column.key)
            .filter(|key| self.world.modified.remove(key))
            .collect();
        if !dirty.is_empty() {
            let mut saved =
                self.with_entities(dirty.iter().filter_map(|key| self.world.chunks.get(key)));
            for chunk in &mut saved {
                if relight.contains(&(chunk.x, chunk.z)) {
                    // This brief load retires before the next ordinary lighting
                    // pass. Never write old light as ready alongside new blocks.
                    Arc::make_mut(chunk).lit = false;
                }
            }
            self.native_full_chunk_snapshots(&saved);
            if let Err(error) =
                self.save
                    .save_later(&saved, self.pack.assets.registry, world_biomes!(self))
            {
                for key in dirty {
                    self.world.modified.insert(key);
                }
                for column in retiring {
                    if !column.entities.is_empty() {
                        self.world.queue_entity_nbt(column.key, column.entities);
                    }
                }
                log::warn!("Horizon: cannot retire dirty saved Full columns: {error}");
                return Err(ReadFailed);
            }
        }

        let count = retiring.len();
        let unloaded: Vec<_> = retiring
            .into_iter()
            .filter_map(|column| {
                self.streaming
                    .retire_saved_full_column(&mut self.world, column.key)
            })
            .collect();
        self.native_chunks_unloaded(&unloaded);
        for chunk in &unloaded {
            self.world.modified.unloaded(&(chunk.x, chunk.z));
        }
        self.unload_chunk_block_entities(&unloaded);
        self.sync_tick_chunks();
        if unloaded.len() != count {
            return Err(Unavailable);
        }
        Ok(())
    }

    fn saved_full_column_ticks(&self, key: (i32, i32)) -> (Vec<SavedTick>, Vec<SavedTick>) {
        let pos = ChunkPos::new(key.0, key.1);
        let time = self.world.game_time;
        (
            self.block_ticks
                .blocks
                .chunk(pos)
                .map_or_else(Vec::new, |ticks| ticks.pack(time)),
            self.block_ticks
                .fluids
                .chunk(pos)
                .map_or_else(Vec::new, |ticks| ticks.pack(time)),
        )
    }

    fn saved_full_column_has_entities(&mut self, level: LevelRef, key: (i32, i32)) -> bool {
        let from = [
            f64::from(key.0 * 16),
            f64::from(self.world.shape.min_y),
            f64::from(key.1 * 16),
        ];
        let to = [
            from[0] + 16.0,
            f64::from(self.world.shape.max_y()),
            from[2] + 16.0,
        ];
        self.level_entities_in(level, from, to)
            .is_none_or(|entities| !entities.is_empty())
            || self
                .entity_chunks(&HashSet::from([key]), false)
                .into_iter()
                .any(|(_, entities)| !entities.is_empty())
    }
}

fn horizontal_neighbours(x: i32, z: i32) -> [(i32, i32); 4] {
    [(x - 1, z), (x + 1, z), (x, z - 1), (x, z + 1)]
}

fn replacement_server_guard(
    effect: Option<&SavedBlockReplacementEffect>,
) -> Option<&SavedServerAttachmentGuard> {
    use SavedBlockReplacementEffect::*;
    match effect {
        Some(GuardedZeroRadiusExplosion { server_guard })
        | Some(AmbientLivingEffectThenZeroRadiusExplosion { server_guard, .. }) => {
            Some(server_guard)
        }
        _ => None,
    }
}

fn matches_owned_marker(
    attachments: &horizon_mod_runtime::attachments::Attachments,
    marker: &SavedBlockEntityMarker,
) -> Result<bool> {
    attachments
        .persisted_value(marker.marker.namespace(), marker.marker.path())
        .map(|saved| saved == Some(&marker.expected))
        .map_err(|_| SavedBlockReadError::ReadFailed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_client::chunk::Chunk;
    use horizon_core::nbt::Tag;
    use mod_api::{
        BlockUpdateFlags, ChunkLoadEvent, ChunkUnloadEvent, EffectApplicable, ExplosionStartEvent,
        Flow, Hooks, MobEffectApplicableEvent, ModEntry, ServerHost, VanillaGameEventEvent,
    };
    use std::sync::Mutex;

    const COLD: [i32; 2] = [121, -123];
    const KEEP: [i32; 2] = [432, -354];
    const VIEW: [i32; 2] = [-252, 187];

    fn pos([x, z]: [i32; 2]) -> [i32; 3] {
        [x * 16 + 2, 66, z * 16 + 2]
    }

    type Events = Arc<Mutex<Vec<(&'static str, [i32; 2])>>>;

    struct Listener(Events);

    #[mod_api::__subscriptions]
    impl Hooks for Listener {
        fn chunk_load(&self, host: &mut dyn ServerHost, event: &mut ChunkLoadEvent<'_>) {
            if ![COLD, KEEP, VIEW].contains(&event.chunk) {
                return;
            }
            let level = host.level(event.dimension).unwrap();
            assert!(level.is_loaded(host, pos(event.chunk)));
            assert!(
                level
                    .entities_in(
                        host,
                        pos(event.chunk).map(|p| f64::from(p) - 2.0),
                        pos(event.chunk).map(|p| f64::from(p) + 3.0)
                    )
                    .unwrap()
                    .is_empty()
            );
            self.0.lock().unwrap().push(("load", event.chunk));
            if event.chunk == COLD {
                let save = host.commands().run_command_with_output("save-all flush");
                assert!(!save.success && !save.feedback.is_empty());
                let stone = host.block_state_id("minecraft:stone").unwrap();
                assert_eq!(
                    level.set_block(host, pos(COLD), stone, BlockUpdateFlags::KNOWN_SHAPE),
                    Ok(true)
                );
            } else if event.chunk == KEEP {
                let chunk = host.chunk(level, event.chunk).unwrap();
                assert!(chunk.set_forced(host, true));
            } else {
                let viewer = host
                    .players()
                    .server_players()
                    .into_iter()
                    .find(|player| player.uuid() == 12)
                    .unwrap();
                let area = mod_api::ChunkArea::new(
                    level,
                    mod_api::ChunkPos::new(VIEW[0], VIEW[1]),
                    0,
                    mod_api::ChunkAreaMode::Loaded,
                );
                assert_eq!(viewer.set_chunk_areas(host, &[area]), Ok(()));
            }
        }

        fn chunk_unload(&self, host: &mut dyn ServerHost, event: &mut ChunkUnloadEvent<'_>) {
            if [COLD, KEEP, VIEW].contains(&event.chunk) {
                let level = host.level(event.dimension).unwrap();
                assert!(!level.is_loaded(host, pos(event.chunk)));
                self.0.lock().unwrap().push(("unload", event.chunk));
            }
        }
    }

    fn write_source(game: &Game<'_>, col: [i32; 2]) -> Tag {
        let mut chunk = Chunk::with_layout(col[0], col[1], game.world.layout());
        let water = game
            .pack
            .assets
            .registry
            .default_state("minecraft:water")
            .unwrap();
        chunk.set(2, pos(col)[1], 2, water.0);
        game.save
            .save(
                &[Arc::new(chunk)],
                game.pack.assets.registry,
                world_biomes!(game),
            )
            .unwrap();
        let entity = Tag::compound([
            ("id", Tag::String("minecraft:pig".into())),
            ("UUID", Tag::IntArray(vec![col[0], col[1], 30, 42])),
            (
                "Pos",
                Tag::List(
                    pos(col)
                        .map(|p| Tag::Double((f64::from(p) + 0.5).to_bits()))
                        .to_vec(),
                ),
            ),
            ("Age", Tag::Int(-500)),
            (
                "Tags",
                Tag::List(vec![Tag::String("saved_full_witness".into())]),
            ),
        ]);
        game.save
            .save_entities(vec![((col[0], col[1]), vec![entity.clone()])])
            .unwrap();
        entity
    }

    #[test]
    #[ignore = "needs prepared HORIZON_TEST_RESOURCES"]
    fn native_saved_full_read_dispatches_real_hooks_and_keeps_saved_entities_dormant() {
        let events = Events::default();
        let mods = vec![ModEntry::new(
            "saved_full_test",
            Box::new(Listener(events.clone())),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            let root = tempfile::tempdir().unwrap();
            visibility_unwind_tests::with_save_game(root.path(), |game| {
                game.streaming.center = (0, 0);
                game.streaming.radius = 1;
                let _phase =
                    mod_api::__private::PhaseOwner::scope(mod_api::__private::ModPhase::World);
                let level = game.level("minecraft:overworld").unwrap();
                let cold_entity = write_source(game, COLD);
                let keep_entity = write_source(game, KEEP);
                let view_entity = write_source(game, VIEW);
                let _owner = mod_platform::content::crash::enter_native_mod(
                    mod_api::content::crash::ModCall {
                        id: "saved_full_test",
                        hook: "test",
                        part: None,
                    },
                );
                let cold = pos(COLD);
                let keep = pos(KEEP);
                game.as_guest(12, |game| {
                    assert_eq!(
                        level.materialize_saved_full_block(game, cold),
                        Ok(ExistingFullBlock::Waiting)
                    );
                    game.run_saved_full_read();
                    assert!(!level.is_loaded(game, cold));
                    assert!(events.lock().unwrap().is_empty());
                })
                .unwrap();
                let tick = game.world.game_time;
                game.run_saved_full_read();
                assert_eq!(game.world.game_time, tick);
                assert_eq!(
                    level.materialize_saved_full_block(game, cold),
                    Ok(ExistingFullBlock::Present("minecraft:stone".into()))
                );
                assert_eq!(
                    level.materialize_saved_full_block(game, cold),
                    Ok(ExistingFullBlock::Present("minecraft:stone".into())),
                    "two operations polling the same position see the same tick's receipt"
                );
                assert!(!level.is_loaded(game, cold));
                assert_eq!(
                    &*events.lock().unwrap(),
                    &[("load", COLD), ("unload", COLD)]
                );
                assert!(game.world.loaded_entities.is_empty());
                game.save.flush().unwrap();
                assert_eq!(game.save.load_entities(COLD[0], COLD[1]), vec![cold_entity]);
                let saved = game
                    .save
                    .read_saved_block_column(ChunkPos::new(COLD[0], COLD[1]))
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    saved
                        .block(horizon_core::position::BlockPos::new(
                            cold[0], cold[1], cold[2]
                        ))
                        .unwrap()
                        .unwrap()
                        .name,
                    "minecraft:stone",
                );

                assert_eq!(
                    level.materialize_saved_full_block(game, keep),
                    Ok(ExistingFullBlock::Waiting)
                );
                game.run_saved_full_read();
                assert_eq!(
                    level.materialize_saved_full_block(game, keep),
                    Ok(ExistingFullBlock::Present("minecraft:water".into()))
                );
                assert!(level.is_loaded(game, keep));
                assert!(game.streaming.commanded().contains(&(KEEP[0], KEEP[1])));
                assert_eq!(
                    &*events.lock().unwrap(),
                    &[("load", COLD), ("unload", COLD), ("load", KEEP)]
                );
                assert_eq!(game.world.loaded_entities.len(), 1);
                assert_eq!(game.save.load_entities(KEEP[0], KEEP[1]), vec![keep_entity]);

                let view = pos(VIEW);
                assert_eq!(
                    level.materialize_saved_full_block(game, view),
                    Ok(ExistingFullBlock::Waiting)
                );
                game.run_saved_full_read();
                assert!(
                    level.is_loaded(game, view),
                    "a view added by a real load listener takes ownership before retirement"
                );
                assert_eq!(
                    level.materialize_saved_full_block(game, view),
                    Ok(ExistingFullBlock::Present("minecraft:water".into()))
                );
                assert_eq!(game.world.loaded_entities.len(), 2);
                assert_eq!(game.save.load_entities(VIEW[0], VIEW[1]), vec![view_entity]);

                let absent = pos([800, 900]);
                assert_eq!(
                    level.materialize_saved_full_block(game, absent),
                    Ok(ExistingFullBlock::Waiting)
                );
                game.run_saved_full_read();
                assert_eq!(
                    level.materialize_saved_full_block(game, absent),
                    Ok(ExistingFullBlock::Absent)
                );
                assert!(!level.is_loaded(game, absent));
                assert!(!game.streaming.owns_full_column((800, 900)));

                game.ticks += 1;
                assert_eq!(
                    level.materialize_saved_full_block(game, cold),
                    Ok(ExistingFullBlock::Waiting),
                );
                assert_eq!(
                    game.saved_full_reads.reads.len(),
                    1,
                    "observed receipts do not occupy future ticks' queue capacity",
                );
                assert!(mod_api::__private::set_mod_enabled(
                    "saved_full_test",
                    false
                ));
                game.run_saved_full_read();
                assert!(game.saved_full_reads.reads.is_empty());
                assert!(!level.is_loaded(game, cold));
                assert_eq!(
                    &*events.lock().unwrap(),
                    &[
                        ("load", COLD),
                        ("unload", COLD),
                        ("load", KEEP),
                        ("load", VIEW)
                    ]
                );
            });
        });
    }

    const CHANGED: [i32; 2] = [911, -431];
    const CANCELED: [i32; 2] = [914, -434];
    const WRONG_GENERATION: [i32; 2] = [916, -436];
    const DORMANT: [i32; 2] = [919, -439];
    const EDGE: [i32; 2] = [920, -440];
    const VETO: [i32; 2] = [923, -443];
    const GUARD_STALE_AT_LOAD: [i32; 2] = [930, -450];
    const GUARD_ACCOUNT_MUTATES: [i32; 2] = [933, -453];
    const GUARD_BODY_MUTATES: [i32; 2] = [936, -456];
    const FROZEN_READ: [i32; 2] = [940, -460];

    fn owner_marker(generation: i64) -> SavedBlockEntityMarker {
        SavedBlockEntityMarker {
            carrier: mod_api::Identifier::parse("minecraft:player_head").unwrap(),
            marker: mod_api::Identifier::parse("saved_full_action:installation").unwrap(),
            expected: mod_api::Compound::from([("generation".into(), Tag::Long(generation))]),
        }
    }

    fn guard_account(col: [i32; 2]) -> SavedServerAttachmentGuard {
        guard_account_at(pos(col))
    }

    fn guard_account_at([x, y, z]: [i32; 3]) -> SavedServerAttachmentGuard {
        SavedServerAttachmentGuard {
            attachment: mod_api::Identifier::parse(&format!(
                "saved_full_action:accounts/minecraft/overworld/{x}/{y}/{z}"
            ))
            .unwrap(),
            expected_fields: mod_api::Compound::from([
                ("id".into(), Tag::String("NETHER_STAR_REACTOR".into())),
                ("generation".into(), Tag::Long(11)),
            ]),
            absent_fields: vec!["retired".into()],
        }
    }

    fn put_action_attachment(
        host: &mut dyn ServerHost,
        holder: mod_api::Holder,
        attachment: &mod_api::Identifier,
        value: mod_api::Compound,
    ) {
        host.attachments()
            .store(
                holder,
                attachment.namespace(),
                attachment.path(),
                Arc::new(value.clone()),
                mod_api::AttachmentForm {
                    encoded: Some(value),
                    policy: mod_api::AttachmentPolicy {
                        copy_on_death: false,
                        sync: false,
                    },
                    write: mod_api::AttachmentWrite::Set,
                },
            )
            .unwrap();
    }

    fn put_action_account(
        host: &mut dyn ServerHost,
        col: [i32; 2],
        generation: i64,
        revision: i64,
    ) {
        let SavedServerAttachmentGuard {
            attachment,
            mut expected_fields,
            ..
        } = guard_account(col);
        expected_fields.insert("generation".into(), Tag::Long(generation));
        expected_fields.insert("revision".into(), Tag::Long(revision));
        put_action_attachment(host, mod_api::Holder::Server, &attachment, expected_fields);
    }

    fn refreshed_body_marker() -> SavedBlockEntityMarker {
        let mut marker = owner_marker(11);
        marker.expected.insert("revision".into(), Tag::Long(31));
        marker
    }

    struct ActionListener(Events);

    #[mod_api::__subscriptions]
    impl Hooks for ActionListener {
        fn chunk_load(&self, host: &mut dyn ServerHost, event: &mut ChunkLoadEvent<'_>) {
            let col = event.chunk;
            self.0.lock().unwrap().push(("load", col));
            if col == CHANGED {
                let now = owner_marker(12).expected;
                host.attachments()
                    .store(
                        mod_api::Holder::BlockEntity(pos(col)),
                        "saved_full_action",
                        "installation",
                        Arc::new(now.clone()),
                        mod_api::AttachmentForm {
                            encoded: Some(now),
                            policy: mod_api::AttachmentPolicy {
                                copy_on_death: false,
                                sync: false,
                            },
                            write: mod_api::AttachmentWrite::Set,
                        },
                    )
                    .unwrap();
            } else if col == KEEP {
                let level = host.level(event.dimension).unwrap();
                assert!(host.chunk(level, col).unwrap().set_forced(host, true));
            } else if col == GUARD_STALE_AT_LOAD {
                put_action_account(host, col, 12, 1);
            }
        }

        fn chunk_unload(&self, _: &mut dyn ServerHost, event: &mut ChunkUnloadEvent<'_>) {
            self.0.lock().unwrap().push(("unload", event.chunk));
        }

        fn explosion_start(
            &self,
            host: &mut dyn ServerHost,
            event: &mut ExplosionStartEvent<'_>,
        ) -> Flow {
            let blast = event.explosion;
            let at = blast.center.map(|axis| axis.floor() as i32);
            let chunk = [at[0] >> 4, at[2] >> 4];
            assert_eq!(blast.center, pos(chunk).map(f64::from));
            assert_eq!(blast.radius, 0.0);
            assert!(!blast.fire);
            assert_eq!((blast.source, blast.owner), (None, None));
            let level = host.level(blast.dimension).unwrap();
            assert_eq!(level.block(host, at).unwrap().id(host), "minecraft:lava");
            self.0.lock().unwrap().push(("start", chunk));
            if chunk == VETO {
                Flow::Cancel
            } else {
                Flow::Continue
            }
        }

        fn vanilla_game_event(
            &self,
            _: &mut dyn ServerHost,
            event: &mut VanillaGameEventEvent<'_>,
        ) -> Flow {
            if event.event == "minecraft:explode" {
                let [x, _, z] = event.pos.map(|axis| axis.floor() as i32);
                assert_eq!(event.cause, None);
                self.0.lock().unwrap().push(("explode", [x >> 4, z >> 4]));
            }
            Flow::Continue
        }

        fn mob_effect_applicable(
            &self,
            host: &mut dyn ServerHost,
            event: &mut MobEffectApplicableEvent,
        ) -> Option<EffectApplicable> {
            if Some(event.effect) != host.effect_key("minecraft:wither") {
                return None;
            }
            let [x, _, z] = event.entity.entity().position(host).unwrap();
            let col = [((x + 4.0).floor() as i32) >> 4, (z.floor() as i32) >> 4];
            let level = host.level("minecraft:overworld").unwrap();
            assert_eq!(
                level.block(host, pos(col)).unwrap().id(host),
                "minecraft:player_head",
                "the applicable hook must see the original carrier"
            );
            self.0.lock().unwrap().push(("wither", col));
            if col == GUARD_ACCOUNT_MUTATES {
                put_action_account(host, col, 12, 7);
            } else if col == GUARD_BODY_MUTATES {
                let fresh = refreshed_body_marker();
                put_action_attachment(
                    host,
                    mod_api::Holder::BlockEntity(pos(col)),
                    &fresh.marker,
                    fresh.expected,
                );
            }
            None
        }
    }

    fn write_owned_source(game: &Game<'_>, [x, y, z]: [i32; 3], generation: i64) {
        use horizon_client::chunk::ChunkExtras;
        use horizon_mod_runtime::attachments::Attachments;

        let mut chunk = Chunk::with_layout(x >> 4, z >> 4, game.world.layout());
        chunk.lit = (chunk.x, chunk.z) == (COLD[0], COLD[1]);
        let registry = game.pack.assets.registry;
        chunk.set(
            x & 15,
            y,
            z & 15,
            registry.default_state("minecraft:player_head").unwrap().0,
        );
        chunk.set(
            x & 15,
            y - 1,
            z & 15,
            registry.default_state("minecraft:stone").unwrap().0,
        );
        let at = (x, y, z);
        chunk
            .block_entities
            .push((at, BlockEntity::for_block("minecraft:player_head").unwrap()));
        let Tag::Compound(raw) = Tag::compound([(
            "saved_full_action",
            Tag::compound([(
                "installation",
                Tag::compound([("value", Tag::Compound(owner_marker(generation).expected))]),
            )]),
        )]) else {
            unreachable!()
        };
        chunk.saved = Some(Arc::new(ChunkExtras {
            block_entity_attachments: vec![(at, Attachments::from_nbt(raw))],
            ..Default::default()
        }));
        game.save
            .save(&[Arc::new(chunk)], registry, world_biomes!(game))
            .unwrap();
    }

    #[test]
    #[ignore = "needs prepared HORIZON_TEST_RESOURCES"]
    fn saved_full_replacement_validates_saved_and_live_owners_and_persists_lava_tick() {
        use SavedBlockReplacement::{Applied, Changed, Waiting};
        use horizon_core::position::BlockPos;
        use horizon_world::fluid::FluidKind;
        use mod_api::HostTransaction;

        let events = Events::default();
        let mods = vec![ModEntry::new(
            "saved_full_action",
            Box::new(ActionListener(events.clone())),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            let root = tempfile::tempdir().unwrap();
            visibility_unwind_tests::with_save_game(root.path(), |game| {
                // This fixture creates a SaveDir without opening a normal
                // loader or encoder. Install the normal tick serialization table.
                game.save.tables.get_or_init(|| {
                    Arc::new(horizon_client::save::SaveTables::new(&game.pack.assets))
                });
                game.streaming.center = (0, 0);
                game.streaming.radius = 1;
                let _phase =
                    mod_api::__private::PhaseOwner::scope(mod_api::__private::ModPhase::World);
                let level = game.level("minecraft:overworld").unwrap();
                let marker = owner_marker(11);
                for col in [COLD, CHANGED, KEEP, CANCELED, WRONG_GENERATION, DORMANT] {
                    let generation = if col == WRONG_GENERATION { 99 } else { 11 };
                    write_owned_source(game, pos(col), generation);
                }
                let [edge_x, edge_y, edge_z] = pos(EDGE);
                let edge = [edge_x + 13, edge_y, edge_z];
                write_owned_source(game, edge, 11);
                let mut neighbour = Chunk::with_layout(EDGE[0] + 1, EDGE[1], game.world.layout());
                let registry = game.pack.assets.registry;
                neighbour.set(
                    0,
                    edge_y,
                    edge_z & 15,
                    registry.default_state("minecraft:water").unwrap().0,
                );
                game.save
                    .save(&[Arc::new(neighbour)], registry, world_biomes!(game))
                    .unwrap();
                let [x, y, z] = pos(DORMANT);
                let pig = Tag::compound([
                    ("id", Tag::String("minecraft:pig".into())),
                    (
                        "Pos",
                        Tag::List(
                            [x, y, z]
                                .map(|p| Tag::Double(f64::from(p).to_bits()))
                                .into(),
                        ),
                    ),
                    ("UUID", Tag::IntArray(vec![1, 2, 3, 4])),
                ]);
                game.save
                    .save_entities(vec![((DORMANT[0], DORMANT[1]), vec![pig.clone()])])
                    .unwrap();
                let _owner = mod_platform::content::crash::enter_native_mod(
                    mod_api::content::crash::ModCall {
                        id: "saved_full_action",
                        hook: "test",
                        part: None,
                    },
                );
                let lava =
                    mod_api::prelude::BlockStatesHost::block_state_id(&*game, "minecraft:lava")
                        .unwrap();
                let request = |game: &mut Game<'_>, col| {
                    level.replace_owned_saved_full_block(game, pos(col), &marker, lava)
                };

                let mut foreign = marker.clone();
                foreign.marker = mod_api::Identifier::parse("somebody_else:installation").unwrap();
                assert_eq!(
                    level.replace_owned_saved_full_block(game, pos(CANCELED), &foreign, lava),
                    Err(SavedBlockReadError::ForeignAttachment)
                );
                let mut oversized = marker.clone();
                oversized
                    .expected
                    .insert("padding".into(), Tag::ByteArray(vec![0; MAX_MARKER_BYTES]));
                assert_eq!(
                    level.replace_owned_saved_full_block(game, pos(CANCELED), &oversized, lava),
                    Ok(SavedBlockReplacement::Refused)
                );
                let queued = (0..MAX_WAITING as i32).map(|i| [1300 + i, -610]);
                for col in queued.clone() {
                    assert_eq!(request(game, col), Ok(Waiting));
                }
                assert_eq!(request(game, CANCELED), Err(SavedBlockReadError::Busy));
                for col in queued {
                    assert_eq!(
                        level.cancel_owned_saved_full_block(game, pos(col)),
                        Ok(true)
                    );
                }
                assert_eq!(request(game, CANCELED), Ok(Waiting));
                assert_eq!(
                    level.cancel_owned_saved_full_block(game, pos(CANCELED)),
                    Ok(true)
                );
                assert_eq!(
                    level.cancel_owned_saved_full_block(game, pos(CANCELED)),
                    Ok(false)
                );
                game.run_saved_full_read();
                assert!(events.lock().unwrap().is_empty());

                assert_eq!(request(game, CANCELED), Ok(Waiting));
                let other = tempfile::tempdir().unwrap();
                let original = std::mem::replace(
                    &mut game.save,
                    Arc::new(SaveDir::new(other.path().into(), game.world.shape)),
                );
                game.run_saved_full_read();
                assert_eq!(request(game, CANCELED), Err(SavedBlockReadError::Stale));
                game.save = original;
                assert!(events.lock().unwrap().is_empty());

                assert!(
                    game.transaction(|host, _| {
                        assert_eq!(
                            level.replace_owned_saved_full_block(
                                host,
                                pos(CANCELED),
                                &marker,
                                lava
                            ),
                            Err(SavedBlockReadError::Busy),
                        );
                        Err::<(), _>(())
                    })
                    .is_err()
                );
                assert_eq!(request(game, WRONG_GENERATION), Ok(Waiting));
                game.run_saved_full_read();
                assert_eq!(request(game, WRONG_GENERATION), Ok(Changed));
                assert!(
                    events.lock().unwrap().is_empty(),
                    "a stale saved marker must not load"
                );

                assert_eq!(
                    level.replace_owned_saved_full_block(game, edge, &marker, lava),
                    Ok(Waiting)
                );
                game.run_saved_full_read();
                assert_eq!(
                    level.replace_owned_saved_full_block(game, edge, &marker, lava),
                    Err(SavedBlockReadError::Unavailable)
                );
                assert!(events.lock().unwrap().is_empty());

                assert_eq!(request(game, DORMANT), Ok(Waiting));
                game.run_saved_full_read();
                assert_eq!(
                    request(game, DORMANT),
                    Err(SavedBlockReadError::Unavailable)
                );
                assert!(events.lock().unwrap().is_empty());
                assert_eq!(
                    game.save.load_entities(DORMANT[0], DORMANT[1]),
                    vec![pig.clone()]
                );

                assert_eq!(request(game, CHANGED), Ok(Waiting));
                game.run_saved_full_read();
                assert_eq!(request(game, CHANGED), Ok(Changed));
                assert_eq!(
                    &*events.lock().unwrap(),
                    &[("load", CHANGED), ("unload", CHANGED)]
                );

                assert_eq!(request(game, COLD), Ok(Waiting));
                assert!(!level.is_loaded(game, pos(COLD)));
                game.run_saved_full_read();
                assert_eq!(request(game, COLD), Ok(Applied));
                assert_eq!(request(game, COLD), Ok(Applied));
                assert!(!level.is_loaded(game, pos(COLD)));
                assert!(!game.streaming.owns_full_column((COLD[0], COLD[1])));
                game.run_saved_full_read();
                assert_eq!(
                    &*events.lock().unwrap(),
                    &[
                        ("load", CHANGED),
                        ("unload", CHANGED),
                        ("load", COLD),
                        ("unload", COLD)
                    ],
                );
                game.save.flush().unwrap();
                let cold = ChunkPos::new(COLD[0], COLD[1]);
                let [x, y, z] = pos(COLD);
                let saved = game.save.read_saved_block_column(cold).unwrap().unwrap();
                assert_eq!(
                    saved.block(BlockPos::new(x, y, z)).unwrap().unwrap().name,
                    "minecraft:lava"
                );
                let saved = game
                    .save
                    .load_existing_full(cold, game.pack.assets.registry, world_biomes!(game))
                    .unwrap()
                    .unwrap()
                    .claim(&game.save, |_| false)
                    .unwrap()
                    .unwrap();
                assert!(
                    !saved.light_loaded,
                    "stale light must not be saved as ready"
                );
                let extras = saved.saved.unwrap();
                assert!(extras.block_entity_attachments.is_empty());
                assert!(
                    extras
                        .fluid_ticks
                        .iter()
                        .any(|entry| entry.pos == BlockPos::new(x, y, z)
                            && entry.kind.0 == FluidKind::Lava.tick_id())
                );

                assert_eq!(request(game, KEEP), Ok(Waiting));
                game.run_saved_full_read();
                assert_eq!(request(game, KEEP), Ok(Applied));
                assert!(level.is_loaded(game, pos(KEEP)));
                assert!(game.streaming.commanded().contains(&(KEEP[0], KEEP[1])));
                assert_eq!(
                    level.block(game, pos(KEEP)).unwrap().id(game),
                    "minecraft:lava"
                );
                assert_eq!(events.lock().unwrap().last(), Some(&("load", KEEP)));

                // The ordinary loader installs terrain before its entity join
                // pass. Keep the real saved entity in that queue until it runs.
                game.ticks += 1;
                let dormant = ChunkPos::new(DORMANT[0], DORMANT[1]);
                let mut chunk = game
                    .save
                    .load_existing_full(dormant, game.pack.assets.registry, world_biomes!(game))
                    .unwrap()
                    .unwrap()
                    .claim(&game.save, |_| false)
                    .unwrap()
                    .unwrap();
                let pending = std::mem::take(&mut chunk.entities);
                assert_eq!(pending, vec![pig]);
                game.streaming
                    .install_saved_full_column(&mut game.world, chunk);
                game.world.entities_pending.insert((dormant.x, dormant.z));
                game.world.queue_entity_nbt((dormant.x, dormant.z), pending);
                game.sync_tick_chunks();
                assert_eq!(request(game, DORMANT), Ok(Waiting));
                game.run_saved_full_read();
                assert_eq!(request(game, DORMANT), Ok(Waiting));
                assert_eq!(
                    level.block(game, pos(DORMANT)).unwrap().id(game),
                    "minecraft:player_head"
                );
                game.spawn_loaded_entities();
                assert!(game.world.loaded_entities.is_empty());
                game.run_saved_full_read();
                assert_eq!(request(game, DORMANT), Ok(Applied));
            });
        });
    }

    #[test]
    #[ignore = "needs prepared HORIZON_TEST_RESOURCES"]
    fn saved_full_replacement_explodes_once_after_the_write_and_before_unload() {
        use SavedBlockReplacement::{Applied, Changed, Waiting};
        use horizon_core::position::BlockPos;

        let events = Events::default();
        let mods = vec![ModEntry::new(
            "saved_full_action",
            Box::new(ActionListener(events.clone())),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            let root = tempfile::tempdir().unwrap();
            visibility_unwind_tests::with_save_game(root.path(), |game| {
                let _phase =
                    mod_api::__private::PhaseOwner::scope(mod_api::__private::ModPhase::World);
                game.streaming.center = (0, 0);
                game.streaming.radius = 1;
                let level = game.level("minecraft:overworld").unwrap();
                let marker = owner_marker(11);
                for (col, generation) in [
                    (COLD, 11),
                    (VETO, 11),
                    (CHANGED, 11),
                    (CANCELED, 11),
                    (WRONG_GENERATION, 99),
                ] {
                    write_owned_source(game, pos(col), generation);
                }
                let lava =
                    mod_api::prelude::BlockStatesHost::block_state_id(&*game, "minecraft:lava")
                        .unwrap();
                let request = |game: &mut Game<'_>, col| {
                    level.replace_owned_saved_full_block_with_effect(
                        game,
                        pos(col),
                        &marker,
                        lava,
                        SavedBlockReplacementEffect::ZeroRadiusExplosion,
                    )
                };
                let _owner = mod_platform::content::crash::enter_native_mod(
                    mod_api::content::crash::ModCall {
                        id: "saved_full_action",
                        hook: "test",
                        part: None,
                    },
                );

                assert_eq!(request(game, CANCELED), Ok(Waiting));
                assert_eq!(
                    level.cancel_owned_saved_full_block(game, pos(CANCELED)),
                    Ok(true)
                );
                assert_eq!(request(game, WRONG_GENERATION), Ok(Waiting));
                game.run_saved_full_read();
                assert_eq!(request(game, WRONG_GENERATION), Ok(Changed));
                assert!(events.lock().unwrap().is_empty());

                for (col, expected) in [(CHANGED, Changed), (COLD, Applied), (VETO, Applied)] {
                    assert!(!level.is_loaded(game, pos(col)));
                    assert_eq!(request(game, col), Ok(Waiting));
                    assert_eq!(
                        level.replace_owned_saved_full_block(game, pos(col), &marker, lava),
                        Err(SavedBlockReadError::Busy),
                        "a request without the effect cannot share the receipt"
                    );
                    game.run_saved_full_read();
                    assert_eq!(request(game, col), Ok(expected));
                    assert_eq!(request(game, col), Ok(expected));
                    assert!(!level.is_loaded(game, pos(col)));
                }

                // Even after the receipt is retired, the old installation no longer matches.
                game.ticks += 1;
                assert_eq!(request(game, COLD), Ok(Waiting));
                game.run_saved_full_read();
                assert_eq!(request(game, COLD), Ok(Changed));
                assert_eq!(
                    &*events.lock().unwrap(),
                    &[
                        ("load", CHANGED),
                        ("unload", CHANGED),
                        ("load", COLD),
                        ("start", COLD),
                        ("explode", COLD),
                        ("unload", COLD),
                        ("load", VETO),
                        ("start", VETO),
                        ("unload", VETO),
                    ]
                );

                game.save.flush().unwrap();
                for (col, expected) in [
                    (COLD, "minecraft:lava"),
                    (VETO, "minecraft:lava"),
                    (CANCELED, "minecraft:player_head"),
                    (CHANGED, "minecraft:player_head"),
                    (WRONG_GENERATION, "minecraft:player_head"),
                ] {
                    let [x, y, z] = pos(col);
                    let saved = game
                        .save
                        .read_saved_block_column(ChunkPos::new(col[0], col[1]))
                        .unwrap()
                        .unwrap();
                    assert_eq!(
                        saved.block(BlockPos::new(x, y, z)).unwrap().unwrap().name,
                        expected
                    );
                }
            });
        });
    }

    #[test]
    #[ignore = "needs prepared HORIZON_TEST_RESOURCES"]
    fn guarded_saved_full_pulse_requires_a_running_tick_and_current_authority() {
        use SavedBlockReplacement::{Applied, Changed, PreEffectOnly, Waiting};
        use horizon_core::position::BlockPos;
        use mod_api::prelude::{BlockStatesHost, KeysHost};

        let events = Events::default();
        let mods = vec![ModEntry::new(
            "saved_full_action",
            Box::new(ActionListener(events.clone())),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            let root = tempfile::tempdir().unwrap();
            visibility_unwind_tests::with_save_game(root.path(), |game| {
                let _phase =
                    mod_api::__private::PhaseOwner::scope(mod_api::__private::ModPhase::World);
                let _owner = mod_platform::content::crash::enter_native_mod(
                    mod_api::content::crash::ModCall {
                        id: "saved_full_action",
                        hook: "test",
                        part: None,
                    },
                );
                game.streaming.center = (0, 0);
                game.streaming.radius = 1;
                let level = game.level("minecraft:overworld").unwrap();
                let wither = KeysHost::effect_key(&*game, "minecraft:wither").unwrap();
                let lava = BlockStatesHost::block_state_id(&*game, "minecraft:lava").unwrap();
                let marker = owner_marker(11);
                let mut witnesses = std::collections::BTreeMap::new();
                for col in [
                    COLD,
                    CANCELED,
                    GUARD_STALE_AT_LOAD,
                    GUARD_ACCOUNT_MUTATES,
                    GUARD_BODY_MUTATES,
                ] {
                    write_owned_source(game, pos(col), 11);
                    put_action_account(game, col, 11, 1);
                    let adjacent = (col[0] - 1, col[1]);
                    let chunk = Chunk::with_layout(adjacent.0, adjacent.1, game.world.layout());
                    game.world.chunks.insert(adjacent, Arc::new(chunk));
                    let [x, y, z] = pos(col).map(f64::from);
                    let living = [0.0, 2.0].map(|z_offset| {
                        let id = game
                            .spawn_mob_raw("minecraft:cow", [x - 4.0, y, z + z_offset], true)
                            .unwrap();
                        game.living(game.entity(id).unwrap()).unwrap()
                    });
                    witnesses.insert(col, living);
                    assert!(!level.is_loaded(game, pos(col)));
                }
                write_owned_source(game, pos(FROZEN_READ), 11);
                let request = |game: &mut Game<'_>, col, marker, effect| {
                    level.replace_owned_saved_full_block_with_effect(
                        game,
                        pos(col),
                        marker,
                        lava,
                        effect,
                    )
                };
                let pulse =
                    |col| SavedBlockReplacementEffect::AmbientLivingEffectThenZeroRadiusExplosion {
                        server_guard: guard_account(col),
                        effect: wither,
                        duration: 60,
                        amplifier: 1,
                        half_extent: 5,
                    };
                let guarded_zero = |col| SavedBlockReplacementEffect::GuardedZeroRadiusExplosion {
                    server_guard: guard_account(col),
                };
                let freeze_past_receipt_ttl = |game: &mut Game<'_>| {
                    game.clock.set_frozen(true);
                    for _ in 0..=RECEIPT_TICKS {
                        game.ticks += 1;
                        game.level_pass.running = Some(game.clock.tick_world_runs());
                        game.run_saved_full_read();
                    }
                };
                let mut foreign = guard_account(CANCELED);
                foreign.attachment = mod_api::Identifier::parse("foreign:reactor").unwrap();
                assert_eq!(
                    request(
                        game,
                        CANCELED,
                        &marker,
                        SavedBlockReplacementEffect::GuardedZeroRadiusExplosion {
                            server_guard: foreign,
                        }
                    ),
                    Err(SavedBlockReadError::ForeignAttachment),
                );
                assert_eq!(
                    request(game, CANCELED, &marker, pulse(CANCELED)),
                    Ok(Waiting)
                );
                assert_eq!(
                    level.cancel_owned_saved_full_block(game, pos(CANCELED)),
                    Ok(true)
                );

                assert_eq!(request(game, COLD, &marker, pulse(COLD)), Ok(Waiting));
                put_action_account(game, COLD, 11, 6); // Non-identity data may change.
                assert_eq!(game.level_pass.running, None);
                game.run_saved_full_read();
                assert!(events.lock().unwrap().is_empty());
                game.clock.set_frozen(true);
                game.level_pass.running = Some(game.clock.tick_world_runs());
                assert_eq!(game.level_pass.running, Some(false));
                assert_eq!(
                    level.materialize_saved_full_block(game, pos(FROZEN_READ)),
                    Ok(ExistingFullBlock::Waiting)
                );
                game.run_saved_full_read();
                assert_eq!(
                    level.materialize_saved_full_block(game, pos(FROZEN_READ)),
                    Ok(ExistingFullBlock::Present("minecraft:player_head".into()))
                );
                assert_eq!(request(game, COLD, &marker, pulse(COLD)), Ok(Waiting));
                assert_eq!(
                    &*events.lock().unwrap(),
                    &[("load", FROZEN_READ), ("unload", FROZEN_READ)]
                );
                events.lock().unwrap().clear();
                freeze_past_receipt_ttl(game);
                assert!(events.lock().unwrap().is_empty());
                assert!(
                    game.saved_full_reads
                        .reads
                        .iter()
                        .all(|read| read.pos != pos(FROZEN_READ)),
                    "the ordinary material receipt may expire during freeze"
                );

                game.clock.set_frozen_ticks_to_run(1);
                game.level_pass.running = Some(game.clock.tick_world_runs());
                assert!(game.clock.frozen());
                assert_eq!(game.level_pass.running, Some(true));
                game.run_saved_full_read();
                assert_eq!(request(game, COLD, &marker, pulse(COLD)), Ok(Applied));
                for living in witnesses[&COLD] {
                    assert_eq!(
                        game.living_effect(living, wither),
                        Some(ActiveEffect::new(wither, 60, 1, true, true, true))
                    );
                }
                assert_eq!(
                    &*events.lock().unwrap(),
                    &[
                        ("load", COLD),
                        ("wither", COLD),
                        ("wither", COLD),
                        ("start", COLD),
                        ("explode", COLD),
                        ("unload", COLD),
                    ]
                );
                events.lock().unwrap().clear();
                game.clock.set_frozen(false);
                game.level_pass.running = Some(game.clock.tick_world_runs());

                for (col, outcome) in [
                    (GUARD_STALE_AT_LOAD, Changed),
                    (GUARD_ACCOUNT_MUTATES, PreEffectOnly),
                    (GUARD_BODY_MUTATES, PreEffectOnly),
                ] {
                    assert_eq!(request(game, col, &marker, pulse(col)), Ok(Waiting));
                    game.run_saved_full_read();
                    if col == GUARD_BODY_MUTATES {
                        // A step may finish a partial pulse just before the
                        // server stops again. Keep its unobserved receipt.
                        freeze_past_receipt_ttl(game);
                        game.clock.set_frozen(false);
                        game.level_pass.running = Some(game.clock.tick_world_runs());
                    }
                    assert_eq!(request(game, col, &marker, pulse(col)), Ok(outcome));
                    assert_eq!(request(game, col, &marker, pulse(col)), Ok(outcome));
                    for living in witnesses[&col] {
                        assert_eq!(game.living_effect(living, wither), None);
                    }
                    assert!(!level.is_loaded(game, pos(col)));
                }
                for living in witnesses[&CANCELED] {
                    assert_eq!(game.living_effect(living, wither), None);
                }
                assert_eq!(
                    &*events.lock().unwrap(),
                    &[
                        ("load", GUARD_STALE_AT_LOAD),
                        ("unload", GUARD_STALE_AT_LOAD),
                        ("load", GUARD_ACCOUNT_MUTATES),
                        ("wither", GUARD_ACCOUNT_MUTATES),
                        ("unload", GUARD_ACCOUNT_MUTATES),
                        ("load", GUARD_BODY_MUTATES),
                        ("wither", GUARD_BODY_MUTATES),
                        ("unload", GUARD_BODY_MUTATES),
                    ]
                );
                events.lock().unwrap().clear();
                game.ticks += 1;

                let fresh = refreshed_body_marker();
                assert_eq!(
                    request(
                        game,
                        GUARD_ACCOUNT_MUTATES,
                        &marker,
                        guarded_zero(GUARD_ACCOUNT_MUTATES)
                    ),
                    Ok(Waiting)
                );
                game.run_saved_full_read();
                assert_eq!(
                    request(
                        game,
                        GUARD_ACCOUNT_MUTATES,
                        &marker,
                        guarded_zero(GUARD_ACCOUNT_MUTATES)
                    ),
                    Ok(Changed)
                );
                assert!(events.lock().unwrap().is_empty());
                assert_eq!(
                    request(
                        game,
                        GUARD_BODY_MUTATES,
                        &fresh,
                        guarded_zero(GUARD_BODY_MUTATES)
                    ),
                    Ok(Waiting)
                );
                game.run_saved_full_read();
                assert_eq!(
                    request(
                        game,
                        GUARD_BODY_MUTATES,
                        &fresh,
                        guarded_zero(GUARD_BODY_MUTATES)
                    ),
                    Ok(Applied)
                );
                assert_eq!(
                    &*events.lock().unwrap(),
                    &[
                        ("load", GUARD_BODY_MUTATES),
                        ("start", GUARD_BODY_MUTATES),
                        ("explode", GUARD_BODY_MUTATES),
                        ("unload", GUARD_BODY_MUTATES),
                    ]
                );
                game.save.flush().unwrap();
                for (col, expected) in [
                    (COLD, "minecraft:lava"),
                    (CANCELED, "minecraft:player_head"),
                    (GUARD_STALE_AT_LOAD, "minecraft:player_head"),
                    (GUARD_ACCOUNT_MUTATES, "minecraft:player_head"),
                    (GUARD_BODY_MUTATES, "minecraft:lava"),
                ] {
                    let [x, y, z] = pos(col);
                    let saved = game
                        .save
                        .read_saved_block_column(ChunkPos::new(col[0], col[1]))
                        .unwrap()
                        .unwrap();
                    assert_eq!(
                        saved.block(BlockPos::new(x, y, z)).unwrap().unwrap().name,
                        expected,
                    );
                }
            });
        });
    }

    fn edge_position([x, z]: [i32; 2]) -> [i32; 3] {
        [x * 16 + 15, 66, z * 16 + 8]
    }

    struct EdgeListener {
        events: Events,
        dirty_east: [i32; 2],
        adopted_east: [i32; 2],
        stale_east: [i32; 2],
    }

    #[mod_api::__subscriptions]
    impl Hooks for EdgeListener {
        fn chunk_load(&self, host: &mut dyn ServerHost, event: &mut ChunkLoadEvent<'_>) {
            let col = event.chunk;
            self.events.lock().unwrap().push(("load", col));
            if col == self.stale_east {
                let mut guard = guard_account_at(edge_position([col[0] - 1, col[1]]));
                guard
                    .expected_fields
                    .insert("generation".into(), Tag::Long(12));
                put_action_attachment(
                    host,
                    mod_api::Holder::Server,
                    &guard.attachment,
                    guard.expected_fields,
                );
            }
            if col == self.dirty_east {
                let level = host.level(event.dimension).unwrap();
                let dirt = host.block_state_id("minecraft:dirt").unwrap();
                assert_eq!(
                    level.set_block(host, pos(col), dirt, BlockUpdateFlags::KNOWN_SHAPE),
                    Ok(true)
                );
            }
            if col == self.adopted_east {
                let level = host.level(event.dimension).unwrap();
                let guest = host
                    .players()
                    .server_players()
                    .into_iter()
                    .find(|p| p.uuid() == 12)
                    .unwrap();
                let area = mod_api::ChunkArea::new(
                    level,
                    mod_api::ChunkPos::new(col[0], col[1]),
                    0,
                    mod_api::ChunkAreaMode::Loaded,
                );
                assert_eq!(guest.set_chunk_areas(host, &[area]), Ok(()));
            }
        }

        fn chunk_unload(&self, _: &mut dyn ServerHost, event: &mut ChunkUnloadEvent<'_>) {
            self.events.lock().unwrap().push(("unload", event.chunk));
        }

        fn explosion_start(
            &self,
            host: &mut dyn ServerHost,
            event: &mut ExplosionStartEvent<'_>,
        ) -> Flow {
            let [x, y, z] = event.explosion.center.map(|n| n.floor() as i32);
            let col = [x >> 4, z >> 4];
            assert_eq!([x, y, z], edge_position(col));
            let level = host.level(event.explosion.dimension).unwrap();
            let block = level.block(host, [x, y, z]).unwrap().id(host);
            let material = match &*block {
                "minecraft:obsidian" => "obsidian",
                "minecraft:lava" => "lava",
                other => panic!("unexpected block at explosion start: {other}"),
            };
            self.events.lock().unwrap().push((material, col));
            Flow::Continue
        }
    }

    #[test]
    #[ignore = "needs prepared HORIZON_TEST_RESOURCES"]
    fn guarded_edge_replacement_resolves_existing_full_neighbours_before_running_physics() {
        use SavedBlockReplacement::{Applied, Changed, Waiting};
        use horizon_core::position::BlockPos;
        use horizon_world::fluid::FluidKind;
        use mod_api::prelude::BlockStatesHost;

        const WET_TWIN: [i32; 2] = [950, -480];
        const DRY_TWIN: [i32; 2] = [954, -484];
        const COLD_WET: [i32; 2] = [958, -488];
        const LIVE_WET: [i32; 2] = [962, -492];
        const COLD_DRY: [i32; 2] = [966, -496];
        const MISSING: [i32; 2] = [970, -500];
        const STALE: [i32; 2] = [974, -504];
        const TICK_ONLY: [i32; 2] = [978, -508];
        let east = |[x, z]: [i32; 2]| -> [i32; 2] { [x + 1, z] };
        let events = Events::default();
        let mods = vec![ModEntry::new(
            "saved_full_action",
            Box::new(EdgeListener {
                events: events.clone(),
                dirty_east: east(COLD_WET),
                adopted_east: east(LIVE_WET),
                stale_east: east(STALE),
            }),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            let root = tempfile::tempdir().unwrap();
            visibility_unwind_tests::with_save_game(root.path(), |game| {
                game.save.tables.get_or_init(|| {
                    Arc::new(horizon_client::save::SaveTables::new(&game.pack.assets))
                });
                let _phase =
                    mod_api::__private::PhaseOwner::scope(mod_api::__private::ModPhase::World);
                let _owner = mod_platform::content::crash::enter_native_mod(
                    mod_api::content::crash::ModCall {
                        id: "saved_full_action",
                        hook: "test",
                        part: None,
                    },
                );
                game.streaming.center = (0, 0);
                game.streaming.radius = 1;
                game.level_pass.running = Some(true);
                let level = game.level("minecraft:overworld").unwrap();
                let registry = game.pack.assets.registry;
                let load = |game: &Game<'_>, [x, z]: [i32; 2]| -> Chunk {
                    game.save
                        .load_existing_full(ChunkPos::new(x, z), registry, world_biomes!(game))
                        .unwrap()
                        .unwrap()
                        .claim(&game.save, |_| false)
                        .unwrap()
                        .unwrap()
                };
                for col in [
                    WET_TWIN, DRY_TWIN, COLD_WET, LIVE_WET, COLD_DRY, MISSING, STALE, TICK_ONLY,
                ] {
                    let edge = edge_position(col);
                    write_owned_source(game, edge, 11);
                    if col == COLD_DRY {
                        let mut source = load(game, col);
                        source.lit = true;
                        game.save
                            .save(&[Arc::new(source)], registry, world_biomes!(game))
                            .unwrap();
                    }
                    let guard = guard_account_at(edge);
                    put_action_attachment(
                        game,
                        mod_api::Holder::Server,
                        &guard.attachment,
                        guard.expected_fields,
                    );
                    if col != MISSING {
                        let [x, z] = east(col);
                        let material = if [DRY_TWIN, COLD_DRY].contains(&col) {
                            "minecraft:stone"
                        } else {
                            "minecraft:water"
                        };
                        let mut chunk = Chunk::with_layout(x, z, game.world.layout());
                        chunk.lit = col == COLD_DRY;
                        chunk.set(
                            0,
                            edge[1],
                            edge[2] & 15,
                            registry.default_state(material).unwrap().0,
                        );
                        game.save
                            .save(&[Arc::new(chunk)], registry, world_biomes!(game))
                            .unwrap();
                    }
                }
                for col in [WET_TWIN, east(WET_TWIN), DRY_TWIN, east(DRY_TWIN), LIVE_WET] {
                    let chunk = load(game, col);
                    game.streaming
                        .install_saved_full_column(&mut game.world, chunk);
                }
                assert!(load(game, COLD_DRY).light_loaded);
                assert!(load(game, east(COLD_DRY)).light_loaded);
                game.sync_tick_chunks();
                let original_generation_count = game.streaming.generated_total;
                let marker = owner_marker(11);
                let lava = BlockStatesHost::block_state_id(&*game, "minecraft:lava").unwrap();
                let request =
                    |game: &mut Game<'_>, col: [i32; 2]| -> Result<SavedBlockReplacement> {
                        let edge = edge_position(col);
                        level.replace_owned_saved_full_block_with_effect(
                            game,
                            edge,
                            &marker,
                            lava,
                            SavedBlockReplacementEffect::GuardedZeroRadiusExplosion {
                                server_guard: guard_account_at(edge),
                            },
                        )
                    };
                let cases = [
                    (WET_TWIN, Ok(Applied), vec![("obsidian", WET_TWIN)]),
                    (DRY_TWIN, Ok(Applied), vec![("lava", DRY_TWIN)]),
                    (
                        COLD_WET,
                        Ok(Applied),
                        vec![
                            ("load", COLD_WET),
                            ("load", east(COLD_WET)),
                            ("obsidian", COLD_WET),
                            ("unload", COLD_WET),
                            ("unload", east(COLD_WET)),
                        ],
                    ),
                    (
                        LIVE_WET,
                        Ok(Applied),
                        vec![("load", east(LIVE_WET)), ("obsidian", LIVE_WET)],
                    ),
                    (
                        COLD_DRY,
                        Ok(Applied),
                        vec![
                            ("load", COLD_DRY),
                            ("load", east(COLD_DRY)),
                            ("lava", COLD_DRY),
                            ("unload", COLD_DRY),
                            ("unload", east(COLD_DRY)),
                        ],
                    ),
                    (MISSING, Err(SavedBlockReadError::Unavailable), vec![]),
                    (
                        STALE,
                        Ok(Changed),
                        vec![
                            ("load", STALE),
                            ("load", east(STALE)),
                            ("unload", STALE),
                            ("unload", east(STALE)),
                        ],
                    ),
                ];
                for (col, receipt, expected) in cases {
                    assert_eq!(request(game, col), Ok(Waiting));
                    game.run_saved_full_read();
                    assert_eq!(request(game, col), receipt);
                    assert_eq!(request(game, col), receipt);
                    assert_eq!(std::mem::take(&mut *events.lock().unwrap()), expected);
                }
                let tick_source = edge_position(TICK_ONLY);
                let tick_col = east(TICK_ONLY);
                let tick_pos = BlockPos::new(tick_source[0] + 1, tick_source[1], tick_source[2]);
                assert_eq!(
                    game.with_saved_full_columns(
                        level,
                        tick_source,
                        Residency::GuardedReplacement,
                        |_, _| Ok(true),
                        |game| {
                            game.block_ticks.schedule_fluid(
                                game.world.game_time,
                                tick_pos,
                                FluidKind::Water,
                                7,
                            );
                            assert!(!game.world.modified.contains(&(tick_col[0], tick_col[1])));
                            Ok(())
                        },
                    ),
                    Ok(Some(())),
                );
                assert_eq!(
                    std::mem::take(&mut *events.lock().unwrap()),
                    [
                        ("load", TICK_ONLY),
                        ("load", tick_col),
                        ("unload", TICK_ONLY),
                        ("unload", tick_col)
                    ],
                );
                assert_eq!(game.streaming.generated_total, original_generation_count);
                assert!(game.streaming.commanded().is_empty());
                assert!(level.is_loaded(game, edge_position(LIVE_WET)));
                assert!(level.is_loaded(game, pos(east(LIVE_WET))));
                assert!(!level.is_loaded(game, pos(east(COLD_WET))));
                assert!(!level.is_loaded(game, pos(east(MISSING))));
                assert!(
                    game.save
                        .read_saved_block_column(ChunkPos::new(east(MISSING)[0], MISSING[1]))
                        .unwrap()
                        .is_none()
                );

                game.save.flush().unwrap();
                for (col, expected) in [
                    (COLD_WET, "minecraft:obsidian"),
                    (COLD_DRY, "minecraft:lava"),
                    (MISSING, "minecraft:player_head"),
                    (STALE, "minecraft:player_head"),
                    (east(COLD_WET), "minecraft:dirt"),
                ] {
                    let at = if col == east(COLD_WET) {
                        pos(col)
                    } else {
                        edge_position(col)
                    };
                    let record = game
                        .save
                        .read_saved_block_column(ChunkPos::new(col[0], col[1]))
                        .unwrap()
                        .unwrap();
                    assert_eq!(
                        record
                            .block(BlockPos::new(at[0], at[1], at[2]))
                            .unwrap()
                            .unwrap()
                            .name,
                        expected
                    );
                }
                let dry_twin =
                    game.with_entities(game.world.chunks.get(&(DRY_TWIN[0], DRY_TWIN[1])));
                let cold_dry = load(game, COLD_DRY);
                assert!(!cold_dry.light_loaded);
                assert!(!load(game, east(COLD_DRY)).light_loaded);
                assert!(load(game, tick_col).saved.unwrap().fluid_ticks.iter().any(
                    |tick| tick.pos == tick_pos
                        && tick.kind.0 == FluidKind::Water.tick_id()
                        && tick.delay == 7
                ));
                for chunk in [&*dry_twin[0], &cold_dry] {
                    let [x, y, z] = edge_position([chunk.x, chunk.z]);
                    assert!(
                        chunk
                            .saved
                            .as_ref()
                            .unwrap()
                            .fluid_ticks
                            .iter()
                            .any(|tick| tick.pos == BlockPos::new(x, y, z)
                                && tick.kind.0 == FluidKind::Lava.tick_id())
                    );
                }
            });
        });
    }
}
