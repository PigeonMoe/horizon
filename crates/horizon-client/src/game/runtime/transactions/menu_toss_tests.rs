//! A real backed menu, player turn and toss. Menu output validation and entity
//! admission can both refuse this click after the storage handler extracted.
use crate::game::{
    Game,
    native_entity_refs::tests::run_on_guest_stack,
    native_menu_places::tests::{backpack_menu, held_slot, with_base_game},
};
use horizon_client::items::ItemStack;
use mod_api::{
    __private::game::Fields, Flow, Hand, Hooks, ItemPlace, ItemTossEvent, MenuSlotPlace,
    MenuSlotWrite, ModEntry, ServerHost,
};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Seen {
    bad_output: bool,
    veto: bool,
    close: bool,
    sibling: Option<u32>,
    joins: Vec<u32>,
    spawns: Vec<u32>,
    batches: usize,
}

struct MenuChanges(Arc<Mutex<Seen>>);
#[mod_api::horizon_part]
impl mod_api::MenuPart for MenuChanges {
    fn menu_slot_changed(
        &self,
        _: &dyn mod_api::Host,
        event: &mut mod_api::MenuSlotChangedEvent<'_>,
    ) {
        let mut seen = self.0.lock().unwrap();
        seen.batches += 1;
        if seen.bad_output {
            event.writes.push(MenuSlotWrite::new(99, None));
        }
    }
}

struct Listener(Arc<Mutex<Seen>>);
#[mod_api::__subscriptions]
impl Hooks for Listener {
    fn register(&self, r: &mut dyn mod_api::Registrar, _: &mod_api::RegistrationContext) {
        let item = r.item_key("minecraft:shulker_box");
        r.item_container(&item, |_: &dyn mod_api::Host| Some(27));
        r.menu_part("minecraft:generic_9x3", MenuChanges(self.0.clone()));
    }

    fn item_toss(&self, host: &mut dyn ServerHost, event: &mut ItemTossEvent) -> Flow {
        assert_eq!(event.player, 123);
        assert!(event.item.set_no_pickup_delay(host));
        assert!(!event.item.entity().teleport_to_level(
            host,
            "minecraft:the_nether",
            [1.0, 65.0, 1.0],
            None
        ));
        // This second join must wait its turn and keep its own veto.
        let level = host.level("minecraft:overworld").unwrap();
        let dirt = mod_api::ItemStack::of(mod_api::__private::item_key("minecraft:dirt").unwrap());
        let extra = level
            .spawn_item(host, 0.5, 65.0, 0.5, dirt, 10)
            .unwrap()
            .unwrap();
        self.0.lock().unwrap().sibling = Some(extra.id());
        Flow::Continue
    }

    fn entity_join_level(
        &self,
        host: &mut dyn ServerHost,
        event: &mut mod_api::EntityJoinLevelEvent<'_>,
    ) -> Flow {
        if event.kind == "minecraft:item" {
            let mut seen = self.0.lock().unwrap();
            seen.joins.push(event.entity);
            if seen.veto || Some(event.entity) == seen.sibling {
                return Flow::Cancel;
            }
            if seen.close {
                drop(seen);
                host.close_menu(123);
            }
        }
        Flow::Continue
    }

    fn item_spawn(&self, _: &mut dyn ServerHost, event: &mut mod_api::ItemSpawnEvent<'_>) {
        self.0.lock().unwrap().spawns.push(event.entity);
    }
}

fn throw(game: &mut Game<'_>) -> u32 {
    game.as_guest(1, |game| {
        game.throw_from_eyes(
            ItemStack::new("minecraft:stone", 1),
            [0.5, 65.0, 0.5],
            false,
            true,
        )
        .unwrap()
    })
    .unwrap()
}

