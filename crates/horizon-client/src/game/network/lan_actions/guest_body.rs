//! Restore the guest's first body without borrowing another player's RNG.
use super::*;
use horizon_client::{
    lan::guest::Guest,
    motion::{MotionResources, PlayerInsideAction, PlayerMotion},
};
use horizon_core::{geometry::Vec3, random::RandomSource};

pub(super) fn initialize(resources: &MotionResources, guest: &mut Guest) -> bool {
    let p = Vec3::new(guest.position[0], guest.position[1], guest.position[2]);
    let Ok(motion) = PlayerMotion::new(resources, p) else {
        return false;
    };
    guest.motion = Some(Box::new(motion));
    let entity_id = guest.entity_id as u32;
    let accepted_hit = guest.carried_hit.take();
    if let Some(motion) = guest.motion.as_mut() {
        motion.health.accepted_hit = accepted_hit;
        motion.random = horizon_client::mobs::entity_random(entity_id, p);
    }
    // The first body after joining burns, breathes and falls on as saved.
    let g = &mut *guest;
    if let Some(saved) = g.loaded_body.take()
        && let Some(m) = g.motion.as_mut()
    {
        saved.apply(m);
        let _ = m.set_walking_speed_base(g.abilities.walking_speed);
        // LivingEntity.readAdditionalSaveData: the saved attributes.
        let _ = m.apply_saved_attributes(g.saved.as_ref().and_then(|t| t.get("attributes")));
        // Player.readAdditionalSaveData: a loaded player with a zero XpSeed
        // draws one from its own Entity.random.
        if g.xp_seed == 0 {
            g.xp_seed = m.random.next_int();
        }
    }
    // ServerPlayer.restoreFrom: a body that follows another takes its
    // attributes (a scale of 0.1 stays 0.1 after a respawn or a trip
    // to another level).
    let g = &mut *guest;
    if let Some(carried) = g.carried_attributes.take()
        && let Some(m) = g.motion.as_mut()
    {
        let _ = m.apply_saved_attributes(Some(&carried));
    }
    if let (Some(m), Some(ticks)) = (guest.motion.as_mut(), guest.carried_ticks.take()) {
        m.health.tick_count = ticks;
    }
    // The saved golden hearts go on the first body of a player who
    // has been here before.
    let saved = guest.saved_absorption.take();
    if let (Some(m), Some(amount)) = (guest.motion.as_mut(), saved) {
        let _ = m.internal_set_absorption(amount);
    }
    let kept = guest.logs_kept.take();
    if let (Some(m), Some((hurts, attacks))) = (guest.motion.as_mut(), kept) {
        m.hurt_log = hurts;
        m.attack_log = attacks;
    }
    true
}

/// The rest of a guest's tick, handed to `guest_server_tick` by its caller so that the mod point
/// stays the one entry of the guest's body: `recorded` is the scoreboard record the tail updates,
/// `ran` says whether the body's turn ran the tail (the caller runs it in a turn of its own if not).
#[derive(Default)]
pub(super) struct MergedTail {
    pub(super) recorded: crate::game::scoreboard::Recorded,
    pub(super) ran: bool,
}

thread_local! {
    pub(super) static MERGED_TAIL: std::cell::RefCell<Option<MergedTail>> =
        const { std::cell::RefCell::new(None) };
}

