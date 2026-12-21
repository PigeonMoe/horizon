use super::*;
use std::cell::{Cell, RefCell};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

thread_local! {
    static CAPTURE: Cell<bool> = const { Cell::new(false) };
    static SEEN: RefCell<Vec<(String, Option<ItemStack>)>> = const { RefCell::new(Vec::new()) };
}
pub(super) fn record(name: &str, stack: Option<&ItemStack>) {
    if CAPTURE.get() {
        SEEN.with_borrow_mut(|seen| seen.push((name.to_owned(), stack.cloned())));
    }
}
fn counts() -> [usize; 3] {
    SEEN.with_borrow(|seen| {
        [
            "minecraft:default_block_use",
            "minecraft:item_used_on_block",
            "minecraft:any_block_use",
        ]
        .map(|name| seen.iter().filter(|(n, _)| n == name).count())
    })
}

struct Recording;

impl Recording {
    fn start() -> Self {
        SEEN.with_borrow_mut(Vec::clear);
        CAPTURE.set(true);
        Self
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        CAPTURE.set(false);
        SEEN.with_borrow_mut(Vec::clear);
    }
}

#[test]
#[ignore = "daily"]
fn dragon_egg_clicks_stop_on_the_first_refused_destination() {
    use horizon_client::chunk::Chunk;
    use horizon_core::random::LegacyRandom;
    use horizon_protocol::packets::play::{PlayerAction, Serverbound, UseItemOn};

    const SOURCE: [i32; 3] = [3, 65, 4];

    #[derive(Default)]
    struct Probe {
        denied: AtomicBool,
        destinations: Mutex<Vec<[i32; 3]>>,
    }

    struct Listener(Arc<Probe>);
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for Listener {
        fn block_spread(
            &self,
            _: &dyn mod_api::LevelHost,
            event: &mut mod_api::BlockSpreadEvent<'_>,
        ) -> mod_api::Flow {
            if event.kind != "dragon_egg" {
                return mod_api::Flow::Continue;
            }
            assert!(matches!(
                event.dimension,
                mod_api::LevelDimension::Overworld
            ));
            assert_eq!([event.from.x, event.from.y, event.from.z], SOURCE);
            self.0
                .destinations
                .lock()
                .unwrap()
                .push([event.to.x, event.to.y, event.to.z]);
            if self.0.denied.load(Ordering::Relaxed) {
                mod_api::Flow::Cancel
            } else {
                mod_api::Flow::Continue
            }
        }
    }

    let probe = Arc::new(Probe::default());
    let mods = Arc::from([mod_api::ModEntry::new(
        "dragon-egg-spread-test",
        Box::new(Listener(probe.clone())),
    )]);
    let check = |game: &mut Game<'_>| {
        game.build_registries();
        for z in [0, 1] {
            game.world
                .chunks
                .insert((0, z), Arc::new(Chunk::empty(0, z)));
        }
        let registry = &game.pack.assets.registry;
        let egg = registry.default_state("minecraft:dragon_egg").unwrap();
        let stone = registry.default_state("minecraft:stone").unwrap();
        let air = registry.default_state("minecraft:air").unwrap();
        for x in 0..16 {
            for z in 0..32 {
                game.world.set(x, 64, z, stone).unwrap();
            }
        }
        let click = |game: &mut Game<'_>, right, sequence| {
            let packet = if right {
                Serverbound::UseItemOn(UseItemOn {
                    hand: 0,
                    pos: SOURCE,
                    face: 1,
                    cursor: [0.5, 1.0, 0.5],
                    inside: false,
                    world_border: false,
                    sequence,
                })
            } else {
                Serverbound::PlayerAction(PlayerAction {
                    action: 0,
                    pos: SOURCE,
                    direction: 1,
                    sequence,
                })
            };
            *game.world.random = LegacyRandom::new(12345);
            game.lan_guest_packet(12, packet);
        };

        // The first pick lands in the adjacent chunk when it is loaded.
        let first = [0, 65, 17];
        game.world
            .set(SOURCE[0], SOURCE[1], SOURCE[2], egg)
            .unwrap();
        click(game, true, 1);
        assert_eq!(
            std::mem::take(&mut *probe.destinations.lock().unwrap()),
            [first]
        );
        assert_eq!(game.world.block(first[0], first[1], first[2]), egg);
        assert_eq!(game.world.block(SOURCE[0], SOURCE[1], SOURCE[2]), air);
        assert!(game.world.chunks.remove(&(0, 1)).is_some());

        // With that chunk gone, both real click packets select the next valid site.
        // Denial ends the attempt, although the same seed has further valid sites.
        let target = [5, 65, 0];
        for (sequence, right, denied) in [
            (2, false, true),
            (3, true, true),
            (4, false, false),
            (5, true, false),
        ] {
            probe.denied.store(denied, Ordering::Relaxed);
            game.world
                .set(SOURCE[0], SOURCE[1], SOURCE[2], egg)
                .unwrap();
            game.world
                .set(target[0], target[1], target[2], air)
                .unwrap();
            click(game, right, sequence);
            assert_eq!(
                std::mem::take(&mut *probe.destinations.lock().unwrap()),
                [target],
                "right={right}, denied={denied}",
            );
            assert_eq!(
                game.world.block(SOURCE[0], SOURCE[1], SOURCE[2]),
                if denied { egg } else { air },
            );
            assert_eq!(
                game.world.block(target[0], target[1], target[2]),
                if denied { air } else { egg },
            );
        }
    };
    mod_platform::testing::with_mods(mods, || {
        crate::game::native_guest_turn_tests::with_guests(check);
    });
}

