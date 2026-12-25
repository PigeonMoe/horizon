use super::Game;
use crate::game::{
    Screen,
    native_entity_refs::tests::{bind_acting_guest, with_game},
};
use horizon_client::{first_person::Hand, items::ItemStack, motion::PlayerMotion};
use horizon_core::{geometry::Vec3, nbt::Tag};
use mod_api::{Flow, Hooks, HostSide, ModEntry, ServerHost};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Decisions {
    refuse: bool,
    replace: bool,
    end_early: bool,
    before: Vec<(Hand, u32)>,
    finished: usize,
}

struct Listener(Arc<Mutex<Decisions>>);

#[mod_api::__subscriptions]
impl Hooks for Listener {
    fn living_entity_use_item_tick(
        &self,
        _: HostSide,
        _: &mut mod_api::LivingEntityUseItemTickEvent<'_>,
    ) -> Flow {
        if self.0.lock().unwrap().end_early {
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }

    fn player_item_consume_pre(
        &self,
        host: &mut dyn ServerHost,
        event: &mut mod_api::PlayerItemConsumePreEvent<'_>,
    ) -> Flow {
        assert_eq!(Some(event.player), host.players().acting_player());
        if self.0.lock().unwrap().replace {
            let stone = host
                .item_from_snbt(r#"{id:"minecraft:stone",count:3}"#)
                .unwrap();
            event
                .player
                .set_inventory_slot(host, 40, Some(stone))
                .unwrap();
        }
        let mut policy = self.0.lock().unwrap();
        policy.before.push((event.hand, event.stack.count()));
        if policy.refuse {
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }

    fn living_entity_use_item_finish(
        &self,
        _: HostSide,
        _: &mut mod_api::LivingEntityUseItemFinishEvent<'_>,
    ) {
        self.0.lock().unwrap().finished += 1;
    }
}

fn with_player(test: impl FnOnce(&mut Game<'_>, &Mutex<Decisions>)) {
    let policy = Arc::new(Mutex::new(Decisions::default()));
    let mods: mod_api::Mods =
        vec![ModEntry::new("consume", Box::new(Listener(policy.clone())))].into();
    mod_platform::testing::with_mods(mods, || {
        with_game(|game| {
            game.player = Some(PlayerMotion::new(game.motion, Vec3::ZERO).unwrap());
            game.player.as_mut().unwrap().entity_id = 2;
            game.lan_acting = Some(12);
            game.lan_acting_uuid = Some(42);
            game.lan_acting_name = Some("Consumer".into());
            game.lan_acting_entity = Some(2);
            game.lan_acting_permission = Some(0);
            bind_acting_guest(game);
            game.screen = Screen::Playing;
            game.right = true;
            game.creative = false;
            game.player.as_mut().unwrap().health.food.food = 6;
            test(game, &policy);
        });
    });
}

#[test]
#[ignore = "daily"]
fn a_listener_can_replace_the_active_stack_without_consuming_its_replacement() {
    with_player(|game, policy| {
        game.offhand = Some(ItemStack::new("minecraft:apple", 2));
        assert!(game.with_hand(Hand::Off, |g| g.start_using_item()));
        game.use_duration = 1;
        policy.lock().unwrap().replace = true;
        game.tick_using();
        assert_eq!(game.offhand, Some(ItemStack::new("minecraft:stone", 3)));
        assert_eq!(game.player.as_ref().unwrap().health.food.food, 6);
        assert!(game.using.is_none());
        let result = policy.lock().unwrap();
        assert_eq!(result.before, [(Hand::Off, 2)]);
        assert_eq!(result.finished, 0);
    });
}

#[test]
#[ignore = "daily"]
fn revocation_at_the_last_tick_preserves_food_and_drink_in_either_hand() {
    with_player(|game, policy| {
        for hand in [Hand::Main, Hand::Off] {
            for item in [
                "minecraft:apple",
                "minecraft:potion",
                "minecraft:ominous_bottle",
            ] {
                for early in [false, true] {
                    let stack = ItemStack::new(item, 2);
                    *policy.lock().unwrap() = Decisions::default();
                    game.with_hand(hand, |g| {
                        *g.held_mut() = Some(stack.clone());
                        assert!(g.start_using_item());
                    });
                    game.use_duration = if early { 30 } else { 2 };
                    game.tick_using();
                    assert!(game.using.is_some());
                    assert!(policy.lock().unwrap().before.is_empty());
                    policy.lock().unwrap().refuse = true;
                    policy.lock().unwrap().end_early = early;
                    game.tick_using();
                    game.tick_using();
                    assert!(game.using.is_none() && game.use_start.item.is_none());
                    game.with_hand(hand, |g| {
                        assert_eq!(g.held(), Some(&stack), "{item}, {early}")
                    });
                    assert_eq!(game.player.as_ref().unwrap().health.food.food, 6);
                    assert!(
                        !game
                            .inventory
                            .iter()
                            .flatten()
                            .any(|s| &*s.item == "minecraft:glass_bottle")
                    );
                    let result = policy.lock().unwrap();
                    assert_eq!(result.before, [(hand, 2)]);
                    assert_eq!(result.finished, 0);
                }
            }
        }
        // A shortened non-consumable use still finishes without a veto.
        *game.held_mut() = Some(ItemStack::new("minecraft:spyglass", 1));
        assert!(game.start_using_item());
        game.tick_using();
        let result = policy.lock().unwrap();
        assert_eq!(result.before.len(), 1);
        assert_eq!(result.finished, 1);
    });
}

#[test]
#[ignore = "daily"]
fn instant_consumption_can_be_refused_and_then_allowed_without_starting_a_use() {
    with_player(|game, policy| {
        let mut stack = ItemStack::new("minecraft:apple", 2);
        stack.data_mut().set_other(
            "minecraft:consumable",
            Some(Tag::compound([(
                "consume_seconds",
                Tag::Float(0.0f32.to_bits()),
            )])),
        );
        let info = game.items().get(&stack.item).unwrap().clone();
        *game.held_mut() = Some(stack.clone());
        policy.lock().unwrap().refuse = true;
        assert!(game.start_eating(&info));
        assert_eq!(game.held(), Some(&stack));
        assert_eq!(game.player.as_ref().unwrap().health.food.food, 6);
        policy.lock().unwrap().refuse = false;
        assert!(game.start_eating(&info));
        assert_eq!(game.held().unwrap().count, 1);
        assert_eq!(game.player.as_ref().unwrap().health.food.food, 10);
        assert!(game.using.is_none());
        assert_eq!(policy.lock().unwrap().before, [(Hand::Main, 2); 2]);
    });
}

#[test]
#[ignore = "daily"]
fn a_drink_honours_removed_and_replaced_remainders_before_giving_extra_bottles() {
    with_player(|game, policy| {
        let mut juice = ItemStack::new("minecraft:potion", 2);
        juice.data_mut().set_other(
            "!minecraft:use_remainder",
            Some(Tag::compound(Vec::<(&str, Tag)>::new())),
        );
        *game.held_mut() = Some(juice);
        for left in [1, 0] {
            assert!(game.start_using_item());
            game.use_duration = 1;
            game.tick_using();
            assert_eq!(game.held().map_or(0, |s| s.count), left);
            assert!(
                !game
                    .inventory
                    .iter()
                    .flatten()
                    .any(|s| &*s.item == "minecraft:glass_bottle")
            );
        }
        for remainder in ["minecraft:bowl", "minecraft:glass_bottle"] {
            let mut drink = ItemStack::new("minecraft:potion", 1);
            if remainder == "minecraft:bowl" {
                drink.data_mut().set_other(
                    "minecraft:use_remainder",
                    Some(Tag::compound([("id", Tag::String(remainder.into()))])),
                );
            }
            *game.held_mut() = Some(drink);
            assert!(game.start_using_item());
            game.use_duration = 1;
            game.tick_using();
            assert_eq!(game.held(), Some(&ItemStack::new(remainder, 1)));
        }
        let result = policy.lock().unwrap();
        assert_eq!(result.before.len(), 4);
        assert_eq!(result.finished, 4);
    });
}
