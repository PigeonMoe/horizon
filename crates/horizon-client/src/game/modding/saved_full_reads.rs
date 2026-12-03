//! One-shot saved Full reads at the current server level's update barrier.
use super::*;
use horizon_client::save::{ExistingFullRefusal, SaveDir};
use horizon_core::position::ChunkPos;
use mod_api::{ExistingFullBlock, LevelRef, SavedBlockReadError};
use std::{
    collections::VecDeque,
    sync::{Arc, Weak},
};

const MAX_WAITING: usize = 16;
const RECEIPT_TICKS: u64 = 40;
type Outcome = std::result::Result<ExistingFullBlock, SavedBlockReadError>;

struct Read {
    owner: &'static str,
    level: LevelRef,
    save: Weak<SaveDir>,
    pos: [i32; 3],
    expires: u64,
    outcome: Option<Outcome>,
    observed: Option<u64>,
}

#[derive(Default)]
pub(super) struct SavedFullReads {
    reads: VecDeque<Read>,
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
}

impl Game<'_> {
    pub(super) fn level_materialize_saved_full_block(
        &mut self,
        level: LevelRef,
        pos: [i32; 3],
    ) -> Outcome {
        use SavedBlockReadError::{Busy, InvalidPosition, Stale, Unavailable};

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
        self.saved_full_reads.prune(self.ticks);
        let read = self
            .saved_full_reads
            .reads
            .iter()
            .position(|r| r.owner == owner && r.level == level && r.pos == pos);
        if let Some(outcome) = self.saved_full_live_material(pos) {
            if let Some(read) = read {
                self.saved_full_reads.reads.remove(read);
            }
            return Ok(outcome);
        }
        let save = Arc::downgrade(&self.save);
        if let Some(index) = read {
            let entry = &mut self.saved_full_reads.reads[index];
            if !entry.save.ptr_eq(&save) {
                self.saved_full_reads.reads.remove(index);
                return Err(Stale);
            }
            let Some(outcome) = &entry.outcome else {
                return Ok(ExistingFullBlock::Waiting);
            };
            entry.observed = Some(self.ticks);
            return outcome.clone();
        }
        if self.saved_full_reads.reads.len() >= MAX_WAITING {
            return Err(Busy);
        }
        self.saved_full_reads.reads.push_back(Read {
            owner,
            level,
            save,
            pos,
            expires: self.ticks.saturating_add(RECEIPT_TICKS),
            outcome: None,
            observed: None,
        });
        Ok(ExistingFullBlock::Waiting)
    }

    fn saved_full_live_material(&self, [x, y, z]: [i32; 3]) -> Option<ExistingFullBlock> {
        self.world.is_loaded_at(x, y, z).then(|| {
            let state = self.world.block(x, y, z);
            ExistingFullBlock::Present(self.res.facts().get(state).name.to_string())
        })
    }

    /// Normal streaming wins first. Process at most one queued read per level
    /// pass, outside mod callbacks and before block/entity simulation.
    pub(super) fn run_saved_full_read(&mut self) {
        if self.saved_full_reads.reads.is_empty() || self.lan_acting.is_some() {
            return;
        }
        self.saved_full_reads.prune(self.ticks);
        let current_save = Arc::downgrade(&self.save);
        let Some(index) = self.saved_full_reads.reads.iter().position(|r| {
            r.level.dimension() == self.dim.key()
                && r.save.ptr_eq(&current_save)
                && r.outcome.is_none()
        }) else {
            return;
        };
        let mut read = self.saved_full_reads.reads.remove(index).unwrap();
        let outcome = if !self.level_in_place(read.level) {
            Err(SavedBlockReadError::Stale)
        } else {
            self.sample_saved_full_read(read.level, read.pos)
        };
        if !matches!(outcome, Err(SavedBlockReadError::Busy)) {
            read.outcome = Some(outcome);
        }
        self.saved_full_reads.reads.push_back(read);
    }

    fn sample_saved_full_read(&mut self, level: LevelRef, pos: [i32; 3]) -> Outcome {
        use SavedBlockReadError::{Busy, ReadFailed, Unavailable};

        if let Some(material) = self.saved_full_live_material(pos) {
            return Ok(material);
        }
        let col = ChunkPos::new(pos[0] >> 4, pos[2] >> 4);
        let key = (col.x, col.z);
        self.lan_update_streaming();
        if self.world.block_entities.defers_retirement() || self.streaming.owns_full_column(key) {
            return Err(Busy);
        }
        let Some(prepared) = self
            .save
            .load_existing_full(col, self.pack.assets.registry, world_biomes!(self))
            .map_err(|error| {
                log::warn!(
                    "Horizon: cannot prepare saved full column ({}, {}): {error}",
                    col.x,
                    col.z
                );
                ReadFailed
            })?
        else {
            return Ok(ExistingFullBlock::Absent);
        };
        let mut chunk = match prepared.claim(&self.save, |at| {
            self.world.chunks.contains_key(&(at.x, at.z))
        }) {
            Ok(Some(chunk)) => chunk,
            Ok(None) => return self.saved_full_live_material(pos).ok_or(Unavailable),
            Err(ExistingFullRefusal::Stale) => return Err(Busy),
            Err(ExistingFullRefusal::LegacyEntities) => return Err(Unavailable),
            Err(ExistingFullRefusal::Read(_)) => return Err(ReadFailed),
        };

        // As with an ordinary ChunkLoad callback, old saved mobile entities
        // have not joined yet. Keep their exact entity-region record untouched
        // unless ownership transfers to ordinary residency.
        let entities = std::mem::take(&mut chunk.entities);
        // An explicit save-all from either callback might see this temporary
        // terrain without its dormant mobile entities. Use the same save refusal
        // as the game's other incomplete entity visibility passes.
        let _save_pass = horizon_client::join_seq::visibility::PassLease::enter();
        self.streaming
            .install_saved_full_column(&mut self.world, chunk);
        self.world.entities_pending.insert(key);
        self.sync_tick_chunks();
        self.native_chunk_load(self.dim.id(), [col.x, col.z], false);
        let material = self.saved_full_live_material(pos).ok_or(Unavailable);

        // A load listener can add a viewed area or move an ordinary player.
        // Refresh the ordinary stream's ranges before we decide who owns the column.
        self.lan_update_streaming();
        let from = [
            f64::from(col.x * 16),
            f64::from(self.world.shape.min_y),
            f64::from(col.z * 16),
        ];
        let to = [
            from[0] + 16.0,
            f64::from(self.world.shape.max_y()),
            from[2] + 16.0,
        ];
        let has_live_entities = self
            .level_entities_in(level, from, to)
            .is_none_or(|entities| !entities.is_empty())
            || self
                .entity_chunks(&HashSet::from([key]), false)
                .into_iter()
                .any(|(_, entities)| !entities.is_empty());
        if self.streaming.owns_full_column(key)
            || self.world.block_entities.defers_retirement()
            || has_live_entities
        {
            // A listener can claim a ticket or spawn a live entity. Do not
            // discard either. Give the raw saved entities to the normal owner.
            if !entities.is_empty() {
                self.world.queue_entity_nbt(key, entities);
            }
            return material;
        }

        if self.world.modified.remove(&key) {
            let saved = self.with_entities(self.world.chunks.get(&key));
            self.native_full_chunk_snapshots(&saved);
            if let Err(error) =
                self.save
                    .save_later(&saved, self.pack.assets.registry, world_biomes!(self))
            {
                self.world.modified.insert(key);
                if !entities.is_empty() {
                    self.world.queue_entity_nbt(key, entities);
                }
                log::warn!(
                    "Horizon: cannot retire dirty saved full column ({}, {}): {error}",
                    col.x,
                    col.z
                );
                return Err(ReadFailed);
            }
        }

        let removed = self
            .streaming
            .retire_saved_full_column(&mut self.world, key)
            .ok_or(Unavailable)?;
        let unloaded = std::slice::from_ref(&removed);
        self.native_chunks_unloaded(unloaded);
        self.world.modified.unloaded(&key);
        self.unload_chunk_block_entities(unloaded);
        self.sync_tick_chunks();
        material
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_client::chunk::Chunk;
    use horizon_core::nbt::Tag;
    use mod_api::{
        BlockUpdateFlags, ChunkLoadEvent, ChunkUnloadEvent, Hooks, ModEntry, ServerHost,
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
}