#[test]
#[ignore = "daily"]
fn boat_item_protects_its_fluid_hit_without_repeating_the_block_phase() {
    use horizon_client::chunk::Chunk;
    use horizon_protocol::packets::play::{Serverbound, UseItem, UseItemOn};
    use mod_api::{Flow, HostSide, InteractionResult, RightClickBlockEvent};

    const WATER: [i32; 3] = [3, 65, 4];
    const SHORE: [i32; 3] = [3, 65, 2];
    const SOLID: [i32; 3] = [7, 65, 4];
    const UP: [i32; 3] = [0, 1, 0];

    #[derive(Default)]
    struct Probe {
        cancellation: Option<InteractionResult>,
        clicks: Vec<([i32; 3], [i32; 3])>,
    }

    struct Listener(Arc<Mutex<Probe>>);
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for Listener {
        fn right_click_block(&self, host: HostSide, event: &mut RightClickBlockEvent<'_>) -> Flow {
            let HostSide::Server(host) = host else {
                return Flow::Continue;
            };
            let click = &event.click;
            assert_eq!(click.player, 12);
            assert!(
                click
                    .stack
                    .is_some_and(|stack| stack.item().id(host) == "minecraft:oak_boat")
            );
            let mut probe = self.0.lock().unwrap();
            probe.clicks.push((click.pos, click.hit.face));
            if let Some(answer) = probe.cancellation {
                *event.cancellation_result = answer;
                Flow::Cancel
            } else {
                Flow::Continue
            }
        }
    }

    let probe = Arc::new(Mutex::new(Probe::default()));
    let mods = Arc::from([mod_api::ModEntry::new(
        "boat-fluid-click-test",
        Box::new(Listener(probe.clone())),
    )]);
    mod_platform::testing::with_mods(mods, || {
        crate::game::native_guest_turn_tests::with_guests(|game| {
            game.build_registries();
            game.world
                .chunks
                .insert((0, 0), Arc::new(Chunk::empty(0, 0)));
            let registry = &game.pack.assets.registry;
            let water = registry.default_state("minecraft:water").unwrap();
            let stone = registry.default_state("minecraft:stone").unwrap();
            for x in 2..=5 {
                for z in 3..=6 {
                    game.world.set(x, 60, z, stone).unwrap();
                    game.world.set(x, 65, z, water).unwrap();
                }
            }
            for [x, y, z] in [SHORE, SOLID, [7, 65, 2]] {
                game.world.set(x, y, z, stone).unwrap();
            }
            let guests = &mut game.lan.as_mut().unwrap().hub.guests;
            guests
                .update_connection(13, |guest| {
                    guest.position = [13.5, 66.0, 13.5];
                    guest.previous_position = guest.position;
                })
                .unwrap();
            let set_guest = |game: &mut Game<'_>, x| {
                game.lan
                    .as_mut()
                    .unwrap()
                    .hub
                    .guests
                    .update_connection(12, |guest| {
                        guest.position = [x, 66.0, 2.5];
                        guest.previous_position = guest.position;
                        guest.yaw = 0.0;
                        guest.pitch = 45.0;
                        guest.inventory[0] = Some(ItemStack::new("minecraft:oak_boat", 1));
                    })
                    .unwrap();
            };
            let held = |game: &Game<'_>| {
                game.lan.as_ref().unwrap().hub.guests[0].inventory[0]
                    .as_ref()
                    .map_or(0, |stack| stack.count)
            };
            let clicks = || std::mem::take(&mut probe.lock().unwrap().clicks);
            let air_use = |game: &mut Game<'_>, sequence| {
                game.lan_guest_packet(
                    12,
                    Serverbound::UseItem(UseItem {
                        hand: 0,
                        yaw: 0.0,
                        pitch: 45.0,
                        sequence,
                    }),
                );
            };

            set_guest(game, 3.5);
            game.as_guest(12, |game| {
                assert!(
                    game.pick().is_none(),
                    "the basic ray must miss the deep pond"
                )
            })
            .unwrap();
            let next_id = game.next_entity;
            probe.lock().unwrap().cancellation = Some(InteractionResult::Fail);
            air_use(game, 1);
            assert_eq!(clicks(), [(WATER, UP)]);
            assert!(game.boats.is_empty());
            assert_eq!(game.next_entity, next_id);
            assert_eq!(held(game), 1);

            // A normal UseItemOn is already a block click. It never invokes
            // BoatItem.use or asks again at the player's fluid-ray hit.
            probe.lock().unwrap().cancellation = None;
            game.lan_guest_packet(
                12,
                Serverbound::UseItemOn(UseItemOn {
                    hand: 0,
                    pos: SHORE,
                    face: 1,
                    cursor: [0.5, 1.0, 0.5],
                    inside: false,
                    world_border: false,
                    sequence: 2,
                }),
            );
            assert_eq!(clicks(), [(SHORE, UP)]);
            assert!(game.boats.is_empty());
            assert_eq!(held(game), 1);

            air_use(game, 3);
            assert_eq!(clicks(), [(WATER, UP)]);
            assert_eq!(game.boats.len(), 1);
            let at = game.boats[0].position;
            assert_eq!(
                [
                    at.x.floor() as i32,
                    at.y.floor() as i32,
                    at.z.floor() as i32
                ],
                WATER
            );
            assert_eq!(held(game), 0);

            // The integrated click performs useOn and Item.use in one call.
            // Matching its real block and face reuses the first answer.
            let local_click = |game: &mut Game<'_>| {
                game.as_guest(12, |game| {
                    let hit = game.pick().unwrap();
                    assert_eq!((hit.pos, hit.face), (SOLID, UP));
                    game.use_hand(Some(&hit)).unwrap()
                })
                .unwrap()
            };
            set_guest(game, 7.5);
            probe.lock().unwrap().cancellation = Some(InteractionResult::Pass);
            assert!(!local_click(game));
            assert_eq!(clicks(), [(SOLID, UP)]);
            assert_eq!(game.boats.len(), 1);
            assert_eq!(held(game), 1);

            probe.lock().unwrap().cancellation = None;
            assert!(local_click(game));
            assert_eq!(clicks(), [(SOLID, UP)]);
            assert_eq!(game.boats.len(), 2);
            assert_eq!(held(game), 0);
        });
    });
}