impl Game<'_> {
    fn guest_food_tick(&mut self) {
        let Some(player) = self.player.as_mut() else {
            return;
        };
        let rules = self.world.health_rules;
        let resources = &self.health_resources;
        let _ = player.peaceful_regeneration(&self.loop_context, rules);
        if !mod_api::__private::listened(mod_api::HookId::PlayerEnvironmentDamagePre) {
            let _ = player.food_tick(
                &self.loop_context,
                crate::game::entity::damage_level_of!(self),
                resources,
                rules,
            );
            return;
        }
        let level = crate::game::entity::damage_level_of!(self);
        let Ok(Some(amount)) = player.plan_food_tick(&self.loop_context, level, resources, rules)
        else {
            return;
        };
        let Ok((hit, admitted)) = player.start_starvation_hurt(level, resources, rules, amount)
        else {
            return;
        };
        let mut cancel = false;
        if let Some(damage) = admitted.filter(|damage| *damage > 0.0)
            && let Some(player) = self.native_acting_player()
        {
            self.native_player_environment_damage_pre(
                mod_api::__private::PlayerEnvironmentDamagePreCall {
                    player,
                    damage_type: "minecraft:starve",
                    damage,
                    cancel: &mut cancel,
                },
            );
        }
        if !cancel && let Some(player) = self.player.as_mut() {
            let _ = player.finish_starvation_hurt(
                crate::game::entity::damage_level_of!(self),
                &self.health_resources,
                rules,
                hit,
                amount,
            );
        }
    }

    fn motion_world_for_guest(
        &mut self,
        just_stopped_gliding: bool,
    ) -> Option<MotionWorld<'_, '_, '_>> {
        let landing_equipment = acting_landing_equipment!(self, just_stopped_gliding);
        let player = self.player.as_mut()?;
        Some(MotionWorld {
            landing_equipment,
            entities: &[],
            player,
            scene: &mut self.world,
            assets: &self.pack.assets,
            collision_binding: self.collision,
            resources: self.motion,
            health: &self.health_resources,
            loop_context: &self.loop_context,
            damage_hooks: &self.damage_hooks,
            tag_items: Some(world_items!(self)),
            block_registries: Some(&self.pack.block_registries),
        })
    }

    fn guest_block_damage_with_reactions(
        &mut self,
        from: Vec3,
        just_stopped_gliding: bool,
    ) -> horizon_client::Result<()> {
        let Some(mut world) = self.motion_world_for_guest(just_stopped_gliding) else {
            return Ok(());
        };
        let plan = world.plan_server_block_damage(from)?;
        for action in plan {
            if world.player.health.dead_or_dying() {
                break;
            }
            match action {
                PlayerInsideAction::Apply(step) => world.apply_inside_action(step)?,
                PlayerInsideAction::LavaDamage => {
                    let source = "minecraft:lava";
                    let Some((hit, admitted)) = world.start_environment_hurt(source, 4.0)? else {
                        continue;
                    };
                    if let Some(damage) = admitted.filter(|damage| *damage > 0.0) {
                        let cancel = self.player_environment_damage_cancels(source, damage);
                        let Some(resumed) = self.motion_world_for_guest(just_stopped_gliding)
                        else {
                            return Ok(());
                        };
                        world = resumed;
                        if cancel {
                            continue;
                        }
                    }
                    if world.finish_environment_hurt(hit)? {
                        world.broadcast_lava_burn();
                    }
                }
            }
        }
        world.finish_server_block_damage()
    }

    /// The guest's body on the server each tick: ServerPlayer.tick's damage
    /// clock and Entity.baseTick's fluid phase (burning), then for each move
    /// ServerPlayer.doCheckFallDamage (the fall distance grows while they go
    /// down and hurts them where they land, as the host's own landing does;
    /// water resets it, lava halves it) and checkMovementStatistics (the
    /// exhaustion of sprinting and swimming), then LivingEntity.baseTick's
    /// hazards (drowning, lava, fire blocks, suffocation, the void), and
    /// regeneration and the food tick (ServerPlayer.doTick). Their hurt
    /// sounds are heard at the guest.
    pub(super) fn guest_server_tick(&mut self, conn: u32) {
        self.guest_replay(conn);
        self.guest_vehicle_tick(conn);
        // The last move's fall stands in for the server's delta movement.
        let Some(host) = self.lan.as_mut() else {
            return;
        };
        let fell = host
            .hub
            .guest(conn)
            .and_then(|g| g.moves.last().map(|m| m.delta()[1]))
            .unwrap_or(0.0);
        self.guest_glide_tick(conn, fell);
        let Some((moves, from_ground, just_stopped_gliding)) = self.lan.as_mut().and_then(|host| {
            host.hub.update_guest(conn, |g| {
                let moves = std::mem::take(&mut g.moves);
                let from_ground = if moves.is_empty() {
                    g.on_ground
                } else {
                    g.moves_from_ground
                };
                let just_stopped_gliding = std::mem::take(&mut g.glide_ended_for_impact);
                (moves, from_ground, just_stopped_gliding)
            })
        }) else {
            return;
        };
        let g = self.lan.as_ref().unwrap().hub.guest(conn).unwrap();
        // Each move the player sent put it somewhere (`handleMovePlayer`'s `setPos`).
        let (id, end) = (g.entity_id as u32, g.position);
        self.entity_section_walked(id, end, moves.iter().map(|m| m.delta()));
        let g = self.lan.as_ref().unwrap().hub.guest(conn).unwrap();
        if g.spectator() {
            // ServerPlayer.doTick runs the player's whole tick for a spectator
            // too, unless its box touches an unloaded chunk
            // (`touchingUnloadedChunk`): its effects (LivingEntity.baseTick),
            // Player.aiStep's tickRegeneration and foodData.tick go on while
            // it watches (#11312). The hazards, the travel and the movement
            // statistics below are what a spectator's body skips.
            let (at, body) = (g.position, g.dimensions());
            let loaded =
                !touching_unloaded_chunk(at, body, |x, z| self.world.chunks.contains_key(&(x, z)));
            if !g.effects.list.is_empty() {
                self.as_guest(conn, |game| game.tick_mob_effects());
            }
            self.as_guest(conn, |game| {
                horizon_client::server_impulse::spectator_tick(
                    game.player.as_mut(),
                    !moves.is_empty(),
                );
                game.handle_shoulder_entities();
                if !loaded {
                    return;
                }
                if let Some(player) = game.player.as_mut() {
                    // Entity.baseTick's clocks (hurtTime, invulnerableTime) run too.
                    player.health.advance_clock();
                }
                game.guest_food_tick();
                if let Some(player) = game.player.as_mut() {
                    let events = std::mem::take(&mut player.events);
                    game.remove_pending_shoulder_entities();
                    game.record_combat(&events);
                }
            });
            if loaded && let Some(host) = self.lan.as_mut() {
                host.hub.update_guest(conn, |g| g.tick_head_turn(false));
            }
            return;
        }
        let at = g.position;
        let dimensions = g.dimensions();
        let (sneaking, sleeping) = (g.sneaking, g.sleeping);
        let riding = g.vehicle.is_some();
        if g.motion
            .as_ref()
            .is_some_and(|m| m.auto_spin_attack_ticks > 0)
        {
            self.as_guest(conn, |game| game.server_spin_attack());
        }
        let in_wall = !sleeping && self.in_wall(conn, at, dimensions);
        // `Entity.doCheckFallDamage` per move, at that move's end
        // (`handleMovePlayer`'s `setPos`): skipped whole — no fall distance
        // gained, landed or reset — while the box touches an unloaded chunk.
        let move_touching: Vec<bool> = {
            let mut at = Vec3::new(end[0], end[1], end[2]);
            for m in moves.iter().rev() {
                let d = m.delta();
                at = Vec3::new(at.x - d[0], at.y - d[1], at.z - d[2]);
            }
            moves
                .iter()
                .map(|m| {
                    let d = m.delta();
                    at = Vec3::new(at.x + d[0], at.y + d[1], at.z + d[2]);
                    touching_unloaded_chunk([at.x, at.y, at.z], dimensions, |x, z| {
                        self.world.chunks.contains_key(&(x, z))
                    })
                })
                .collect()
        };
        let mut soul = None;
        // What the guest's record says before its turn: a turn that leaves it so, in the blocks'
        // quiet, needs no turn of its own for what follows it.
        let quiet = self
            .lan
            .as_ref()
            .and_then(|host| host.hub.guest(conn))
            .map(QuietTurn::of);
        let mut merged = false;
        let mut blocking = false;
        let events = self.as_guest(conn, |game| {
            blocking = game.player_is_blocking();
            let leather_boots = super::super::worn_boots::leather_boots(&game.armor);
            let freeze_immune = game.wears_freeze_immune();
            let burn_immune = game.wears_burn_from_stepping_immunity();
            let breathes_under_water = game.player_breathes_under_water();
            let boat = game.riding_boat_fluid_box();
            // LivingEntity.getAirSupply reduction: the helmet's Respiration
            // level, which the window's sync_player_body sets but a served
            // guest's own body tick must set too.
            let respiration = game.armor[0]
                .as_ref()
                .map_or(0, |s| s.enchantment_level("minecraft:respiration") as i32);
            let Some(mut w) = game.motion_world_for_guest(just_stopped_gliding) else {
                return (Vec::new(), None);
            };
            // A hurt another entity landed before this tick marked the
            // velocity (Entity.markHurt) with the knockback it gave: in
            // 26.4 every entity ticks (`EntityTickList.forEach`) before
            // `ChunkMap.sendEntityChanges`, and the guest precedes the mob
            // that hit it, so the packet carries that velocity as it stood,
            // not decayed by this tick's travel below. Snapshot it here;
            // a hurt this tick itself deals still goes out after travel.
            let marked_before = w.player.health.sync_velocity.then_some(w.player.velocity);
            w.player.fluids.boat = boat;
            w.player.respiration = respiration;
            w.player.health.advance_clock();
            let _ = w.fluid_base_tick();
            w.player.ground.on_ground = from_ground;
            // Player.aiStep: a flying player that isn't riding starts every tick
            // with no fall distance, so flying down in creative and switching to
            // survival lands without the flight's distance.
            if w.player.flying && !riding {
                w.player.fall_distance = 0.0;
            }
            // LivingEntity.aiStep: Slow Falling and Levitation reset the fall
            // distance every tick, outside the unloaded-chunk guard below.
            if w.player.status.slow_falling || w.player.status.levitation.is_some() {
                w.player.fall_distance = 0.0;
            }
            let travelled: Vec<[f64; 3]> = moves.iter().map(|m| m.delta()).collect();
            // The tick's whole movement, for the delta movement a glide's wall
            // hit reads (`handleMovePlayer` gives the server copy the client's
            // own movement).
            let tick_movement = travelled.iter().fold(Vec3::ZERO, |sum, d| {
                sum.add_vector(Vec3::new(d[0], d[1], d[2]))
            });
            // Entity.move's movementThisTick: each move, from where the
            // tick's first one started.
            let end = w.player.position;
            let start = travelled
                .iter()
                .fold(end, |p, d| p.subtract(Vec3::new(d[0], d[1], d[2])));
            w.player.history.clear();
            let mut from = start;
            for d in &travelled {
                let delta = Vec3::new(d[0], d[1], d[2]);
                let to = from.add_vector(delta);
                w.player
                    .history
                    .add(horizon_world::entity_move::MovementRecord {
                        from,
                        to,
                        original: Some(delta),
                    });
                from = to;
            }
            let _ = w.server_stuck_in_blocks(start);
            let mut move_start = horizon_client::server_impulse::MoveStart::of(&w);
            // Where the first move that went up ended, if one did, and whether the player
            // was alive then: the hazards below may kill it later in this tick.
            let mut rose = None;
            let mut at = start;
            let had_moves = !moves.is_empty();
            for ((queued, moved), touching) in moves
                .into_iter()
                .zip(travelled.iter().copied())
                .zip(move_touching.iter().copied())
            {
                let on_ground = queued.on_ground;
                let movement = Vec3::new(moved[0], moved[1], moved[2]);
                at = at.add_vector(movement);
                let events_before = w.player.events.len();
                let landed = (|| -> horizon_client::Result<()> {
                    w.set_on_ground_with_movement(
                        on_ground,
                        queued.horizontal_collision,
                        movement,
                    )?;
                    w.player.collision.horizontal = queued.horizontal_collision;
                    w.player.collision.vertical = queued.vertical_collision;
                    w.player.collision.below = queued.vertical_collision_below;
                    let pos = w.legacy_on_position()?;
                    let state = w.block_state(pos)?;
                    if let Some(gear) = &mut w.landing_equipment {
                        gear.set_fall_origin(at);
                    }
                    if !touching {
                        w.check_fall_damage(moved[1], on_ground, state, pos)?;
                    }
                    // handlePlayerPositionChange: a move that goes up ends the fall
                    // (`resetFallDistance`), after that move's own fall check.
                    if moved[1] > 0.0 {
                        w.player.fall_distance = 0.0;
                        rose.get_or_insert((at, !w.player.health.dead_or_dying()));
                    }
                    w.check_movement_statistics(movement)
                })();
                move_start.grounded |= on_ground;
                if let Some(fall) = w
                    .landing_equipment
                    .as_mut()
                    .and_then(|gear| gear.take_paused_fall())
                {
                    game.resolve_player_fall_damage(fall);
                    let Some(motion) = game.motion_world_for_guest(just_stopped_gliding) else {
                        return (Vec::new(), None);
                    };
                    w = motion;
                }
                if let Some(reaction) =
                    horizon_client::landing::take_fall_reaction(&mut w.player.events, events_before)
                {
                    game.apply_fall_reaction(reaction);
                    let Some(motion) = game.motion_world_for_guest(just_stopped_gliding) else {
                        return (Vec::new(), None);
                    };
                    w = motion;
                }
                if landed.is_err() {
                    break;
                }
            }
            // A ServerPlayer travels on the server too
            // (MoveSimulationType.AUTHORITATIVE_SIDE_AND_SERVER), so every tick
            // on a ladder or vine LivingEntity.handleOnClimbable resets its fall
            // distance: climbing down doesn't hurt where it lands (arismoko/horizon#1255).
            if w.climbable().unwrap_or(false) {
                w.player.fall_distance = 0.0;
            }
            horizon_client::server_impulse::end_after_moves(&mut w, &move_start, had_moves);
            // Entity.applyEffectsFromBlocks along those moves: magma, cactus,
            // lit campfires and grown sweet berry bushes hurt (arismoko/horizon#1305).
            w.player.shift_key_down = sneaking;
            let _ = w.player.set_sleeping(sleeping);
            w.player.leather_boots = leather_boots;
            w.player.freeze_immune = freeze_immune;
            w.player.burn_from_stepping_immune = burn_immune;
            w.player.breathes_under_water = breathes_under_water;
            let environment_reactions =
                mod_api::__private::listened(mod_api::HookId::PlayerEnvironmentDamagePre);
            if environment_reactions {
                let _ = game.guest_block_damage_with_reactions(start, just_stopped_gliding);
                let Some(motion) = game.motion_world_for_guest(just_stopped_gliding) else {
                    return (Vec::new(), None);
                };
                w = motion;
            } else {
                let _ = w.server_block_damage(start);
            }
            let _ = w.update_soul_speed_block();
            let air = if !w.player.client_side
                && !w.player.health.dead_or_dying()
                && mod_api::__private::listened(mod_api::HookId::LivingBreathe)
            {
                let step = w.decide_air();
                let mut early_events = std::mem::take(&mut w.player.events);
                let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    step.map(|step| (step, game.fire_player_breathing(step)))
                }));
                // Guest-turn cleanup drains these events on unwind too.
                if !early_events.is_empty()
                    && let Some(player) = game.player.as_mut()
                {
                    early_events.append(&mut player.events);
                    player.events = std::mem::take(&mut early_events);
                }
                let answer = match answer {
                    Ok(answer) => answer,
                    Err(payload) => std::panic::resume_unwind(payload),
                };
                let Some(resumed) = game.motion_world_for_guest(just_stopped_gliding) else {
                    return (early_events, None);
                };
                w = resumed;
                answer
                    .ok()
                    .and_then(|(step, answer)| answer.map(|breath| (step, breath)))
            } else if !w.player.client_side {
                w.decide_air().ok().map(|step| (step, step.breath))
            } else {
                None
            };
            if !environment_reactions {
                if let Some((step, breath)) = air {
                    let _ = w.apply_air(step, breath);
                }
                let _ = w.tick_lava_damage();
                let _ = w.apply_fire_contact();
            } else {
                // Prepare each effect in order. A reaction can change the body,
                // so the next phase must read it after the previous hit.
                for damage_type in ["minecraft:drown", "minecraft:lava", "minecraft:in_fire"] {
                    let prepared = match damage_type {
                        "minecraft:drown" => {
                            let Some((step, breath)) = air else { continue };
                            w.prepare_air_damage(step, breath)
                        }
                        "minecraft:lava" => w.prepare_lava_contact(),
                        _ => w.prepare_fire_contact(),
                    };
                    let Ok(Some(damage)) = prepared else { continue };
                    let Ok(Some((hit, admitted))) = w.start_environment_hurt(damage_type, damage)
                    else {
                        continue;
                    };
                    if let Some(damage) = admitted.filter(|damage| *damage > 0.0) {
                        let cancel = game.player_environment_damage_cancels(damage_type, damage);
                        let Some(motion) = game.motion_world_for_guest(just_stopped_gliding) else {
                            return (Vec::new(), None);
                        };
                        w = motion;
                        if cancel {
                            continue;
                        }
                    }
                    if w.finish_environment_hurt(hit).unwrap_or(false)
                        && damage_type == "minecraft:lava"
                    {
                        w.broadcast_lava_burn();
                    }
                }
            }
            let _ = w.server_hazards_tick(in_wall);
            // LivingEntity.aiStep: a Riptide spin counts down on the server's
            // copy too, or it would stay in the spin pose (eye 0.4) for good.
            // LivingEntity.tick: a changed scale rebuilds the box. Player.tick
            // ends with updatePlayerPose — or, for a passenger, the rideTick
            // path that clears a swim (arismoko/horizon#4509 / arismoko/horizon#3308).
            let _ = if riding {
                w.passenger_pose_tick()
            } else {
                w.server_player_pose_tick()
            };
            let mut events = std::mem::take(&mut w.player.events);
            if landing_helmet_changed(&events) {
                game.apply_equipment();
            }
            if let Some((at, alive)) = rose {
                game.end_tracked_fall(at, alive);
            }
            // Powder snow and cauldrons put the fire out along those moves.
            game.block_extinguish_player(&events);
            // Entity.baseTick: rain puts out a burning player.
            game.rain_extinguish_player();
            // WitherRoseBlock.entityInside along those moves, and an
            // `entity_inside` part's typed effect writes.
            for event in &events {
                match event {
                    MotionEvent::InsideWitherRose => game.wither_rose_contact(),
                    MotionEvent::InsideEffect {
                        id,
                        duration,
                        amplifier,
                    } if game.remote.is_none() && game.ui.difficulty != 0 => {
                        game.give_player_effect(id, *duration, i32::from(*amplifier));
                    }
                    _ => {}
                }
            }
            // ServerGamePacketListenerImpl.handleMovePlayer:
            // Player.checkMovementStatistics for each move.
            for d in travelled {
                game.movement_stats(Vec3::new(d[0], d[1], d[2]));
            }
            // LivingEntity.baseTick: a new block position runs the worn
            // enchantments' location_changed effects (frost walker). A
            // spectator exit since the last tick forces the run in both
            // location paths below, taken once here.
            let force_location_effects = std::mem::take(&mut game.force_location_effects);
            game.location_changed_effects(
                [start.x, start.y, start.z],
                from_ground,
                force_location_effects,
            );
            // LivingEntity.baseTick: outside the world border (the `else` of
            // the in-wall hurt above), then tickEffects.
            game.border_damage(in_wall);
            game.tick_mob_effects();
            // Soul Speed's effects (LivingEntity.baseTick's location_changed
            // and tick effects); its particle goes to the players around.
            soul = game.tick_soul_speed(force_location_effects);
            game.handle_shoulder_entities();
            game.guest_food_tick();
            let landing_equipment = acting_landing_equipment!(game, just_stopped_gliding);
            let Some(player) = game.player.as_mut() else {
                return (Vec::new(), None);
            };
            events.append(&mut player.events);
            player.carry_client_movement(tick_movement);
            let _ = MotionWorld {
                landing_equipment,
                entities: &[],
                player,
                scene: &mut game.world,
                assets: &game.pack.assets,
                collision_binding: game.collision,
                resources: game.motion,
                health: &game.health_resources,
                tag_items: Some(world_items!(game)),
                loop_context: &game.loop_context,
                damage_hooks: &game.damage_hooks,
                block_registries: Some(&game.pack.block_registries),
            }
            .server_travel();
            // LivingEntity.tick, after aiStep: the post-impulse grace counts
            // down, so a wind charge spares the moved-wrongly check and the
            // impulse reset for 40 ticks, not for good.
            player.impulse.tick_grace_time();
            // The food tick and the travel above run after this tick's
            // shoulder poll: a starvation or wall hurt recorded the removal
            // on the body for this drain, the same tick it landed in.
            game.remove_pending_shoulder_entities();
            // LivingEntity.aiStep's pushEntities, after travel: the cramming damage (#20869).
            game.player_cramming();
            // Player.aiStep's entity contacts run with the player's body,
            // even when the level and its mobs are frozen. Flush their damage
            // events and marked velocity through the existing guest path.
            game.touch_pufferfish();
            let Some(player) = game.player.as_mut() else {
                return (events, None);
            };
            // Landing damage from this travel reaches the tracker too.
            let helmet_changed = landing_helmet_changed(&player.events);
            events.append(&mut player.events);
            // ServerEntity.sendChanges sends a marked velocity: the snapshot
            // from before this travel when the hurt predates the tick
            // (`marked_before`), else the velocity as this travel left it.
            let marked = std::mem::take(&mut player.health.sync_velocity);
            let velocity = match marked_before {
                Some(before) if marked => Some(before),
                _ => marked.then_some(player.velocity),
            };
            if helmet_changed {
                game.apply_equipment();
            }
            // Player.causeFallDamage: a fall of 2 blocks or more counts.
            for event in &events {
                if let MotionEvent::Fall(horizon_client::landing::FallEvent::Statistic(cm)) = event
                {
                    game.award_custom_stat("fall_one_cm", *cm);
                }
            }
            game.record_combat(&events);
            game.wear_armor(&events);
            // The sculk step and the rest of the guest's tick (`tail`) are turns of their own after
            // this one; when nothing in this one is told to anyone (no event that is, no damage, no
            // teleport, no effect, nothing changed in the record), they run in it, in the same order.
            #[cfg(test)]
            let allowed = !NO_MERGE.get();
            #[cfg(not(test))]
            let allowed = true;
            if allowed
                && MERGED_TAIL.with_borrow(Option::is_some)
                && gate(40, events.iter().all(inert))
                && gate(41, velocity.is_none())
                && gate(42, soul.is_none())
                && quiet.is_some_and(|q| q.holds(game))
            {
                #[cfg(test)]
                let (no_sculk, no_tail) = (SKIP.get() >> 61 & 1 == 1, SKIP.get() >> 62 & 1 == 1);
                #[cfg(not(test))]
                let (no_sculk, no_tail) = (false, false);
                if !no_sculk {
                    game.sculk_step_on_player();
                    game.tick_player_sculk_events();
                }
                // What the leave of this turn does with the statistics it awarded, before the
                // next turn awards its own (the scoreboard alone hears them).
                let stats = std::mem::take(&mut game.stats.events);
                if !stats.is_empty()
                    && !game.score.board.objectives.is_empty()
                    && let Some(name) = game.lan_acting_name.clone()
                {
                    game.stat_criteria_changed(&name, stats);
                }
                if !no_tail {
                    let sleeping = game.sleeping.is_some();
                    // Out of the cell while it runs, as it may reach hooks of the mods.
                    if let Some(mut tail) = MERGED_TAIL.take() {
                        game.guest_tick_tail(conn, sleeping, &mut tail.recorded);
                        MERGED_TAIL.set(Some(tail));
                    }
                }
                merged = true;
                MERGED_TAIL.with_borrow_mut(|tail| {
                    if let Some(tail) = tail {
                        tail.ran = true;
                    }
                });
            }
            (events, velocity)
        });
        let Some((events, marked)) = events else {
            return;
        };
        if let Some(host) = self.lan.as_mut() {
            host.hub.update_guest(conn, |g| g.tick_head_turn(blocking));
        }
        #[cfg(test)]
        TRACE.with_borrow_mut(|trace| trace.push((conn, merged)));
        if let Some((at, velocity)) = soul
            && let Some(host) = self.lan.as_ref()
        {
            crate::game::lan_particles::send_soul_particle(host, at, velocity);
        }
        if !merged {
            self.as_guest(conn, |game| {
                game.sculk_step_on_player();
                game.tick_player_sculk_events();
                // Entity.restituteMovementAfterCollisions: GameEvent.BOUNCE.
                for event in &events {
                    if matches!(event, MotionEvent::Bounce { .. }) {
                        game.post_entity_event(
                            "minecraft:bounce",
                            horizon_client::mobs::Who::Player,
                        );
                    }
                }
            });
        }
        // ServerPlayer.onInsideBlock and HoneyBlock's slide criterion, for
        // the player who moved: the shared drain. The integrated owner's
        // serving turn already drained them in `record_combat` (exactly
        // once, in-turn); a LAN guest's drain is here.
        if !self.conn_is_integrated_owner(conn) {
            self.as_guest(conn, |game| game.drain_motion_triggers(&events));
        }
        for event in events {
            match event {
                MotionEvent::Health(horizon_client::health::HealthEvent::DamageBroadcast {
                    source,
                }) => self.guest_damage_broadcast(conn, source),
                // LivingEntity.playHurtSound: the server's `Entity.playSound`
                // reaches every player around but the hurt one, whose own
                // client plays it from handleDamageEvent (arismoko/horizon#4149).
                MotionEvent::HurtSound(sound) => self.guest_hurt_sound(conn, sound),
                MotionEvent::LavaBurn { pitch } => self.guest_lava_burn(conn, pitch),
                // LivingEntity.checkFallDamage: the crumbs reach every player.
                MotionEvent::Fall(horizon_client::landing::FallEvent::Particles {
                    state,
                    position,
                    count,
                    speed,
                }) => self.landing_dust(state, position, count, speed),
                // A block's own sound names no player: the guest hears it too.
                MotionEvent::Fall(horizon_client::landing::FallEvent::Sound {
                    sound,
                    position: Some(pos),
                    volume,
                    pitch,
                }) if sound.block_sound().is_some() => {
                    if let Some(name) = sound.block_sound() {
                        let at = [
                            f64::from(pos.x) + 0.5,
                            f64::from(pos.y) + 0.5,
                            f64::from(pos.z) + 0.5,
                        ];
                        self.audio.play_unshared(name, Some(at), volume, pitch);
                        self.send_level_sound(LevelSound::new(name, at, volume, pitch), None);
                    }
                }
                // LivingEntity.causeFallDamage, and HoneyBlock.fallOn's
                // `entity.playSound`: Player.playSound skips the guest, whose
                // own client plays it; everyone else hears it.
                MotionEvent::Fall(horizon_client::landing::FallEvent::Sound {
                    sound,
                    volume,
                    pitch,
                    ..
                }) => {
                    if let Some(name) = sound.player_fall_sound() {
                        self.audio.play_unshared(name, Some(at), volume, pitch);
                        self.send_level_sound(LevelSound::new(name, at, volume, pitch), Some(conn));
                    }
                }
                // Player.causeFallDamage, mayfly: the mods hear the landing.
                MotionEvent::Fall(horizon_client::landing::FallEvent::FlyableFall {
                    distance,
                    multiplier,
                }) => {
                    if let Some((uuid, id, name)) = self
                        .lan
                        .as_ref()
                        .and_then(|host| host.hub.guest(conn))
                        .map(|g| (g.uuid, g.entity_id, g.name.clone()))
                    {
                        self.as_guest(conn, |game| {
                            game.native_player_flyable_fall(uuid, id, &name, distance, multiplier);
                        });
                    }
                }
                // HoneyBlock.fallOn: entity event 54, including the player who
                // landed (`broadcastEntityEvent` has no excluded player).
                MotionEvent::Fall(horizon_client::landing::FallEvent::Broadcast(event))
                    if horizon_client::landing::honey_particle_count(event as i8).is_some() =>
                {
                    if let Some(host) = self.lan.as_ref()
                        && let Some(id) = host.hub.guest(conn).map(|g| g.entity_id)
                    {
                        host.hub.entity_event(id, event as i8);
                    }
                }
                MotionEvent::Fall(horizon_client::landing::FallEvent::BlockFallSound {
                    position,
                    state,
                }) => {
                    let entity = self
                        .lan
                        .as_ref()
                        .and_then(|host| host.hub.guest(conn))
                        .map(|g| (g.entity_id as u32, "minecraft:player"));
                    let sound = self.block_sound_type(
                        [position.x, position.y, position.z],
                        state,
                        entity,
                        mod_api::BlockSoundCause::Fall,
                    );
                    self.audio.play_unshared(
                        &sound.fall,
                        Some(at),
                        sound.volume * 0.5,
                        sound.pitch * 0.75,
                    );
                    self.send_level_sound(
                        // `Player.playSound` plays in the players' source.
                        LevelSound::new(&sound.fall, at, sound.volume * 0.5, sound.pitch * 0.75)
                            .in_source(mod_api::SoundSource::Players),
                        Some(conn),
                    );
                }
                MotionEvent::Fall(horizon_client::landing::FallEvent::FootwearSound(name)) => {
                    self.audio.play_unshared(name, Some(at), 1.0, 1.0);
                    self.send_level_sound(
                        LevelSound::new(name, at, 1.0, 1.0)
                            .in_source(mod_api::SoundSource::Players),
                        None,
                    );
                }
                MotionEvent::Fall(horizon_client::landing::FallEvent::HelmetSound {
                    name,
                    eye,
                }) => {
                    let seed = self.world.random.next_long();
                    self.play_sound_to(
                        crate::game::commands::Target::Guest(conn),
                        name,
                        eye,
                        1.0,
                        1.0,
                        mod_api::SoundSource::Players.index(),
                        seed,
                    );
                }
                MotionEvent::Fall(event) => {
                    let player = self
                        .lan
                        .as_ref()
                        .and_then(|host| host.hub.guest(conn))
                        .map(|g| g.uuid);
                    // The rule's own game event goes out as the player whose
                    // landing it was (`FarmlandBlock.turnToBaseBlock`'s change,
                    // `TurtleEggBlock.decreaseEggs`' destroy): a sculk sensor, a
                    // calibrated sensor and a warden hear it.
                    if let Some(vibration) = self.landing_block_updates(player, &event) {
                        self.as_guest(conn, |game| game.post_landing_vibration(vibration));
                    }
                }
                // PowderSnowBlock.entityInside: every player around sees the
                // snowflake (`ServerLevel.sendParticles`).
                MotionEvent::Snowflake { position, velocity } => {
                    if let Some(host) = self.lan.as_ref() {
                        crate::game::lan_particles::send_snowflake_particle(
                            host,
                            [position.x, position.y, position.z],
                            [velocity.x, velocity.y, velocity.z],
                        );
                    }
                }
                // LivingEntity.baseTick's entity event 67, to every client
                // tracking the guest and its own; this window draws it too.
                // A mod's other bubble count goes out as particles instead.
                MotionEvent::Drown(bubbles) => {
                    if !self.drown_bubbles(at, [0.0; 3], bubbles) {
                        continue;
                    }
                    if let Some(host) = self.lan.as_ref()
                        && let Some(g) = host.hub.guest(conn)
                    {
                        host.hub
                            .entity_event(g.entity_id, crate::game::combat::DROWN_EVENT);
                    }
                    self.drown_particles(at, [0.0; 3], 8);
                }
                // HoneyBlock.maybeDoSlideEffects: the slide criterion fired
                // with the shared drain above; the sound reaches the others
                // (Player.playSound excludes the player, whose client plays
                // it), the entity event 53 everyone around.
                MotionEvent::HoneySlide {
                    sound, particles, ..
                } => {
                    let Some((id, at)) = self
                        .lan
                        .as_ref()
                        .and_then(|host| host.hub.guest(conn))
                        .map(|g| (g.entity_id, g.position))
                    else {
                        continue;
                    };
                    if sound {
                        let name = "minecraft:block.honey_block.slide";
                        self.audio.play_unshared(name, Some(at), 1.0, 1.0);
                        self.send_level_sound(LevelSound::new(name, at, 1.0, 1.0), Some(conn));
                    }
                    if particles {
                        self.honey_slide_particles(at);
                        if let Some(host) = self.lan.as_ref() {
                            host.hub.entity_event(id, 53);
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(v) = marked {
            if mod_api::__private::listened(mod_api::HookId::PlayerVelocity)
                && let Some((uuid, name)) = self
                    .lan
                    .as_ref()
                    .and_then(|host| host.hub.guest(conn))
                    .map(|g| (g.uuid, g.name.clone()))
            {
                self.native_player_velocity(uuid, &name, [v.x, v.y, v.z]);
            }
            if let Some(g) = self.lan.as_ref().and_then(|host| host.hub.guest(conn)) {
                g.send(&C::SetEntityMotion(play::SetEntityMotion {
                    id: g.entity_id,
                    velocity: [v.x, v.y, v.z],
                }));
            }
        }
    }
}

fn landing_helmet_changed(events: &[MotionEvent]) -> bool {
    events.iter().any(|event| {
        matches!(
            event,
            MotionEvent::Fall(horizon_client::landing::FallEvent::HelmetWorn)
        )
    })
}

impl Game<'_> {
    /// `ServerPlayer.resetFallDistance` for a move that went up: the tracked fall ends, and
    /// `fall_from_height` measures it from where it began to `at`, where that move ended. A
    /// later move of the same tick may have taken the player further. `alive` is the player's
    /// state at that move (`getHealth() > 0`): a death later in the tick does not undo it.
    fn end_tracked_fall(&mut self, at: Vec3, alive: bool) {
        let Some(start) = self.adv.marks.fall.take() else {
            return;
        };
        if !alive {
            return;
        }
        let Some(player) = self.player.as_mut() else {
            return;
        };
        let end = std::mem::replace(&mut player.position, at);
        self.trigger_distance("minecraft:fall_from_height", start);
        if let Some(player) = self.player.as_mut() {
            player.position = end;
        }
    }
}

/// A condition of the gate; in a test, one the test has switched off (`SKIP`, a bit a condition)
/// counts as met, to see which conditions the tests depend on.
#[inline(always)]
fn gate(i: u32, met: bool) -> bool {
    #[cfg(test)]
    if SKIP.get() >> i & 1 == 1 {
        return true;
    }
    #[cfg(not(test))]
    let _ = i;
    met
}

// Test only: the gate's conditions to treat as met (bit `i` for the condition of `holds` at place
// `i`; `OUTER` and after for the ones in `guest_server_tick_inner`).
#[cfg(test)]
thread_local! {
    pub(super) static SKIP: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
/// Test only: the conditions of `holds`, in order.
#[cfg(test)]
pub(super) const HOLDS: &[&str] = &[
    "at == self.position",
    "game.yaw.to_bits() == self.yaw",
    "game.pitch.to_bits() == self.pitch",
    "!game.rotation_forced",
    "p.ground.on_ground == self.on_ground",
    "p.sprinting == self.sprinting",
    "p.fall_flying == self.fall_flying",
    "game.acting_abilities == Some(self.abilities)",
    "p.flying == self.abilities.flying",
    "p.may_fly == self.abilities.may_fly",
    "p.flying_speed.to_bits() == self.abilities.flying_speed.to_bits()",
    "p.invulnerable == self.abilities.invulnerable",
    "!p.health.dead_or_dying()",
    "p.health.indicated_dir.is_none()",
    "!p.teleported",
    "p.events.iter().all(inert)",
    "p.health.food.food == self.food",
    "game.riding == self.vehicle",
    "game.sleeping == self.bed",
    "game.mode_id() == self.game_mode",
    "!self.handover",
    "game.potions.effects.list.is_empty()",
    "game.container.is_none()",
    "game.craft_table.is_none()",
    "game.guest_packets.is_empty()",
    "game.guest_entity_events.is_empty()",
    "game.guest_cooldowns.is_empty()",
    "game.guest_player_sounds.is_empty()",
    "game.guest_level_sounds.is_empty()",
    "game.guest_equipment_breaks.is_empty()",
    "!horizon_client::block_contact::has_pending()",
];
/// Test only: where the conditions of `guest_server_tick_inner` start in `SKIP`.
#[cfg(test)]
pub(super) const OUTER: u32 = 40;

// Test only: for each turn of a body, the connection and whether the sculk step and the tail ran
// in it.
#[cfg(test)]
thread_local! {
    pub(super) static TRACE: std::cell::RefCell<Vec<(u32, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Whether a turn's event is one nothing is done for after the turn (the events it is told to
/// anyone with are not): a landing, a recorded move, a step sound, a swim, a waypoint, or a
/// health update or statistic that `record_combat` leaves alone.
fn inert(event: &MotionEvent) -> bool {
    use horizon_client::health::HealthEvent;
    match event {
        MotionEvent::Landing { .. }
        | MotionEvent::Recorded { .. }
        | MotionEvent::Emission { .. }
        | MotionEvent::Chime { .. }
        | MotionEvent::Swim { .. }
        | MotionEvent::Waypoint { .. } => true,
        MotionEvent::Health(HealthEvent::Updated { .. }) => true,
        MotionEvent::Health(HealthEvent::Statistic { name, .. }) => {
            !matches!(*name, "resisted" | "absorbed" | "blocked" | "jump")
        }
        _ => false,
    }
}

/// A guest's record as its turn found it, to tell whether the turn left it so.
#[derive(Clone, Copy)]
struct QuietTurn {
    position: [u64; 3],
    yaw: u32,
    pitch: u32,
    on_ground: bool,
    sprinting: bool,
    vehicle: Option<u32>,
    bed: Option<[i32; 3]>,
    game_mode: i32,
    fall_flying: bool,
    food: i32,
    handover: bool,
    abilities: horizon_client::lan::abilities::PlayerAbilities,
}

impl QuietTurn {
    fn of(g: &horizon_client::lan::guest::Guest) -> Self {
        Self {
            position: g.position.map(f64::to_bits),
            yaw: g.yaw.to_bits(),
            pitch: g.pitch.to_bits(),
            on_ground: g.on_ground,
            sprinting: g.sprinting,
            vehicle: g.vehicle,
            bed: g.bed,
            game_mode: g.game_mode,
            fall_flying: g.fall_flying,
            food: g.food,
            handover: g.handover.is_some(),
            abilities: g.abilities,
        }
    }

    /// Whether the body in `game` (the guest's, swapped in) is what the record says and nothing
    /// is waiting to be told: what `leave_guest` would write back and the next turn read again
    /// are what they are now.
    fn holds(&self, game: &Game<'_>) -> bool {
        let Some(p) = game.player.as_ref() else {
            return false;
        };
        let at = [p.position.x, p.position.y, p.position.z].map(f64::to_bits);
        gate(0, at == self.position)
            && gate(1, game.yaw.to_bits() == self.yaw)
            && gate(2, game.pitch.to_bits() == self.pitch)
            && gate(3, !game.rotation_forced)
            && gate(4, p.ground.on_ground == self.on_ground)
            && gate(5, p.sprinting == self.sprinting)
            && gate(6, p.fall_flying == self.fall_flying)
            && gate(7, game.acting_abilities == Some(self.abilities))
            && gate(8, p.flying == self.abilities.flying)
            && gate(9, p.may_fly == self.abilities.may_fly)
            && gate(
                10,
                p.flying_speed.to_bits() == self.abilities.flying_speed.to_bits(),
            )
            && gate(11, p.invulnerable == self.abilities.invulnerable)
            && gate(12, !p.health.dead_or_dying())
            && gate(13, p.health.indicated_dir.is_none())
            && gate(14, !p.teleported)
            && gate(15, p.events.iter().all(inert))
            && gate(16, p.health.food.food == self.food)
            && gate(17, game.riding == self.vehicle)
            && gate(18, game.sleeping == self.bed)
            && gate(19, game.mode_id() == self.game_mode)
            && gate(20, !self.handover)
            && gate(21, game.potions.effects.list.is_empty())
            && gate(22, game.container.is_none())
            && gate(23, game.craft_table.is_none())
            && gate(24, game.guest_packets.is_empty())
            && gate(25, game.guest_entity_events.is_empty())
            && gate(26, game.guest_cooldowns.is_empty())
            && gate(27, game.guest_player_sounds.is_empty())
            && gate(28, game.guest_level_sounds.is_empty())
            && gate(29, game.guest_equipment_breaks.is_empty())
            && gate(30, !horizon_client::block_contact::has_pending())
    }
}

#[cfg(test)]
thread_local! {
    /// Test only: no turn runs the sculk step and the tail in the body's, as before.
    pub(super) static NO_MERGE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
#[path = "guest_body/tests.rs"]
mod tests;

impl Game<'_> {
    /// `Entity.tickCount` of the player in place (the guest swapped in, or the host).
    pub(in crate::game) fn own_tick_count(&self) -> Option<i32> {
        self.player.as_ref().map(|p| p.health.tick_count)
    }
}
