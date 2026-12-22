//! A mod owns the permission decision for its slot, the game owns drop hooks and rollback.
use crate::game::{
    native_entity_refs::tests::run_on_guest_stack,
    native_menu_places::tests::{backpack_menu, with_base_game},
};
use mod_api::{
    __private::game::Fields, Flow, Hand, Hooks, HostTransaction, ItemPlace, ItemTossEvent,
    MenuClickedEvent, MenuSlotPlace, ModEntry, PlayerDropPreEvent, ServerHost,
};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Trial {
    deny: &'static str,
    events: Vec<&'static str>,
}

struct Thrower(Arc<Mutex<Trial>>);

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
    }

    fn menu_clicked(&self, host: &mut dyn ServerHost, event: &mut MenuClickedEvent) {
        self.0.lock().unwrap().events.push("click");
        if event.slot != 0 {
            return;
        }
        let menu = host.menu(event.uuid, event.window).unwrap();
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

    fn player_drop_pre(&self, _: &mut dyn ServerHost, event: &mut PlayerDropPreEvent<'_>) -> Flow {
        assert_eq!(event.player, 123);
        self.notify("pre")
    }

    fn item_toss(&self, host: &mut dyn ServerHost, event: &mut ItemTossEvent) -> Flow {
        assert!(event.item.return_on_cancel(host));
        self.notify("toss")
    }

    fn entity_join_level(
        &self,
        _: &mut dyn ServerHost,
        event: &mut mod_api::EntityJoinLevelEvent<'_>,
    ) -> Flow {
        if event.kind == "minecraft:item" {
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
                assert!(game.place_menu_click(123, window, 27, 0, 1));
                let source = ItemPlace::MenuSlot { menu, slot: 0 };
                assert_eq!(source.amount(game), 64);
                let initial = game.dropped.len();
                let before = player.inventory_slots(game).unwrap();
                for (deny, slot, button, left, drops, events) in [
                    ("", 1, 0, 64, 0, &["click"][..]),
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