#[test]
#[ignore = "daily"]
fn consuming_cancellation_has_one_outer_on_local_and_packet_routes() {
    let _recording = Recording::start();
    struct Listener(Arc<AtomicUsize>);
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for Listener {
        fn right_click_block(
            &self,
            host: mod_api::HostSide,
            event: &mut mod_api::RightClickBlockEvent<'_>,
        ) -> mod_api::Flow {
            let mode = self.0.load(Ordering::SeqCst);
            if mode == 0 {
                return mod_api::Flow::Continue;
            }
            if let mod_api::HostSide::Server(host) = host {
                if mode == 1 {
                    let player = host.player(event.click.player).unwrap();
                    player.trigger_block_use(host, event.click.pos).unwrap();
                } else if mode == 4 {
                    let player = host.player(event.click.player).unwrap();
                    player
                        .trigger_item_used_on_block(
                            host,
                            event.click.pos,
                            event.click.stack.unwrap(),
                        )
                        .unwrap();
                }
            }
            *event.cancellation_result = match mode {
                2 => mod_api::InteractionResult::Fail,
                5 => mod_api::InteractionResult::Pass,
                6 => mod_api::InteractionResult::Success,
                7 => mod_api::InteractionResult::SuccessServer,
                _ => mod_api::InteractionResult::Consume,
            };
            mod_api::Flow::Cancel
        }
    }
    let mode = Arc::new(AtomicUsize::new(0));
    mod_platform::__private::install(Arc::from([mod_api::ModEntry::new(
        "count-block-use",
        Box::new(Listener(mode.clone())),
    )]));
    crate::game::native_guest_turn_tests::with_guests(|g| {
        g.build_registries();
        g.world
            .chunks
            .insert((0, 0), Arc::new(horizon_client::chunk::Chunk::empty(0, 0)));
        let state = g
            .pack
            .assets
            .registry
            .default_state("minecraft:oak_trapdoor")
            .unwrap();
        let hit = Hit {
            pos: [3, 64, 4],
            face: [0, 1, 0],
            point: [3.5, 65.0, 4.5],
            inside: false,
        };
        for packet in [false, true] {
            for (answer, expected) in [
                (0, [1, 0, 1]),
                (1, [1, 0, 1]),
                (2, [0, 0, 0]),
                (3, [0, 0, 1]),
                (4, [0, 1, 1]),
                (5, [0, 0, 0]),
                (6, [0, 0, 1]),
                (7, [0, 0, 1]),
            ] {
                mode.store(answer, Ordering::SeqCst);
                g.world.set(3, 64, 4, state).unwrap();
                g.lan
                    .as_mut()
                    .unwrap()
                    .hub
                    .update_guest(12, |guest| {
                        guest.inventory[0] =
                            (answer == 4).then(|| ItemStack::new("minecraft:stone", 2));
                        guest.offhand = None;
                    })
                    .unwrap();
                SEEN.with_borrow_mut(Vec::clear);
                if packet {
                    let gi = g
                        .lan
                        .as_ref()
                        .unwrap()
                        .hub
                        .guests
                        .iter()
                        .position(|guest| guest.conn == 12)
                        .unwrap();
                    assert!(g.guest_use_item_on(12, gi, hit, Hand::Main).is_ok());
                } else {
                    g.as_guest(12, |g| {
                        g.forced_hit = Some(hit);
                        g.use_hand(Some(&hit)).unwrap();
                        g.forced_hit = None;
                    })
                    .unwrap();
                }
                assert_eq!(counts(), expected, "packet={packet}, mode={answer}");
            }
        }
        // Item-internal triggers and the game-mode item trigger both run.
        mode.store(0, Ordering::SeqCst);
        for (block, item) in [
            ("minecraft:copper_block", "minecraft:honeycomb"),
            ("minecraft:cave_vines", "minecraft:shears"),
        ] {
            let initial = g.pack.assets.registry.default_state(block).unwrap();
            for packet in [false, true] {
                g.world.set(3, 64, 4, initial).unwrap();
                g.lan
                    .as_mut()
                    .unwrap()
                    .hub
                    .update_guest(12, |guest| {
                        guest.inventory[0] = Some(ItemStack::new(item, 1));
                    })
                    .unwrap();
                SEEN.with_borrow_mut(Vec::clear);
                if packet {
                    let gi = g
                        .lan
                        .as_ref()
                        .unwrap()
                        .hub
                        .guests
                        .iter()
                        .position(|guest| guest.conn == 12)
                        .unwrap();
                    assert!(g.guest_use_item_on(12, gi, hit, Hand::Main).is_ok());
                } else {
                    g.as_guest(12, |g| {
                        g.forced_hit = Some(hit);
                        g.use_hand(Some(&hit)).unwrap();
                        g.forced_hit = None;
                    })
                    .unwrap();
                }
                assert_ne!(
                    g.world.block(3, 64, 4),
                    initial,
                    "packet={packet}, item={item}"
                );
                assert_eq!(counts(), [0, 2, 1], "packet={packet}, item={item}");
            }
        }
        // Filling a cauldron replaces the hand but preserves the original water bucket.
        mode.store(0, Ordering::SeqCst);
        let cauldron = g
            .pack
            .assets
            .registry
            .default_state("minecraft:cauldron")
            .unwrap();
        for packet in [false, true] {
            for original_item in ["minecraft:water_bucket", "minecraft:bucket"] {
                if original_item == "minecraft:water_bucket" {
                    g.world.set(3, 64, 4, cauldron).unwrap();
                }
                g.lan
                    .as_mut()
                    .unwrap()
                    .hub
                    .update_guest(12, |guest| {
                        guest.inventory[0] = Some(ItemStack::new(original_item, 1));
                    })
                    .unwrap();
                SEEN.with_borrow_mut(Vec::clear);
                if packet {
                    let gi = g
                        .lan
                        .as_ref()
                        .unwrap()
                        .hub
                        .guests
                        .iter()
                        .position(|guest| guest.conn == 12)
                        .unwrap();
                    assert!(g.guest_use_item_on(12, gi, hit, Hand::Main).is_ok());
                } else {
                    g.as_guest(12, |g| {
                        g.forced_hit = Some(hit);
                        g.use_hand(Some(&hit)).unwrap();
                        g.forced_hit = None;
                    })
                    .unwrap();
                }
                g.as_guest(12, |g| {
                    let final_item = if original_item == "minecraft:bucket" {
                        "minecraft:water_bucket"
                    } else {
                        "minecraft:bucket"
                    };
                    assert_eq!(g.held(), Some(&ItemStack::new(final_item, 1)));
                })
                .unwrap();
                assert_eq!(counts()[2], 1);
                SEEN.with_borrow(|seen| {
                    let stack = &seen
                        .iter()
                        .find(|(name, _)| name == "minecraft:any_block_use")
                        .unwrap()
                        .1;
                    assert_eq!(stack.as_ref(), Some(&ItemStack::new(original_item, 1)));
                });
            }
        }
    });
}

