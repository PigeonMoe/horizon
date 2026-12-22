use super::*;
use crate::game::{Audio, Options, Progress, Settings, load_resources};
use horizon_client::{chunk::Chunk, motion::PlayerMotion};
use horizon_core::position::ChunkPos;
use mod_api::{Flow, Hooks, Host, MobBlockChangePreEvent, ModEntry};
use mod_platform::testing::with_mods;
use std::sync::{Arc, Mutex};
fn with_game(test: impl FnOnce(&mut Game<'_>)) {
    let root = std::path::PathBuf::from(std::env::var_os("HORIZON_TEST_RESOURCES").unwrap());
    let settings = Settings::default();
    let loaded = load_resources(
        horizon_assets::resource_source::ResourceRoot::directory(root.clone()),
        Vec::new(),
        None,
        &root,
        &settings,
        std::time::Instant::now(),
        false,
        crate::game::execution_role::ExecutionRole::IntegratedServer,
        &Progress::new(),
        &mut |_, _| unreachable!(),
    )
    .unwrap();
    let mut options = Options::parse(std::iter::empty()).unwrap().unwrap();
    options.resources = root.clone();
    options.game_dir = Some(
        std::path::PathBuf::from(std::env::var_os("HORIZON_HOME").unwrap())
            .join(format!("h116-{:?}", std::thread::current().id())),
    );
    options.execution_role = crate::game::execution_role::ExecutionRole::IntegratedServer;
    let mut game = Game::new(
        &loaded.resources,
        loaded.pack,
        loaded.gui.unwrap(),
        options,
        settings,
        Audio::silent(&horizon_assets::resource_source::ResourceSource::directory(
            root.clone(),
        )),
        None,
    )
    .unwrap();
    game.native_lifecycle
        .begin_open(mod_api::Authority::IntegratedServer);
    game.build_registries();
    game.set_allow_commands(true);

    game.world
        .chunks
        .insert((0, 0), Arc::new(Chunk::empty(0, 0)));
    game.block_ticks
        .add_empty_chunk(ChunkPos::new(0, 0))
        .unwrap();
    game.player = Some(PlayerMotion::new(game.motion, Vec3::new(2.5, 200.0, 2.5)).unwrap());
    game.creative = true;
    assert!(game.run_command("forceload add 0 0"));
    assert!(game.run_command("tick freeze"));
    assert!(game.run_command("fill 0 198 0 15 199 15 stone"));
    test(&mut game);
}

fn source(game: &mut Game<'_>, x: i32, z: i32, block: &str) {
    assert!(game.world.chunks.contains_key(&(0, 0)));
    assert!(game.run_command(&format!("setblock {x} 199 {z} end_stone strict")));
    assert!(game.run_command(&format!("setblock {x} 200 {z} {block} strict")));
    assert!(game.run_command(&format!("execute if block {x} 199 {z} end_stone")));
}
fn launch(game: &mut Game<'_>, kind: &str, n: i32, x: i32, z: i32, owner: bool) -> u32 {
    let own = if owner { ",Owner:[I;116,0,0,99]" } else { "" };
    assert!(game.run_command(&format!("summon {kind} {x}.5 202.5 {z}.5 {{UUID:[I;116,0,0,{n}],NoGravity:1b,Motion:[0d,-2d,0d]{own}}}")));
    let p = game
        .creatures
        .projectiles
        .iter()
        .find(|p| game.persist.uuid_of(p.id) == Some([116, 0, 0, n]))
        .unwrap();
    assert_eq!(p.kind.id(), format!("minecraft:{kind}"));
    assert_eq!(p.position, Vec3::new(x as f64 + 0.5, 202.5, z as f64 + 0.5));
    assert_eq!(p.velocity, Vec3::new(0.0, -2.0, 0.0));
    assert!(p.no_gravity);
    assert_eq!(p.owner_uuid, owner.then_some([116, 0, 0, 99]));
    if owner {
        assert!(matches!(p.owner, Some(Who::Mob(_))));
    }
    p.id
}
fn dropped(game: &Game<'_>, item: &str) {
    assert_eq!(game.dropped.len(), 1, "actual unfiltered item collection");
    assert_eq!(&*game.dropped[0].stack.item, item);
    assert_eq!(game.dropped[0].stack.count, 1);
}
#[test]
#[ignore = "daily"]
fn a_registered_arrow_collision_keeps_the_actual_projectile_for_chorus_loot() {
    with_game(|game| {
        source(game, 4, 4, "chorus_flower");
        assert!(game.dropped.is_empty());
        let id = launch(game, "arrow", 1, 4, 4, false);
        game.tick_projectiles().unwrap();
        assert!(
            game.run_command("execute if block 4 200 4 air"),
            "actual collision broke the source"
        );
        assert!(
            game.creatures
                .projectiles
                .iter()
                .find(|p| p.id == id)
                .unwrap()
                .arrow
                .as_ref()
                .unwrap()
                .in_ground
        );
        dropped(game, "minecraft:chorus_flower");
    });
}
#[test]
#[ignore = "daily"]
fn a_registered_snowball_collision_keeps_the_actual_projectile_for_chorus_loot() {
    with_game(|game| {
        source(game, 4, 4, "chorus_flower");
        let id = launch(game, "snowball", 2, 4, 4, false);
        game.tick_projectiles().unwrap();
        assert!(game.run_command("execute if block 4 200 4 air"));
        assert!(!game.creatures.projectiles.iter().any(|p| p.id == id));
        dropped(game, "minecraft:chorus_flower");
    });
}

#[derive(Clone)]
struct GuardedHit(Arc<Mutex<Vec<(u32, String, [i32; 3])>>>);

#[mod_api::__subscriptions]
impl Hooks for GuardedHit {
    fn mob_block_change_pre(&self, _: &dyn Host, event: &mut MobBlockChangePreEvent<'_>) -> Flow {
        self.0
            .lock()
            .unwrap()
            .push((event.entity, event.kind.to_owned(), event.pos));
        if event.pos[0] == 4 {
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }
}

#[test]
#[ignore = "daily"]
fn a_guarded_projectile_keeps_the_flower_and_pot_while_other_impact_types_still_break() {
    with_game(|game| {
        let guarded = GuardedHit(Arc::default());
        let mods = vec![ModEntry::new("guarded-impact", Box::new(guarded.clone()))].into();
        with_mods(mods, || {
            source(game, 4, 4, "chorus_flower");
            let arrow = launch(game, "arrow", 81, 4, 4, false);
            game.tick_projectiles().unwrap();
            assert!(game.run_command("execute if block 4 200 4 chorus_flower"));
            assert!(game.dropped.is_empty());

            source(game, 4, 8, "decorated_pot");
            let blocked_egg = launch(game, "egg", 82, 4, 8, false);
            game.tick_projectiles().unwrap();
            assert!(game.run_command("execute if block 4 200 8 decorated_pot[cracked=false]"));
            assert!(game.dropped.is_empty());

            source(game, 8, 4, "chorus_flower");
            let egg = launch(game, "egg", 83, 8, 4, false);
            game.tick_projectiles().unwrap();
            assert!(game.run_command("execute if block 8 200 4 air"));
            dropped(game, "minecraft:chorus_flower");

            source(game, 12, 4, "chorus_flower");
            launch(game, "ender_pearl", 84, 12, 4, false);
            game.tick_projectiles().unwrap();
            assert!(game.run_command("execute if block 12 200 4 chorus_flower"));
            dropped(game, "minecraft:chorus_flower");

            game.dropped.clear();
            source(game, 8, 8, "chorus_flower");
            assert!(game.run_command("summon firework_rocket 8.5 202.5 8.5 {UUID:[I;116,0,0,85],ShotAtAngle:1b,LifeTime:100,Motion:[0d,-2d,0d]}"));
            let rocket = game.rockets.iter().next().unwrap().id;
            game.tick_rockets();
            assert!(game.run_command("execute if block 8 200 8 air"));
            dropped(game, "minecraft:chorus_flower");

            game.dropped.clear();
            source(game, 12, 8, "chorus_flower");
            assert!(game.run_command("summon trident 12.5 202.5 8.5 {UUID:[I;116,0,0,86],NoGravity:1b,Motion:[0d,-2d,0d]}"));
            let trident = game.tridents.iter().next().unwrap().id;
            game.tick_tridents();
            assert!(game.run_command("execute if block 12 200 8 air"));
            dropped(game, "minecraft:chorus_flower");

            // A protection veto stops the block change and its loot, not the collision.
            game.dropped.clear();
            source(game, 4, 6, "chorus_flower");
            assert!(game.run_command(
                "summon trident 4.5 202.5 6.5 {UUID:[I;116,0,0,87],NoGravity:1b,Motion:[0d,-2d,0d]}"
            ));
            let denied = game.tridents.iter().find(|t| t.id != trident).unwrap().id;
            game.tick_tridents();
            assert!(game.run_command("execute if block 4 200 6 chorus_flower"));
            assert!(game.dropped.is_empty());
            assert!(game.tridents.iter().any(|t| t.id == denied && t.in_ground));

            for (x, tilt) in [(4, "none"), (8, "full")] {
                assert!(game.run_command(&format!("setblock {x} 199 12 clay strict")));
                assert!(game.run_command(&format!("setblock {x} 200 12 big_dripleaf strict")));
                let mut snowball = Projectile::new(ProjectileKind::Snowball, Vec3::ZERO, None);
                snowball.id = 100 + x as u32;
                game.projectile_hit(
                    &snowball,
                    Hit::Block {
                        pos: [x, 200, 12],
                        at: Vec3::new(f64::from(x) + 0.5, 200.9, 12.5),
                        face: [0, 1, 0],
                    },
                )
                .unwrap();
                assert!(game.run_command(&format!(
                    "execute if block {x} 200 12 big_dripleaf[tilt={tilt}]"
                )));
            }

            assert_eq!(
                *guarded.0.lock().unwrap(),
                [
                    (arrow, "minecraft:arrow".into(), [4, 200, 4]),
                    (blocked_egg, "minecraft:egg".into(), [4, 200, 8]),
                    (egg, "minecraft:egg".into(), [8, 200, 4]),
                    (rocket, "minecraft:firework_rocket".into(), [8, 200, 8]),
                    (trident, "minecraft:trident".into(), [12, 200, 8]),
                    (denied, "minecraft:trident".into(), [4, 200, 6]),
                    (104, "minecraft:snowball".into(), [4, 200, 12]),
                    (108, "minecraft:snowball".into(), [8, 200, 12]),
                ]
            );
        });
    });
}
const SHOOTER: u128 = 177;
const SHOOTER_CONN: u32 = 12;
const SHOOTER_ENTITY: u32 = 101;

fn bind_guest_shooter(game: &mut Game<'_>) {
    use crate::game::native_entity_refs::tests::{bind_acting_guest, bind_local_player};

    game.lan_acting = Some(SHOOTER_CONN);
    game.lan_acting_entity = Some(SHOOTER_ENTITY);
    game.lan_acting_uuid = Some(SHOOTER);
    game.lan_acting_name = Some("Shooter".into());
    bind_acting_guest(game);
    game.lan
        .as_mut()
        .unwrap()
        .hub
        .update_guest(SHOOTER_CONN, |guest| guest.permission = 2)
        .unwrap();
    game.lan_acting = None;
    bind_local_player(game, 100, 188);
    game.lan_acting_name = Some("Host".into());
}

#[test]
#[ignore = "daily"]
fn a_flaming_arrow_checks_ignition_with_its_resolved_player_owner() {
    use mod_api::{BlockIgniteEvent, LevelHost, PlayerBlockIgnitePreEvent};

    #[derive(Clone, Default)]
    struct GuardIgnition {
        generic: Arc<Mutex<Vec<(i32, Option<u128>, String)>>>,
        player: Arc<Mutex<Vec<i32>>>,
    }

    #[mod_api::__subscriptions]
    impl Hooks for GuardIgnition {
        fn block_ignite(&self, _: &dyn LevelHost, event: &mut BlockIgniteEvent<'_>) -> Flow {
            let x = event.pos.x;
            self.generic
                .lock()
                .unwrap()
                .push((x, event.player, event.cause.to_owned()));
            if x == 4 && event.player.is_none() {
                Flow::Cancel
            } else {
                Flow::Continue
            }
        }

        fn player_block_ignite_pre(
            &self,
            _: &dyn LevelHost,
            event: &mut PlayerBlockIgnitePreEvent<'_>,
        ) -> Flow {
            assert_eq!(event.player, SHOOTER);
            assert_eq!(event.name, "Shooter");
            assert_eq!(event.permission_level, 2);
            self.player.lock().unwrap().push(event.pos.x);
            if event.pos.x == 8 {
                Flow::Cancel
            } else {
                Flow::Continue
            }
        }
    }

    with_game(|game| {
        bind_guest_shooter(game);
        assert!(game.run_command("gamerule mob_griefing false"));

        let guard = GuardIgnition::default();
        let mods = vec![ModEntry::new("guarded-ignition", Box::new(guard.clone()))].into();
        with_mods(mods, || {
            for (x, z, block, arrow, owner, lit) in [
                (4, 4, "candle", "arrow", "", false),
                (8, 4, "candle_cake", "arrow", ",Owner:[I;0,0,0,177]", false),
                (
                    12,
                    4,
                    "campfire",
                    "spectral_arrow",
                    ",Owner:[I;0,0,0,177]",
                    true,
                ),
                (12, 8, "candle", "arrow", ",Owner:[I;0,0,0,199]", true),
            ] {
                source(game, x, z, &format!("{block}[lit=false]"));
                assert!(game.run_command(&format!(
                    "summon minecraft:{arrow} {x}.5 202.5 {z}.5 {{NoGravity:1b,Motion:[0d,-3d,0d],Fire:80s{owner}}}"
                )));
                game.tick_projectiles().unwrap();
                assert!(
                    game.run_command(&format!("execute if block {x} 200 {z} {block}[lit={lit}]"))
                );
            }
            assert_eq!(*guard.player.lock().unwrap(), [8, 12]);
            assert_eq!(
                *guard.generic.lock().unwrap(),
                [
                    (4, None, "arrow".into()),
                    (8, Some(SHOOTER), "arrow".into()),
                    (12, Some(SHOOTER), "flint_and_steel".into()),
                    (12, None, "arrow".into()),
                ]
            );
        });
    });
}

#[test]
#[ignore = "daily"]
fn a_guests_flaming_arrow_preserves_the_tnt_blast_owner() {
    use horizon_core::nbt::Tag;

    with_game(|game| {
        bind_guest_shooter(game);
        assert!(
            game.ui
                .rules
                .bool_at(horizon_client::gamerules::vanilla::TNT_EXPLODES)
        );
        assert!(game.run_command("gamerule mob_griefing false"));
        source(game, 8, 4, "tnt");
        source(game, 12, 4, "tnt");
        // The empty fixture defaults to Peaceful, which rejects the skeleton control.
        game.ui.difficulty = 2;
        assert!(game.run_command(
            "summon minecraft:skeleton 12.5 205 8.5 {UUID:[I;0,0,0,178],NoAI:1b,NoGravity:1b}"
        ));
        let skeleton = game
            .mobs
            .iter()
            .find(|mob| game.persist.uuid_of(mob.id) == Some([0, 0, 0, 178]))
            .unwrap()
            .id;
        assert!(game.run_command(
            "summon minecraft:arrow 8.5 202.5 4.5 {NoGravity:1b,Motion:[0d,-2d,0d],Fire:80s,Owner:[I;0,0,0,177]}"
        ));
        assert!(game.run_command(
            "summon minecraft:arrow 12.5 202.5 4.5 {NoGravity:1b,Motion:[0d,-2d,0d],Fire:80s,Owner:[I;0,0,0,178]}"
        ));
        assert!(
            game.creatures
                .projectiles
                .iter()
                .any(|p| p.owner == Some(Who::Mob(skeleton)))
        );
        game.tick_projectiles().unwrap();

        assert!(game.run_command("execute if block 8 200 4 air"));
        assert!(game.run_command("execute if block 12 200 4 tnt"));
        assert_eq!(game.tnts.len(), 1);
        assert_eq!(
            game.tnt_nbt(0).get("owner").cloned(),
            Some(Tag::IntArray(
                horizon_client::lan::playerdata::uuid_ints(SHOOTER).to_vec()
            ))
        );
        game.set_tnt_blast_owner(game.tnts[0].id);
        assert!(game.combat.blast_owner_player);
        assert_eq!(game.combat.blast_guest, Some(SHOOTER_CONN));
        assert_eq!(
            game.combat.blast_owner.as_ref().map(|(id, _)| *id),
            Some(SHOOTER_ENTITY)
        );
    });
}

#[test]
#[ignore = "daily"]
fn a_guarded_flaming_arrow_hit_keeps_the_tnt_and_still_sticks() {
    with_game(|game| {
        let guard = GuardedHit(Arc::default());
        let mods = vec![ModEntry::new("guarded-impact", Box::new(guard.clone()))].into();
        with_mods(mods, || {
            assert!(
                game.ui
                    .rules
                    .bool_at(horizon_client::gamerules::vanilla::TNT_EXPLODES)
            );
            let mut hits = Vec::new();
            for (x, kind) in [(4, "arrow"), (8, "spectral_arrow")] {
                source(game, x, 4, "tnt");
                assert!(game.run_command(&format!(
                    "summon minecraft:{kind} {x}.5 202.5 4.5 {{UUID:[I;116,0,0,{x}],NoGravity:1b,Motion:[0d,-2d,0d],Fire:80s}}"
                )));
                let projectile = game
                    .creatures
                    .projectiles
                    .iter()
                    .find(|p| game.persist.uuid_of(p.id) == Some([116, 0, 0, x]))
                    .unwrap();
                assert_eq!(
                    projectile.position,
                    Vec3::new(f64::from(x) + 0.5, 202.5, 4.5)
                );
                assert_eq!(projectile.velocity, Vec3::new(0.0, -2.0, 0.0));
                assert!(projectile.no_gravity && projectile.arrow.as_ref().unwrap().on_fire());
                let id = projectile.id;
                game.tick_projectiles().unwrap();
                assert!(
                    game.creatures
                        .projectiles
                        .iter()
                        .find(|p| p.id == id)
                        .unwrap()
                        .arrow
                        .as_ref()
                        .unwrap()
                        .in_ground
                );
                hits.push((id, format!("minecraft:{kind}"), [x, 200, 4]));
                if x == 4 {
                    assert!(game.run_command("execute if block 4 200 4 tnt"));
                    assert!(game.tnts.is_empty());
                } else {
                    assert!(game.run_command("execute if block 8 200 4 air"));
                    assert_eq!(game.tnts.len(), 1);
                }
            }
            assert_eq!(*guard.0.lock().unwrap(), hits);
        });
    });
}

#[test]
#[ignore = "daily"]
fn denied_hits_other_blocks_and_direct_destroy_keep_their_drop_contracts() {
    with_game(|game| {
        source(game, 4, 4, "chorus_flower");
        assert!(game.run_command("gamerule projectiles_can_break_blocks false"));
        launch(game, "arrow", 3, 4, 4, false);
        game.tick_projectiles().unwrap();
        assert!(game.run_command("execute if block 4 200 4 chorus_flower"));
        assert!(game.dropped.is_empty());
        assert!(game.run_command("gamerule projectiles_can_break_blocks true"));
        assert!(
            game.ui
                .rules
                .bool_at(horizon_client::gamerules::vanilla::MOB_GRIEFING)
        );
        assert!(game.run_command("gamerule mob_griefing"));
        assert!(game.run_command(
            "summon pig 12.5 200 12.5 {UUID:[I;116,0,0,99],NoAI:1b,NoGravity:1b,Health:10f}"
        ));
        source(game, 8, 4, "chorus_flower");
        launch(game, "arrow", 4, 8, 4, true);
        game.tick_projectiles().unwrap();
        assert!(game.run_command("execute if block 8 200 4 chorus_flower"));
        assert!(game.dropped.is_empty());
        source(game, 12, 4, "chorus_flower");
        launch(game, "ender_pearl", 5, 12, 4, false);
        game.tick_projectiles().unwrap();
        assert!(game.run_command("execute if block 12 200 4 chorus_flower"));
        assert!(game.dropped.is_empty());
        source(game, 4, 8, "stone");
        launch(game, "arrow", 6, 4, 8, false);
        game.tick_projectiles().unwrap();
        assert!(game.run_command("execute if block 4 200 8 stone"));
        assert!(game.dropped.is_empty());
        assert!(game.run_command("gamerule block_drops false"));
        source(game, 8, 8, "chorus_flower");
        launch(game, "snowball", 7, 8, 8, false);
        game.tick_projectiles().unwrap();
        assert!(game.run_command("execute if block 8 200 8 air"));
        assert!(game.dropped.is_empty());
        assert!(game.run_command("gamerule block_drops true"));
        source(game, 4, 12, "chorus_flower");
        assert!(game.run_command("setblock 4 200 12 air destroy"));
        assert!(game.dropped.is_empty());
        source(game, 8, 12, "dirt");
        assert!(game.run_command("setblock 8 200 12 air destroy"));
        dropped(game, "minecraft:dirt");
    });
}
#[test]
#[ignore = "daily"]
fn default_drop_rng_continues_identically_with_table_sequence_or_level_fallback() {
    for named in [false, true] {
        with_game(|game| {
            let root =
                std::path::PathBuf::from(std::env::var_os("HORIZON_TEST_RESOURCES").unwrap());
            let mut table: serde_json::Value = serde_json::from_slice(
                &std::fs::read(root.join("data/minecraft/loot_table/blocks/gravel.json")).unwrap(),
            )
            .unwrap();
            if !named {
                table.as_object_mut().unwrap().remove("random_sequence");
            }
            let files = vec![(
                "loot_table/minecraft:blocks/gravel".to_owned(),
                vec![serde_json::to_vec(&table).unwrap()],
            )];
            let registry = game.pack.assets.registry;
            // The level callback requires its catalog for the world lifetime.
            // These two fixture catalogs live only for this test process.
            let items: &'static horizon_client::items::Items = Box::leak(Box::new(
                horizon_client::items::Items::load(
                    &root,
                    registry,
                    game.res.facts(),
                    &horizon_world::loot::PackOverlay {
                        files: &files,
                        conditions: &horizon_world::conditions::LoadConditions::default(),
                        hidden: &[],
                    },
                    game.res.item_defaults(),
                )
                .unwrap(),
            ));
            let state = registry.default_state("minecraft:gravel").unwrap();
            assert_eq!(
                items
                    .block_loot_table(registry, state)
                    .and_then(|id| items.loot_sequence(&id))
                    .is_some(),
                named
            );
            source(game, 4, 4, "gravel");
            game.level.seed = 116;
            game.world.random.set_seed(116);
            game.rand_sequences = Default::default();
            game.with_level(|b, level, ticks| {
                level.items = items;
                assert!(b.destroy_block(level, ticks, BlockPos::new(4, 200, 4), true));
            });
            game.process_level_events().unwrap();
            assert_eq!(game.dropped.len(), 1);
            let pool = game.rand_sequences.to_nbt();
            let sequence_words = match pool
                .get("sequences")
                .and_then(|v| v.get("minecraft:blocks/gravel"))
                .and_then(|v| v.get("source"))
            {
                Some(horizon_core::nbt::Tag::LongArray(v)) => v.clone(),
                _ => vec![],
            };
            assert_eq!(
                !sequence_words.is_empty(),
                named,
                "actual selected random source"
            );
            let mut random = game.world.random.clone();
            let continuation: Vec<i64> = (0..4).map(|_| random.next_long()).collect();
            let drops: Vec<_> = game
                .dropped
                .iter()
                .map(|d| (d.stack.item.to_string(), d.stack.count))
                .collect();
            println!(
                "h116-continuation {}",
                serde_json::json!({"named":named,"level_continuation":continuation,"sequence_words":sequence_words,"drops":drops})
            );
        });
    }
}

