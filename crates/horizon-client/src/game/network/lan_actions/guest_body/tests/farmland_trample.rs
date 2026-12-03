use super::initialize;
use horizon_client::{chunk::Chunk, health::TestLevel, mobs::Mob};
use horizon_core::geometry::Vec3;
use mod_api::{FarmlandTrampleEvent, FarmlandTramplePreEvent, Flow, Hooks, LoopContext, ModEntry};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

const FIELD: [i32; 3] = [3, 63, 5];

struct Probe {
    attempts: Arc<Mutex<Vec<Option<u128>>>>,
    allow_mob: Arc<AtomicBool>,
    legacy_veto: Arc<AtomicBool>,
}

#[mod_api::__subscriptions]
impl Hooks for Probe {
    fn farmland_trample(&self, _: &dyn LoopContext, event: &mut FarmlandTrampleEvent) -> Flow {
        assert_eq!(event.pos, FIELD);
        if self.legacy_veto.load(Ordering::Relaxed) {
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }

    fn farmland_trample_pre(
        &self,
        _: &dyn LoopContext,
        event: &mut FarmlandTramplePreEvent<'_>,
    ) -> Flow {
        assert_eq!(event.pos, FIELD);
        assert_eq!(event.dimension, "minecraft:overworld");
        if let Some(player) = event.player {
            assert_eq!(event.name, format!("guest{player}"));
        } else {
            assert_eq!(event.name, "");
        }
        assert_eq!(event.permission_level, 0);
        self.attempts.lock().unwrap().push(event.player);
        if event.player == Some(13)
            || (event.player.is_none() && self.allow_mob.load(Ordering::Relaxed))
        {
            Flow::Continue
        } else {
            Flow::Cancel
        }
    }
}

#[test]
#[ignore = "daily"]
fn farmland_trample_policy_gates_the_real_landing_without_gating_fall_damage() {
    crate::game::native_entity_refs::tests::run_on_guest_stack(|| {
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let allow_mob = Arc::new(AtomicBool::new(false));
        let legacy_veto = Arc::new(AtomicBool::new(false));
        mod_platform::testing::with_mods(
            vec![ModEntry::new(
                "farmland-policy-test",
                Box::new(Probe {
                    attempts: attempts.clone(),
                    allow_mob: allow_mob.clone(),
                    legacy_veto: legacy_veto.clone(),
                }),
            )]
            .into(),
            || {
                crate::entry::install_client_hooks();
                crate::game::native_guest_turn_tests::with_guests(|game| {
                    game.build_registries();
                    let registry = game.pack.assets.registry;
                    let farmland = registry.default_state("minecraft:farmland").unwrap();
                    let dirt = registry.default_state("minecraft:dirt").unwrap();
                    let wheat = registry.default_state("minecraft:wheat").unwrap();
                    game.world
                        .chunks
                        .insert((0, 0), Arc::new(Chunk::empty(0, 0)));
                    let [x, y, z] = FIELD;

                    for (player, veto, expected) in [
                        (12, false, farmland),
                        (13, false, dirt),
                        (13, true, farmland),
                    ] {
                        legacy_veto.store(veto, Ordering::Relaxed);
                        game.world.set(x, y, z, farmland).unwrap();
                        game.world.set(x, y + 1, z, wheat).unwrap();
                        game.lan
                            .as_mut()
                            .unwrap()
                            .hub
                            .update_guest(player, |guest| {
                                guest.health = 20.0;
                                guest.motion = None;
                                assert!(initialize(game.motion, guest));
                                guest.loaded = true;
                                guest.load_timeout = 0;
                                guest.moves =
                                    vec![([0.0, -9.0, 0.0], false), ([0.0, -1.0, 0.0], true)];
                                guest.position = [3.0, 64.0, 5.0];
                                guest.on_ground = true;
                            })
                            .unwrap();
                        game.guest_server_tick(player);
                        assert_eq!(game.world.block(x, y, z), expected);
                        if expected == farmland {
                            assert_eq!(game.world.block(x, y + 1, z), wheat);
                        }
                        assert_eq!(
                            game.lan.as_ref().unwrap().hub.guest(player).unwrap().health,
                            13.0
                        );
                    }
                    assert_eq!(&*attempts.lock().unwrap(), &[Some(12), Some(13)]);
                    legacy_veto.store(false, Ordering::Relaxed);

                    let cow = game.res.mob_types().get("minecraft:cow").unwrap().clone();
                    for (griefing, allowed, expected) in [
                        (false, false, farmland),
                        (true, false, farmland),
                        (true, true, dirt),
                    ] {
                        assert!(game.ui.rules.set(
                            "mob_griefing",
                            horizon_client_core::gamerules::Value::Bool(griefing),
                        ));
                        allow_mob.store(allowed, Ordering::Relaxed);
                        game.world.set(x, y, z, farmland).unwrap();
                        game.world.set(x, y + 1, z, wheat).unwrap();
                        let mut mob = Mob::new(71, cow.clone(), Vec3::new(3.5, 64.0, 5.5), 0.0);
                        mob.fall_distance = 9.0;
                        mob.velocity.y = -0.5;
                        let before = mob.health;
                        let mut events = Vec::new();
                        {
                            let world = game.mob_world_base(&[]);
                            let mut damage = TestLevel::new(0);
                            mob.travel(&world, &mut damage.level(), Vec3::ZERO, &mut events);
                        }
                        assert!(
                            mob.health < before && mob.on_ground,
                            "cow must land and take damage, got {:?} and {events:?}",
                            mob.position,
                        );
                        game.mobs.push(mob);
                        game.handle_mob_events(events).unwrap();
                        assert_eq!(game.world.block(x, y, z), expected);
                        if !allowed {
                            assert_eq!(game.world.block(x, y + 1, z), wheat);
                        }
                        game.mobs.remove(0);
                    }
                    assert_eq!(
                        &*attempts.lock().unwrap(),
                        &[Some(12), Some(13), None, None]
                    );
                });
            },
        );
    });
}