/// ServerPlayerGameMode.useItemOn copies the hand before RespawnAnchorBlock
/// consumes fuel; handleUseItemOn fires ANY_BLOCK_USE only after that result.
#[test]
#[ignore = "daily"]
fn resource_gated_block_use_order_and_stacks_on_server_and_guest() {
    let _recording = Recording::start();
    crate::game::native_guest_turn_tests::with_guests(|g| {
        crate::game::native_guest_turn_tests::place_host(g);
        g.world
            .chunks
            .insert((0, 0), Arc::new(horizon_client::chunk::Chunk::empty(0, 0)));
        let anchor = g
            .pack
            .assets
            .registry
            .default_state("minecraft:respawn_anchor")
            .unwrap();
        let hit = Hit {
            pos: [3, 64, 4],
            face: [0, 1, 0],
            point: [3.5, 65.0, 4.5],
            inside: false,
        };
        for packet in [false, true] {
            g.world.set(3, 64, 4, anchor).unwrap();
            let before = ItemStack::new("minecraft:glowstone", 5);
            let after = ItemStack::new("minecraft:glowstone", 4);
            SEEN.with_borrow_mut(Vec::clear);
            if packet {
                g.lan
                    .as_mut()
                    .unwrap()
                    .hub
                    .update_guest(12, |guest| {
                        guest.inventory[guest.selected] = Some(before.clone());
                        guest.offhand = None;
                    })
                    .unwrap();
                let gi = g
                    .lan
                    .as_ref()
                    .unwrap()
                    .hub
                    .guests
                    .iter()
                    .position(|guest| guest.conn == 12)
                    .unwrap();
                assert!(matches!(
                    g.guest_use_item_on(12, gi, hit, Hand::Main),
                    Ok(true)
                ));
                g.as_guest(12, |g| assert_eq!(g.held(), Some(&after)))
                    .unwrap();
            } else {
                // Exercise the local server's outer use_target_then_item route,
                // not another call through guest_use_item_on.
                g.set_mode_id(0);
                g.inventory[g.selected] = Some(before.clone());
                g.offhand = None;
                g.forced_hit = Some(hit);
                assert_eq!(g.use_item_as_player().unwrap(), Some(Hand::Main));
                g.forced_hit = None;
                assert_eq!(g.held(), Some(&after));
            }
            SEEN.with_borrow(|seen| {
                assert_eq!(
                    seen,
                    &[
                        ("minecraft:item_used_on_block".to_owned(), Some(before)),
                        ("minecraft:any_block_use".to_owned(), Some(after)),
                    ],
                    "packet={packet}"
                );
            });
            let state = g.world.block(3, 64, 4);
            assert_eq!(
                g.pack.assets.registry.state(state).unwrap().properties["charges"],
                "1",
                "packet={packet}"
            );
        }
    });
}

