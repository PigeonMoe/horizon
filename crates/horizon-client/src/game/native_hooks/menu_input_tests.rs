#![cfg(test)]
//! Guest menu input reaches the guard before the individual menu handlers.
use super::{Game, ItemStack};
use crate::game::{native_guest_turn_tests::with_guests, native_living_flags::tests::packets};
use horizon_client::lan::{PlayerSender, recipes};
use horizon_protocol::buf::Writer;
use horizon_protocol::packets::{
    configuration::CustomPayload,
    play::{Clientbound, ContainerClick, Serverbound},
    recipes::PlaceRecipe,
};
use mod_api::{ContainerClickEvent, Flow, Hooks, MenuInputPreEvent, ModEntry, ServerHost};
use mod_platform::testing::with_mods;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Events {
    veto: Option<(i32, &'static str)>,
    inputs: Vec<(u128, i32, String)>,
    clicks: Vec<(i32, i32, i32, i32)>,
}

struct Guard(Arc<Mutex<Events>>);

#[mod_api::__subscriptions]
impl Hooks for Guard {
    fn menu_input_pre(&self, _: &mut dyn ServerHost, event: &mut MenuInputPreEvent<'_>) -> Flow {
        let mut events = self.0.lock().unwrap();
        events
            .inputs
            .push((event.player, event.window, event.action.to_owned()));
        if events.veto == Some((event.window, event.action)) {
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }

    fn container_click(&self, _: &mut dyn ServerHost, event: &mut ContainerClickEvent<'_>) -> Flow {
        self.0
            .lock()
            .unwrap()
            .clicks
            .push((event.window, event.slot, event.button, event.mode));
        Flow::Continue
    }
}

fn with_guard(test: impl FnOnce(&mut Game<'_>, &Mutex<Events>)) {
    let events = Arc::new(Mutex::new(Events::default()));
    let mods = vec![ModEntry::new("menu_guard", Box::new(Guard(events.clone())))];
    with_mods(mods.into(), || with_guests(|game| test(game, &events)));
}

fn click(container: i32, slot: i16, button: i8, input: i32) -> Serverbound {
    Serverbound::ContainerClick(ContainerClick {
        container,
        state: 0,
        slot,
        button,
        input,
        changed: Vec::new(),
        carried: None,
    })
}

#[test]
#[ignore = "daily"]
fn menu_veto_discards_a_partial_drag_and_preserves_click_dispatch() {
    with_guard(|game, events| {
        let stone = |count| Some(ItemStack::new("minecraft:stone", count));
        game.lan.as_mut().unwrap().hub.guests.update(0, |g| {
            g.carried = stone(8);
        });
        let drag = |slot, button| click(0, slot, button, 5);
        // QUICK_CRAFT starts, adds slot 9, then loses permission while adding slot 10.
        game.lan_guest_packet(12, drag(-999, 0));
        game.lan_guest_packet(12, drag(9, 1));
        events.lock().unwrap().veto = Some((0, "drag"));
        game.lan_guest_packet(12, drag(10, 1));
        events.lock().unwrap().veto = None;
        // A permitted release must not apply even the previously accepted slot.
        game.lan_guest_packet(12, drag(-999, 2));
        let guest = &game.lan.as_ref().unwrap().hub.guests[0];
        assert_eq!(guest.carried, stone(8));
        assert!(guest.inventory[9].is_none() && guest.inventory[10].is_none());

        for (slot, button) in [(-999, 0), (9, 1), (10, 1), (-999, 2)] {
            game.lan_guest_packet(12, drag(slot, button));
        }
        let guest = &game.lan.as_ref().unwrap().hub.guests[0];
        assert!(guest.carried.is_none());
        assert_eq!(guest.inventory[9], stone(4));
        assert_eq!(guest.inventory[10], stone(4));
        assert_eq!(
            events.lock().unwrap().inputs,
            vec![(12, 0, "drag".to_owned()); 8]
        );

        // Only the ordinary pickup belongs to the existing container_click hook.
        game.lan_guest_packet(12, click(0, 9, 0, 0));
        let guest = &game.lan.as_ref().unwrap().hub.guests[0];
        assert_eq!(guest.carried, stone(4));
        assert!(guest.inventory[9].is_none());
        let events = events.lock().unwrap();
        assert_eq!(events.inputs.last(), Some(&(12, 0, "click".to_owned())));
        assert_eq!(events.clicks, [(0, 9, 0, 0)]);
    });
}

#[test]
#[ignore = "daily"]
fn menu_veto_restores_predicted_crafter_slot_state() {
    use horizon_client::{containers::BlockEntity, lan::menu::Slots};
    use horizon_protocol::packets::play::ContainerSlotStateChanged;

    with_guard(|game, events| {
        let pos = (4, 64, 5);
        game.world
            .block_entities
            .insert(pos, BlockEntity::Crafter(Default::default()));
        let (tx, rx) = std::sync::mpsc::channel();
        let hub = &mut game.lan.as_mut().unwrap().hub;
        hub.guests.update(0, |guest| {
            guest.sender = PlayerSender::new(tx, Arc::default());
        });
        let window = hub
            .open_menu_window(
                12,
                "minecraft:crafter_3x3",
                None,
                horizon_core::nbt::Tag::String("test".into()),
                Some(pos),
                Slots::Block(pos),
                vec![None; 9],
                None,
            )
            .unwrap();
        let disable = || {
            Serverbound::ContainerSlotStateChanged(ContainerSlotStateChanged {
                container: window,
                slot: 4,
                enabled: false,
            })
        };
        let disabled = |game: &Game<'_>| {
            let Some(BlockEntity::Crafter(c)) = game.world.block_entities.get(&pos) else {
                panic!("crafter disappeared");
            };
            c.disabled[4]
        };
        let slot_updates = |game: &mut Game<'_>| {
            game.lan.as_mut().unwrap().hub.sync_containers(&game.world);
            packets(&rx)
                .into_iter()
                .filter_map(|packet| match packet {
                    Clientbound::ContainerSetData(d) if d.container == window && d.id == 4 => {
                        Some(d.value)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        // The client has already received the initial enabled state, then
        // predicts the toggle locally. An unchanged slot still needs a reply.
        assert_eq!(slot_updates(game), [0]);
        assert!(slot_updates(game).is_empty());
        events.lock().unwrap().veto = Some((window, "slot_state"));
        game.lan_guest_packet(12, disable());
        assert!(!disabled(game));
        assert_eq!(slot_updates(game), [0]);

        events.lock().unwrap().veto = None;
        game.lan_guest_packet(12, disable());
        assert!(disabled(game));
        assert_eq!(slot_updates(game), [1]);
        assert_eq!(
            events.lock().unwrap().inputs,
            vec![(12, window, "slot_state".to_owned()); 2]
        );
    });
}

#[test]
#[ignore = "daily"]
fn menu_veto_blocks_table_clicks_and_recipe_placement() {
    with_guard(|game, events| {
        let index = &world_stations!(game).recipe_index;
        let id = "minecraft:coal_block";
        let recipe = index.first_display(id).unwrap();
        let coal = |count| ItemStack::new("minecraft:coal", count);
        game.lan.as_mut().unwrap().hub.guests.update(0, |g| {
            g.recipe_book.add_recipes(index, &[id.to_owned()]);
            g.inventory[0] = Some(coal(9));
        });
        let window = game.lan_open_crafting_menu(12, None, Vec::new()).unwrap();
        assert_ne!(window, 0);
        let place = || {
            Serverbound::PlaceRecipe(PlaceRecipe {
                container: window,
                recipe,
                use_max: false,
            })
        };
        let slot = |game: &Game<'_>, i| {
            let table = game.lan.as_ref().unwrap().menus[&12]
                .crafting
                .table
                .as_ref()
                .unwrap();
            table.2.slot(i).cloned()
        };

        events.lock().unwrap().veto = Some((window, "place_recipe"));
        game.lan_guest_packet(12, place());
        assert_eq!(
            game.lan.as_ref().unwrap().hub.guests[0].inventory[0],
            Some(coal(9))
        );
        assert!((0..10).all(|i| slot(game, i).is_none()));

        events.lock().unwrap().veto = Some((window, "click"));
        game.lan_guest_packet(12, place());
        assert!(game.lan.as_ref().unwrap().hub.guests[0].inventory[0].is_none());
        let result = Some(ItemStack::new(id, 1));
        assert_eq!(slot(game, 0), result);
        game.lan_guest_packet(12, click(window, 0, 0, 0));
        assert!(game.lan.as_ref().unwrap().hub.guests[0].carried.is_none());
        assert_eq!(slot(game, 0), result);
        assert!((1..10).all(|i| slot(game, i) == Some(coal(1))));

        events.lock().unwrap().veto = None;
        game.lan_guest_packet(12, click(window, 0, 0, 0));
        assert_eq!(game.lan.as_ref().unwrap().hub.guests[0].carried, result);
        assert!((0..10).all(|i| slot(game, i).is_none()));

        // Reopening returns the result to the inventory. The recipe viewer now
        // has a new window, and a delayed request for the old one must be ignored.
        let current = game.lan_open_crafting_menu(12, None, Vec::new()).unwrap();
        assert_ne!(current, window);
        let (tx, rx) = std::sync::mpsc::channel();
        game.lan.as_mut().unwrap().hub.guests.update(0, |g| {
            g.brand = "horizon".into();
            g.sender = PlayerSender::new(tx, Arc::default());
            g.inventory[1] = Some(coal(9));
        });
        let transfer = |game: &mut Game<'_>, container| {
            let mut request = Writer::new();
            request.varint(container);
            request.string(id);
            game.lan_guest_packet(
                12,
                Serverbound::CustomPayload(CustomPayload {
                    channel: recipes::TRANSFER_CHANNEL.into(),
                    data: request.data,
                }),
            );
            packets(&rx)
                .into_iter()
                .filter_map(|packet| match packet {
                    Clientbound::CustomPayload(p) if p.channel == recipes::TRANSFER_CHANNEL => {
                        recipes::decode_transfer_reply(&p.data).unwrap()
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        // The viewer gets NotIntoMenu (3) for stale and vetoed requests, Moves (0) on success.
        assert_eq!(transfer(game, window), [(window, 3)]);
        assert!((0..10).all(|i| slot(game, i).is_none()));

        events.lock().unwrap().veto = Some((current, "recipe_transfer"));
        assert_eq!(transfer(game, current), [(current, 3)]);
        assert_eq!(
            game.lan.as_ref().unwrap().hub.guests[0].inventory[1],
            Some(coal(9))
        );
        assert!((0..10).all(|i| slot(game, i).is_none()));
        events.lock().unwrap().veto = None;
        assert_eq!(transfer(game, current), [(current, 0)]);
        assert!(game.lan.as_ref().unwrap().hub.guests[0].inventory[1].is_none());
        assert!((1..10).all(|i| slot(game, i) == Some(coal(1))));
        assert_eq!(slot(game, 0), result);

        let events = events.lock().unwrap();
        assert_eq!(
            events.inputs,
            [
                (12, window, "place_recipe".to_owned()),
                (12, window, "place_recipe".to_owned()),
                (12, window, "click".to_owned()),
                (12, window, "click".to_owned()),
                (12, current, "recipe_transfer".to_owned()),
                (12, current, "recipe_transfer".to_owned()),
            ]
        );
        assert!(events.clicks.is_empty());
    });
}