#[test]
#[ignore = "daily"]
fn menu_toss_requires_both_valid_slot_writes_and_one_successful_join() {
    run_on_guest_stack(|| {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let mods: mod_api::Mods =
            vec![ModEntry::new("menu_toss", Box::new(Listener(seen.clone())))].into();
        crate::game::api_values::install_parts(&mods).unwrap();
        mod_platform::testing::with_mods(mods, || {
            with_base_game(|game| {
                let window = backpack_menu(game);
                let menu = game.menu(123, window).unwrap();
                game.player_back_mod_menu_slots(
                    menu.fields().player,
                    window,
                    vec![MenuSlotPlace::HeldItem {
                        hand: Hand::Main,
                        slot: 0,
                    }],
                )
                .unwrap();
                assert!(game.place_menu_click(123, window, 27, 0, 1));
                let source = ItemPlace::MenuSlot { menu, slot: 0 };
                assert_eq!(source.amount(game), 64);
                game.native_lifecycle.menu_throw = Some(menu);
                let initial = game.dropped.len();

                let outer = game.transaction_open();
                let inner = game.transaction_open();
                let nested = throw(game);
                assert!(!game.stage_menu_toss(nested));
                game.transaction_close(&inner, false);
                assert!(!game.stage_menu_toss(nested));
                game.transaction_close(&outer, false);
                assert_eq!(game.dropped.len(), initial);
                assert!(seen.lock().unwrap().joins.is_empty());

                // A different unannounced item must not be skipped or flushed
                // to permit this toss. Both remain owned by the original edit.
                let earlier = game.transaction_open();
                game.spawn_item(
                    ItemStack::new("minecraft:iron_ingot", 1),
                    [0.5, 65.0, 0.5],
                    [0.0; 3],
                    10,
                )
                .unwrap();
                let late = throw(game);
                assert!(!game.stage_menu_toss(late));
                game.transaction_close(&earlier, false);
                assert!(seen.lock().unwrap().joins.is_empty());
                assert!(game.native_lifecycle.pending_item_spawns.is_empty());
                assert_eq!(game.dropped.len(), initial);

                for (commit, bad_output, veto) in [
                    (false, false, false),
                    (true, true, false),
                    (true, false, true),
                    (true, false, false),
                ] {
                    *seen.lock().unwrap() = Seen {
                        bad_output,
                        veto,
                        ..Seen::default()
                    };
                    let seal = game.transaction_open();
                    let resource = source.resource(game).unwrap();
                    assert_eq!(source.extract(game, seal.transaction(), &resource, 1), 1);
                    let id = throw(game);
                    assert!(game.stage_menu_toss(id));
                    let pending = game.entity(id).unwrap();
                    assert!(!game.entity_teleport_to_level(
                        pending,
                        "minecraft:the_nether",
                        [0.5, 65.0, 0.5],
                        None
                    ));
                    assert!(!game.stage_menu_toss(id));
                    assert!(seen.lock().unwrap().joins.is_empty());
                    game.transaction_close(&seal, commit);
                    assert!(game.native_lifecycle.pending_item_spawns.is_empty());
                    game.native_joins_flush(false, 0);

                    let seen = seen.lock().unwrap();
                    assert_eq!(seen.batches, usize::from(commit));
                    let sibling = seen.sibling.unwrap();
                    if commit && !bad_output && !veto {
                        assert_eq!(seen.joins, [id, sibling]);
                        assert_eq!(seen.spawns, [id]);
                        assert_eq!(source.amount(game), 63);
                        assert_eq!(game.dropped.len(), initial + 1);
                        let item = game.dropped.iter().find(|item| item.id == id).unwrap();
                        assert_eq!(item.stack, ItemStack::new("minecraft:stone", 1));
                        assert_eq!(item.pickup_delay, 0);
                    } else {
                        assert_eq!(seen.joins, if veto { vec![id] } else { vec![] });
                        assert!(seen.spawns.is_empty());
                        assert_eq!(source.amount(game), 64);
                        assert_eq!(game.dropped.len(), initial);
                    }
                }

                // A mutable join listener can close the exact window that paid
                // for the throw. Check the original physical slot after close.
                *seen.lock().unwrap() = Seen {
                    close: true,
                    ..Seen::default()
                };
                let seal = game.transaction_open();
                let resource = source.resource(game).unwrap();
                assert_eq!(source.extract(game, seal.transaction(), &resource, 1), 1);
                let id = throw(game);
                assert!(game.stage_menu_toss(id));
                game.transaction_close(&seal, true);
                assert!(game.menu(123, window).is_none());
                assert_eq!(held_slot(0).amount(game), 63);
                assert!(seen.lock().unwrap().spawns.is_empty());
                assert!(game.native_lifecycle.pending_item_spawns.is_empty());
                assert_eq!(game.dropped.len(), initial + 1);
            })
        });
    });
}