/// MapItem.useOn toggles the marker once; the shared pre-block snapshot must
/// not cause a second ITEM_USED_ON_BLOCK emission in the enclosing use path.
#[test]
#[ignore = "daily"]
fn resource_gated_map_on_banner_fires_once_and_toggles_the_real_marker() {
    let _recording = Recording::start();
    crate::game::native_guest_turn_tests::with_guests(|g| {
        g.world
            .chunks
            .insert((0, 0), Arc::new(horizon_client::chunk::Chunk::empty(0, 0)));
        let banner = g
            .pack
            .assets
            .registry
            .default_state("minecraft:red_banner")
            .unwrap();
        g.world.set(3, 64, 4, banner).unwrap();
        g.world.block_entities.insert(
            (3, 64, 4),
            horizon_client::containers::BlockEntity::Banner(horizon_client::containers::Banner {
                layers: Vec::new(),
                name: None,
                components: Default::default(),
            }),
        );
        g.maps.data.insert(
            42,
            super::maps::MapData::fresh(0.0, 0.0, 0, "minecraft:overworld"),
        );
        let mut stack = ItemStack::new("minecraft:filled_map", 1);
        stack.data_mut().map_id = Some(42);
        g.lan
            .as_mut()
            .unwrap()
            .hub
            .update_guest(12, |guest| {
                guest.inventory[guest.selected] = Some(stack.clone());
                guest.offhand = None;
            })
            .unwrap();
        let hit = Hit {
            pos: [3, 64, 4],
            face: [0, 1, 0],
            point: [3.5, 65.0, 4.5],
            inside: false,
        };
        for marked in [true, false] {
            SEEN.with_borrow_mut(Vec::clear);
            let gi = g
                .lan
                .as_ref()
                .unwrap()
                .hub
                .guests
                .iter()
                .position(|guest| guest.conn == 12)
                .unwrap();
            assert!(matches!(
                g.guest_use_item_on(12, gi, hit, Hand::Main),
                Ok(true)
            ));
            SEEN.with_borrow(|seen| {
                assert_eq!(
                    seen,
                    &[
                        (
                            "minecraft:item_used_on_block".to_owned(),
                            Some(stack.clone())
                        ),
                        ("minecraft:any_block_use".to_owned(), Some(stack.clone())),
                    ]
                );
            });
            let map = g.maps.data.get(42).unwrap();
            if marked {
                assert_eq!(map.banners.len(), 1);
                assert_eq!(map.banners[0].pos, hit.pos);
                assert_eq!(map.banners[0].color, "red");
            } else {
                assert!(map.banners.is_empty());
            }
            drop(map);
            g.as_guest(12, |g| assert_eq!(g.held(), Some(&stack)))
                .unwrap();
        }
    });
}

fn any_block_use_stacks() -> Vec<ItemStack> {
    SEEN.with_borrow(|seen| {
        seen.iter()
            .filter(|(name, _)| name == "minecraft:any_block_use")
            .map(|(_, stack)| stack.clone().unwrap())
            .collect()
    })
}

#[test]
#[ignore = "daily"]
fn block_use_original_shrink_and_damage_values() {
    let _recording = Recording::start();
    crate::game::native_guest_turn_tests::with_guests(|g| {
        g.set_mode_id(0);
        g.inventory[g.selected] = Some(ItemStack::new("minecraft:glowstone", 5));
        g.with_block_use_original(Hand::Main, |g| {
            g.consume_held();
            g.finish_block_use([3, 64, 4], Hand::Main);
        });
        assert_eq!(
            any_block_use_stacks(),
            [ItemStack::new("minecraft:glowstone", 4)]
        );
        SEEN.with_borrow_mut(Vec::clear);
        g.inventory[g.selected] = Some(ItemStack::new("minecraft:iron_shovel", 1));
        g.with_block_use_original(Hand::Main, |g| {
            g.damage_held(1);
            g.finish_block_use([3, 64, 4], Hand::Main);
        });
        let mut expected = ItemStack::new("minecraft:iron_shovel", 1);
        expected.damage = 1;
        assert_eq!(any_block_use_stacks(), [expected]);
    });
}