#[test]
#[ignore = "daily"]
fn breaker_context_is_target_only_and_does_not_escape_its_level_call() {
    with_game(|game| {
        source(game, 4, 4, "chorus_flower");
        source(game, 8, 4, "chorus_flower");
        source(game, 12, 4, "chorus_flower");
        let target = BlockPos::new(4, 200, 4);
        let neighbor = BlockPos::new(8, 200, 4);
        let state = game.world.block(4, 200, 4);
        // Actual loaded states and callback/evaluator; this is an isolation
        // unit, beside the registered projectile collision regressions.
        game.with_level(|_, level, _| {
            assert!(level.drop_breaker_at.is_none());
            level.drop_breaker_at = Some(target);
            level.drop_resources_now(neighbor, state);
            level.drop_resources_now(target, state);
        });
        dropped(game, "minecraft:chorus_flower");
        game.with_level(|_, level, _| assert!(level.drop_breaker_at.is_none()));
        for fail in [false, true] {
            let outcome: std::result::Result<(), ()> = game.with_level(|_, level, _| {
                level.drop_breaker_at = Some(target);
                if fail {
                    return Err(());
                }
                Ok(())
            });
            assert_eq!(outcome.is_err(), fail);
            game.with_level(|_, level, _| assert!(level.drop_breaker_at.is_none()));
        }
        // The same position on a later no-entity destruction cannot reuse
        // the former callback's presence. Nor can its neighbor.
        game.destroy_block_dropping([4, 200, 4]).unwrap();
        game.destroy_block_dropping([8, 200, 4]).unwrap();
        dropped(game, "minecraft:chorus_flower");
        let kept = game.with_level(|b, level, ticks| {
            assert!(level.drop_breaker_at.is_none());
            level.drop_tool = Some(((12, 200, 4), None));
            level.drop_into = Some(Vec::new());
            assert!(b.destroy_block(level, ticks, BlockPos::new(12, 200, 4), true));
            level.drop_into.take().unwrap()
        });
        assert!(kept.is_empty(), "machine's no-entity loot stays empty");
        dropped(game, "minecraft:chorus_flower");
    });
}
