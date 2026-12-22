//! A mod owns the permission decision for its slot, the game owns drop hooks and rollback.
use crate::game::{
    native_entity_refs::tests::run_on_guest_stack,
    native_menu_places::tests::{backpack_menu, with_base_game},
};
use mod_api::{
    __private::game::Fields, Flow, Hand, Hooks, HostTransaction, ItemPlace, ItemTossEvent,
    MenuClickedEvent, MenuContainer, MenuPart, MenuSlotPickupEvent, MenuSlotPlace, ModEntry,
    PlayerDropPreEvent, ServerHost,
};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Trial {
    deny: &'static str,
    events: Vec<&'static str>,
}

struct Thrower(Arc<Mutex<Trial>>);

struct Lock(Arc<Mutex<Trial>>);

#[mod_api::horizon_part]
impl MenuPart for Lock {
    fn menu_slot_pickup(&self, _: &dyn mod_api::Host, event: &mut MenuSlotPickupEvent<'_>) {
        let mut trial = self.0.lock().unwrap();
        match trial.deny {
            "pickup" => {
                assert_eq!((event.container, event.slot), (MenuContainer::Main, 0));
                assert_eq!(
                    event.context.slot(MenuContainer::Main, 0),
                    Some(event.stack)
                );
            }
            "player" => assert_eq!((event.container, event.slot), (MenuContainer::Player, 9)),
            _ => return,
        }
        assert_eq!(event.context.player, Some(123));
        assert_eq!(event.stack.count(), 64);
        trial.events.push("pickup");
        event.may_pickup = false;
    }
}

impl Thrower {
    fn notify(&self, event: &'static str) -> Flow {
        let mut trial = self.0.lock().unwrap();
        trial.events.push(event);
        if trial.deny == event {
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }
}

#[mod_api::__subscriptions]
impl Hooks for Thrower {
    fn register(&self, r: &mut dyn mod_api::Registrar, _: &mod_api::RegistrationContext) {
        let item = r.item_key("minecraft:shulker_box");
        r.item_container(&item, |_: &dyn mod_api::Host| Some(27));
        r.menu_part("minecraft:generic_9x3", Lock(self.0.clone()));
    }

    fn menu_clicked(&self, host: &mut dyn ServerHost, event: &mut MenuClickedEvent) {
        self.0.lock().unwrap().events.push("click");
        if event.slot != 0 {
            return;
        }
        let menu = host.menu(event.uuid, event.window).unwrap();
        if menu.slot_gives(host, 0) != Some(true) {
            return;
        }
        let player = host.player(event.uuid).unwrap();
        let source = ItemPlace::MenuSlot { menu, slot: 0 };
        let amount = if event.button == 0 {
            1
        } else {
            source.amount(host)
        };
        let resource = source.resource(host).unwrap();
        let _ = host.transaction(|host, tx| {
            assert_eq!(source.extract(host, tx, &resource, amount), amount);
            let item = resource.to_stack(amount).unwrap();
            if player.drop_stack(host, item, true).unwrap().is_none() {
                Ok(())
            } else {
                Err(())
            }
        });
    }

    fn player_drop_pre(
        &self,
        host: &mut dyn ServerHost,
        event: &mut PlayerDropPreEvent<'_>,
    ) -> Flow {
        assert_eq!(event.player, 123);
        if self.0.lock().unwrap().deny == "reenter" {
            let player = host.player(123).unwrap();
            let item =
                mod_api::ItemStack::of(mod_api::__private::item_key("minecraft:dirt").unwrap());
            assert_eq!(
                player.drop_stack(host, item.clone(), true).unwrap(),
                Some(item)
            );
        }
        self.notify("pre")
    }

    fn item_toss(&self, host: &mut dyn ServerHost, event: &mut ItemTossEvent) -> Flow {
        assert!(event.item.return_on_cancel(host));
        self.notify("toss")
    }