#[test]
#[ignore = "daily"]
fn block_use_listener_replacements_keep_original_on_both_routes() {
    // Instantiate and invoke the real wasm guest on the production-sized stack.
    crate::game::native_entity_refs::tests::run_on_guest_stack(|| {
        struct Replace(Arc<AtomicUsize>);
        #[mod_api::__subscriptions]
        impl mod_api::Hooks for Replace {
            fn right_click_block(
                &self,
                host: mod_api::HostSide,
                event: &mut mod_api::RightClickBlockEvent<'_>,
            ) -> mod_api::Flow {
                let mode = self.0.load(Ordering::SeqCst);
                if matches!(mode, 2 | 3 | 5) {
                    return block_use_wasm_replace(
                        host,
                        event,
                        if mode == 5 { 1 } else { mode % 2 },
                        mode == 5,
                    );
                }
                if let mod_api::HostSide::Server(host) = host {
                    let item = if self.0.load(Ordering::SeqCst) == 0 {
                        "minecraft:diamond"
                    } else {
                        "minecraft:glowstone"
                    };
                    let player = host.player(event.click.player).unwrap();
                    let living = host.living(player.entity()).unwrap();
                    living
                        .set_hand_item(
                            host,
                            Hand::Main,
                            Some(ItemStack::new(item, 19).try_into_api().unwrap()),
                        )
                        .unwrap();
                }
                if mode == 4 {
                    return mod_api::Flow::Continue;
                }
                *event.cancellation_result = mod_api::InteractionResult::Consume;
                mod_api::Flow::Cancel
            }
        }
        let mode = Arc::new(AtomicUsize::new(0));
        mod_platform::__private::install(Arc::from([mod_api::ModEntry::new(
            "replace-original",
            Box::new(Replace(mode.clone())),
        )]));
        let _recording = Recording::start();
        crate::game::native_guest_turn_tests::with_guests(|g| {
            g.build_registries();
            g.world
                .chunks
                .insert((0, 0), Arc::new(horizon_client::chunk::Chunk::empty(0, 0)));
            let hit = Hit {
                pos: [3, 64, 4],
                face: [0, 1, 0],
                point: [3.5, 65.0, 4.5],
                inside: false,
            };
            for replacement in [0, 1, 2, 3, 4, 5] {
                mode.store(replacement, Ordering::SeqCst);
                for packet in [false, true] {
                    let anchor = g
                        .pack
                        .assets
                        .registry
                        .default_state("minecraft:respawn_anchor")
                        .unwrap();
                    g.world.set(3, 64, 4, anchor).unwrap();
                    g.lan
                        .as_mut()
                        .unwrap()
                        .hub
                        .update_guest(12, |guest| {
                            guest.inventory[guest.selected] =
                                Some(ItemStack::new("minecraft:glowstone", 5));
                            guest.offhand = None;
                        })
                        .unwrap();
                    SEEN.with_borrow_mut(Vec::clear);
                    if packet {
                        let gi = g
                            .lan
                            .as_ref()
                            .unwrap()
                            .hub
                            .guests
                            .iter()
                            .position(|guest| guest.conn == 12)
                            .unwrap();
                        assert!(g.guest_use_item_on(12, gi, hit, Hand::Main).is_ok());
                    } else {
                        g.as_guest(12, |g| {
                            g.forced_hit = Some(hit);
                            g.use_hand(Some(&hit)).unwrap();
                            g.forced_hit = None;
                        })
                        .unwrap();
                    }
                    g.as_guest(12, |g| {
                        let expected_item = if replacement < 4 && replacement % 2 == 0 {
                            "minecraft:diamond"
                        } else {
                            "minecraft:glowstone"
                        };
                        assert_eq!(
                            g.held(),
                            Some(&ItemStack::new(
                                expected_item,
                                if replacement >= 4 { 18 } else { 19 }
                            ))
                        );
                    })
                    .unwrap();
                    assert_eq!(
                        counts(),
                        if replacement >= 4 {
                            [0, 1, 1]
                        } else {
                            [0, 0, 1]
                        }
                    );
                    assert_eq!(
                        any_block_use_stacks(),
                        [ItemStack::new(
                            "minecraft:glowstone",
                            if replacement >= 4 { 4 } else { 5 }
                        )],
                        "replacement={replacement}, packet={packet}"
                    );
                }
            }
        });
    });
}

#[test]
#[ignore = "daily"]
fn block_use_nested_originals_and_replacements_are_isolated() {
    let _recording = Recording::start();
    crate::game::native_guest_turn_tests::with_guests(|g| {
        g.set_mode_id(0);
        g.inventory[g.selected] = Some(ItemStack::new("minecraft:glowstone", 5));
        g.with_block_use_original(Hand::Main, |g| {
            g.consume_held();
            *g.held_mut() = Some(ItemStack::new("minecraft:bucket", 1));
            g.with_block_use_original(Hand::Main, |g| {
                *g.held_mut() = Some(ItemStack::new("minecraft:water_bucket", 1));
                g.finish_block_use([3, 64, 4], Hand::Main);
            });
            g.finish_block_use([3, 64, 4], Hand::Main);
        });
        assert_eq!(
            any_block_use_stacks(),
            [
                ItemStack::new("minecraft:bucket", 1),
                ItemStack::new("minecraft:glowstone", 4)
            ]
        );
        assert!(g.block_use_original.is_empty());
    });
}

#[test]
#[ignore = "daily"]
fn block_use_registry_guard_final_hand_matches_original() {
    mod_platform::__private::install(Arc::from([]));
    let _recording = Recording::start();
    crate::game::native_guest_turn_tests::with_guests(|g| {
        g.build_registries();
        g.set_mode_id(0);
        g.world
            .chunks
            .insert((0, 0), Arc::new(horizon_client::chunk::Chunk::empty(0, 0)));
        let stone = g
            .pack
            .assets
            .registry
            .default_state("minecraft:stone")
            .unwrap();
        let air = g
            .pack
            .assets
            .registry
            .default_state("minecraft:air")
            .unwrap();
        let hit = Hit {
            pos: [3, 64, 4],
            face: [0, 1, 0],
            point: [3.5, 65.0, 4.5],
            inside: false,
        };
        // Item bindings describe block placement; no exhaustive useOn marker exists.
        // Iterate the entire item registry, a superset including non-block tools.
        let items = g.items().order.clone();
        let mut reports = 0;
        for item in items {
            g.world.set(3, 64, 4, stone).unwrap();
            g.world.set(3, 65, 4, air).unwrap();
            g.inventory[g.selected] = Some(ItemStack::new(&item, 5));
            g.offhand = None;
            SEEN.with_borrow_mut(Vec::clear);
            g.forced_hit = Some(hit);
            g.use_hand(Some(&hit)).unwrap();
            g.forced_hit = None;
            for reported in any_block_use_stacks() {
                reports += 1;
                let final_stack = g
                    .held()
                    .cloned()
                    .unwrap_or_else(|| ItemStack::new("minecraft:air", 0));
                assert!(
                    reported == final_stack || final_stack.item != item,
                    "untracked in-place block use for {item}: reported={reported:?}, final={final_stack:?}"
                );
            }
        }
        assert!(
            reports > 0,
            "registry guard exercised no consuming block uses"
        );
    });
}