    fn entity_join_level(
        &self,
        host: &mut dyn ServerHost,
        event: &mut mod_api::EntityJoinLevelEvent<'_>,
    ) -> Flow {
        if event.kind == "minecraft:item" {
            if self.0.lock().unwrap().deny == "cursor" {
                let cursor = host
                    .player(123)
                    .unwrap()
                    .container_menu(host)
                    .unwrap()
                    .cursor();
                let resource = cursor.resource(host).unwrap();
                host.transaction(|host, tx| {
                    assert_eq!(cursor.extract(host, tx, &resource, 1), 1);
                    Ok::<_, ()>(())
                })
                .unwrap();
            }
            self.notify("join")
        } else {
            Flow::Continue
        }
    }

    fn item_spawn(&self, _: &mut dyn ServerHost, _: &mut mod_api::ItemSpawnEvent<'_>) {
        self.0.lock().unwrap().events.push("spawn");
    }
}

#[test]
#[ignore = "daily"]
fn a_mod_menu_throw_obeys_protection_and_refunds_exactly_once() {
    run_on_guest_stack(|| {
        let trial = Arc::new(Mutex::new(Trial::default()));
        let mods: mod_api::Mods =
            vec![ModEntry::new("thrower", Box::new(Thrower(trial.clone())))].into();
        crate::game::api_values::install_parts(&mods).unwrap();
        mod_platform::testing::with_mods(mods, || {
            with_base_game(|game| {
                let window = backpack_menu(game);
                let menu = game.menu(123, window).unwrap();
                let player = menu.fields().player;
                game.player_back_mod_menu_slots(
                    player,
                    window,
                    vec![
                        MenuSlotPlace::HeldItem {
                            hand: Hand::Main,
                            slot: 0,
                        },
                        MenuSlotPlace::Decoration,
                    ],
                )
                .unwrap();
                trial.lock().unwrap().deny = "player";
                assert_eq!(menu.slot_gives(game, 27), Some(false));
                trial.lock().unwrap().deny = "";
                assert!(game.place_menu_click(123, window, 27, 0, 1));
                let source = ItemPlace::MenuSlot { menu, slot: 0 };
                assert_eq!(source.amount(game), 64);
                let initial = game.dropped.len();
                let before = player.inventory_slots(game).unwrap();
                for (deny, slot, button, left, drops, events) in [
                    ("", 1, 0, 64, 0, &["click"][..]),
                    ("pickup", 0, 0, 64, 0, &["click", "pickup"]),
                    ("pickup", 0, 1, 64, 0, &["click", "pickup"]),
                    ("pre", 0, 0, 64, 0, &["click", "pre"]),
                    ("toss", 0, 1, 64, 0, &["click", "pre", "toss"]),
                    ("join", 0, 0, 64, 0, &["click", "pre", "toss", "join"]),
                    ("", 0, 0, 63, 1, &["click", "pre", "toss", "join", "spawn"]),
                    ("", 0, 1, 0, 2, &["click", "pre", "toss", "join", "spawn"]),
                ] {
                    *trial.lock().unwrap() = Trial {
                        deny,
                        events: Vec::new(),
                    };
                    game.lan.as_mut().unwrap().hub.native_menu_events.push(
                        horizon_client::lan::menu::NativeMenuEvent::Click {
                            uuid: 123,
                            window,
                            slot,
                            button,
                            mode: 4,
                        },
                    );
                    game.run_native_menu_events();
                    assert_eq!(trial.lock().unwrap().events, events);
                    assert_eq!(source.amount(game), left);
                    assert_eq!(game.dropped.len(), initial + drops);
                    assert_eq!(
                        menu.slot(game, 0).unwrap().map_or(0, |stack| stack.count()),
                        left
                    );
                    if drops == 0 {
                        assert_eq!(player.inventory_slots(game).unwrap(), before);
                    }
                }
                assert_eq!(game.dropped[initial].stack.count, 1);
                assert_eq!(game.dropped[initial + 1].stack.count, 63);
            });
        });
    });
}

#[test]
#[ignore = "daily"]
fn outside_clicks_drop_the_carried_stack_only_after_admission() {
    run_on_guest_stack(|| {
        let trial = Arc::new(Mutex::new(Trial::default()));
        let mods: mod_api::Mods =
            vec![ModEntry::new("thrower", Box::new(Thrower(trial.clone())))].into();
        crate::game::api_values::install_parts(&mods).unwrap();
        mod_platform::testing::with_mods(mods, || {
            with_base_game(|game| {
                let window = backpack_menu(game);
                let menu = game.menu(123, window).unwrap();
                let player = menu.fields().player;
                let click = |game: &mut crate::game::Game<'_>, window, slot, button, mode| {
                    game.lan.as_mut().unwrap().hub.native_menu_events.push(
                        horizon_client::lan::menu::NativeMenuEvent::Click {
                            uuid: 123,
                            window,
                            slot,
                            button,
                            mode,
                        },
                    );
                    game.run_native_menu_events();
                };
                // A menu without slot backings still belongs to its mod.
                click(game, window, -999, 0, 0);
                assert_eq!(trial.lock().unwrap().events, ["click"]);
                game.player_back_mod_menu_slots(
                    player,
                    window,
                    vec![MenuSlotPlace::HeldItem {
                        hand: Hand::Main,
                        slot: 0,
                    }],
                )
                .unwrap();
                game.lan.as_mut().unwrap().hub.update_guest(1, |g| {
                    g.game_mode = 0;
                    g.inventory[9].as_mut().unwrap().data_mut().custom_name =
                        Some(horizon_core::nbt::Tag::String("delivery".into()));
                });
                assert!(game.place_menu_click(123, window, 27, 0, 1));
                assert!(game.place_menu_click(123, window, 0, 0, 0));
                let original = game.menu_carried(menu).unwrap().unwrap();
                assert_eq!(original.count, 64);
                let before = player.inventory_slots(game).unwrap();
                let initial = game.dropped.len();
                for (id, slot, button, mode) in [
                    (window + 1, -999, 0, 0),
                    (window, -998, 0, 0),
                    (window, -999, 2, 0),
                    (window, -999, 0, 1),
                    (window, -999, 0, 4),
                ] {
                    click(game, id, slot, button, mode);
                    assert_eq!(game.menu_carried(menu), Some(Some(original.clone())));
                    assert_eq!(game.dropped.len(), initial);
                }
                for (deny, mode, button, left, drops, events) in [
                    ("", 3, 1, 64, 0, &[][..]),
                    ("pre", 0, 1, 64, 0, &["pre"]),
                    ("toss", 0, 0, 64, 0, &["pre", "toss"]),
                    ("join", 0, 1, 64, 0, &["pre", "toss", "join"]),
                    ("cursor", 0, 1, 64, 0, &["pre", "toss", "join"]),
                    ("reenter", 0, 1, 63, 1, &["pre", "toss", "join", "spawn"]),
                    ("", 1, 1, 62, 2, &["pre", "toss", "join", "spawn"]),
                    ("", 1, 0, 0, 3, &["pre", "toss", "join", "spawn"]),
                    ("", 0, 0, 0, 3, &[]),
                ] {
                    *trial.lock().unwrap() = Trial {
                        deny,
                        events: Vec::new(),
                    };
                    game.lan
                        .as_mut()
                        .unwrap()
                        .hub
                        .update_guest(1, |g| g.game_mode = mode);
                    click(game, window, -999, button, 0);
                    assert_eq!(trial.lock().unwrap().events, events, "{deny}");
                    let expected = (left > 0).then(|| horizon_client::items::ItemStack {
                        count: left,
                        ..original.clone()
                    });
                    assert_eq!(game.menu_carried(menu), Some(expected), "{deny}");
                    assert_eq!(player.inventory_slots(game).unwrap(), before, "{deny}");
                    assert_eq!(game.dropped.len(), initial + drops, "{deny}");
                }
                for (i, count) in [1, 1, 62].into_iter().enumerate() {
                    let stack = &game.dropped[initial + i].stack;
                    assert_eq!(stack.count, count);
                    assert!(stack.same_item_same_components(&original));
                }
            });
        });
    });
}