fn block_use_wasm_replace(
    host: mod_api::HostSide,
    event: &mut mod_api::RightClickBlockEvent<'_>,
    same: usize,
    continue_use: bool,
) -> mod_api::Flow {
    use mod_api::{Hooks as _, wire::Writer};
    let mod_api::HostSide::Server(host) = host else {
        return mod_api::Flow::Continue;
    };
    let living = host
        .living(host.player(event.click.player).unwrap().entity())
        .unwrap();
    let mut input = Writer::new();
    input.put(&living);
    input.put(&Hand::Main);
    let item = if same == 0 {
        "minecraft:diamond"
    } else {
        "minecraft:glowstone"
    };
    input.put(&Some(ItemStack::new(item, 19).try_into_api().unwrap()));
    let mut output = Writer::new();
    output.put(&if continue_use {
        mod_api::Flow::Continue
    } else {
        mod_api::Flow::Cancel
    });
    output.put(&!continue_use);
    output.put(&mod_api::TriState::Default);
    output.put(&mod_api::TriState::Default);
    output.put(&mod_api::InteractionResult::Consume);
    let escape = |bytes: &[u8]| {
        bytes
            .iter()
            .map(|b| format!("\\{b:02x}"))
            .collect::<String>()
    };
    let setter =
        horizon_mod_wasm::fixture::import_id("BackendMut", "living_set_hand_item").unwrap();
    let bytes = wat::parse_str(horizon_mod_wasm::fixture::by_name(&format!(r#"(module
      (@custom "dylink.0" "\01\04\00\00\00\00")
      (import "env" "memory" (memory 1))
      (import "env" "__indirect_function_table" (table 1 funcref))
      (import "horizon" "host" (func $host (param i32 i32 i32 i32 i32) (result i32)))
      (import "horizon" "host_reply" (func (param i32)))
      (func (export "horizon_layout") (result i64) i64.const {layout})
      (data (i32.const 4096) "{input}")
      (data (i32.const 8192) "{output}")
      (func (export "horizon_in") (param i32) (result i32) i32.const 512)
      (func (export "horizon_hook") (param i32) (result i64)
        i32.const {setter} i32.const 4096 i32.const {input_len} i32.const 16384 i32.const 4096 call $host drop
        i64.const 8192 i64.const 32 i64.shl i64.const {output_len} i64.or)
    )"#, layout=*mod_api::wire::LAYOUT, input=escape(input.bytes()), output=escape(output.bytes()), input_len=input.bytes().len(), output_len=output.bytes().len()), &[("BackendMut", "living_set_hand_item")])).unwrap();
    let module = horizon_mod_wasm::fixture::module(&bytes).unwrap();
    module.right_click_block(mod_api::HostSide::Server(host), event)
}

fn run_block_use_regression(g: &mut Game<'_>, packet: bool, stack: ItemStack) {
    let hit = Hit {
        pos: [3, 64, 4],
        face: [0, 1, 0],
        point: [3.5, 65.0, 4.5],
        inside: false,
    };
    g.lan
        .as_mut()
        .unwrap()
        .hub
        .update_guest(12, |guest| {
            guest.inventory[guest.selected] = Some(stack);
            guest.offhand = None;
        })
        .unwrap();
    SEEN.with_borrow_mut(Vec::clear);
    if packet {
        let gi = g
            .lan
            .as_ref()
            .unwrap()
            .hub
            .guests
            .iter()
            .position(|guest| guest.conn == 12)
            .unwrap();
        assert!(g.guest_use_item_on(12, gi, hit, Hand::Main).is_ok());
    } else {
        g.as_guest(12, |g| {
            g.set_mode_id(0);
            g.forced_hit = Some(hit);
            assert!(g.use_hand(Some(&hit)).unwrap());
            g.forced_hit = None;
        })
        .unwrap();
    }
}

#[test]
#[ignore = "daily"]
fn block_use_hive_bottles_report_shrink_and_exhaustion_on_both_routes() {
    mod_platform::__private::install(Arc::from([]));
    let _recording = Recording::start();
    crate::game::native_guest_turn_tests::with_guests(|g| {
        g.build_registries();
        g.world
            .chunks
            .insert((0, 0), Arc::new(horizon_client::chunk::Chunk::empty(0, 0)));
        let registry = g.pack.assets.registry;
        let hive = registry.default_state("minecraft:beehive").unwrap();
        let mut full = registry.state(hive).unwrap().clone();
        full.properties.insert("honey_level".into(), "5".into());
        let full = registry.id(&full).unwrap();
        for packet in [false, true] {
            for (count, reported, final_hand) in [
                (
                    5,
                    ItemStack::new("minecraft:glass_bottle", 4),
                    ItemStack::new("minecraft:glass_bottle", 4),
                ),
                (
                    1,
                    ItemStack::new("minecraft:air", 0),
                    ItemStack::new("minecraft:honey_bottle", 1),
                ),
            ] {
                g.world.set(3, 64, 4, full).unwrap();
                run_block_use_regression(
                    g,
                    packet,
                    ItemStack::new("minecraft:glass_bottle", count),
                );
                assert_eq!(
                    any_block_use_stacks(),
                    [reported],
                    "packet={packet}, bottles={count}"
                );
                g.as_guest(12, |g| assert_eq!(g.held(), Some(&final_hand)))
                    .unwrap();
                let state = registry.state(g.world.block(3, 64, 4)).unwrap();
                assert_eq!(state.properties["honey_level"], "0");
            }
        }
    });
}

#[test]
#[ignore = "daily"]
fn block_use_lodestone_reports_component_edit_on_both_routes() {
    use horizon_core::nbt::Tag;
    mod_platform::__private::install(Arc::from([]));
    let _recording = Recording::start();
    crate::game::native_guest_turn_tests::with_guests(|g| {
        g.build_registries();
        g.world
            .chunks
            .insert((0, 0), Arc::new(horizon_client::chunk::Chunk::empty(0, 0)));
        let lodestone = g
            .pack
            .assets
            .registry
            .default_state("minecraft:lodestone")
            .unwrap();
        let mut expected = ItemStack::new("minecraft:compass", 1);
        expected.data_mut().set_other(
            "minecraft:lodestone_tracker",
            Some(Tag::compound([
                (
                    "target",
                    Tag::compound([
                        ("dimension", Tag::String("minecraft:overworld".into())),
                        ("pos", Tag::IntArray(vec![3, 64, 4])),
                    ]),
                ),
                ("tracked", Tag::Byte(1)),
            ])),
        );
        for packet in [false, true] {
            g.world.set(3, 64, 4, lodestone).unwrap();
            run_block_use_regression(g, packet, ItemStack::new("minecraft:compass", 1));
            assert_eq!(
                any_block_use_stacks(),
                [expected.clone()],
                "packet={packet}"
            );
            g.as_guest(12, |g| assert_eq!(g.held(), Some(&expected)))
                .unwrap();
        }
    });
}

/// `FlintAndSteelItem.useOn` fires `PLACED_BLOCK` at the placed fire, before
/// the stack is hurt; `FireChargeItem.useOn` has no such trigger.
#[test]
#[ignore = "daily"]
fn flint_and_steel_fire_placement_fires_placed_block_but_a_fire_charge_does_not() {
    mod_platform::__private::install(Arc::from([]));
    let _recording = Recording::start();
    crate::game::native_guest_turn_tests::with_guests(|g| {
        g.build_registries();
        g.world
            .chunks
            .insert((0, 0), Arc::new(horizon_client::chunk::Chunk::empty(0, 0)));
        let stone = g
            .pack
            .assets
            .registry
            .default_state("minecraft:stone")
            .unwrap();
        let air = g
            .pack
            .assets
            .registry
            .default_state("minecraft:air")
            .unwrap();
        for packet in [false, true] {
            g.world.set(3, 64, 4, stone).unwrap();
            g.world.set(3, 65, 4, air).unwrap();
            run_block_use_regression(g, packet, ItemStack::new("minecraft:flint_and_steel", 1));
            assert_ne!(
                g.world.block(3, 65, 4),
                air,
                "the fire is placed: packet={packet}"
            );
            SEEN.with_borrow(|seen| {
                let placed: Vec<&ItemStack> = seen
                    .iter()
                    .filter(|(name, _)| name == "minecraft:placed_block")
                    .map(|(_, stack)| stack.as_ref().unwrap())
                    .collect();
                assert_eq!(placed.len(), 1, "packet={packet}: {seen:?}");
                // The trigger fires before `hurtAndBreak`: the stack is undamaged.
                assert_eq!(
                    placed[0],
                    &ItemStack::new("minecraft:flint_and_steel", 1),
                    "packet={packet}"
                );
            });
            g.world.set(3, 65, 4, air).unwrap();
            run_block_use_regression(g, packet, ItemStack::new("minecraft:fire_charge", 1));
            assert_ne!(
                g.world.block(3, 65, 4),
                air,
                "the fire charge also places fire: packet={packet}"
            );
            SEEN.with_borrow(|seen| {
                assert!(
                    seen.iter()
                        .all(|(name, _)| name != "minecraft:placed_block"),
                    "packet={packet}: {seen:?}"
                );
            });
        }
    });
}
