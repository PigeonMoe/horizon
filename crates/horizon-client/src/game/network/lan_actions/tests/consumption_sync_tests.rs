use super::*;
use crate::game::{
    native_entity_refs::tests::run_on_guest_stack, native_guest_turn_tests::with_guests,
    native_sound_refs::tests::packets,
};
use horizon_client::lan::{Out, PlayerSender};
use horizon_core::nbt::Tag;
use horizon_protocol::entity_data::{Value, serializer};
use mod_api::{Flow, Hooks, ModEntry, PlayerItemConsumePreEvent, ServerHost};
use std::sync::{Arc, mpsc};

struct RefuseMeal {
    reject_start: bool,
}

#[mod_api::__subscriptions]
impl Hooks for RefuseMeal {
    fn living_entity_use_item_start(
        &self,
        _: mod_api::HostSide<'_>,
        _: &mut mod_api::LivingEntityUseItemStartEvent<'_>,
    ) -> Flow {
        if self.reject_start {
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }

    fn player_item_consume_pre(
        &self,
        _: &mut dyn ServerHost,
        event: &mut PlayerItemConsumePreEvent<'_>,
    ) -> Flow {
        if event.player.uuid() == 12 {
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }
}

fn with_policy(reject_start: bool, test: impl FnOnce(&mut Game<'_>) + Send + 'static) {
    run_on_guest_stack(move || {
        let mods = vec![ModEntry::new(
            "refuse_meal",
            Box::new(RefuseMeal { reject_start }),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || with_guests(test));
    });
}

fn listen(game: &mut Game<'_>, conn: u32) -> mpsc::Receiver<Out> {
    let (tx, rx) = mpsc::channel();
    game.lan
        .as_mut()
        .unwrap()
        .hub
        .update_guest(conn, |g| g.sender = PlayerSender::new(tx, Arc::default()))
        .unwrap();
    rx
}

fn use_packets(rx: &mpsc::Receiver<Out>) -> Vec<C> {
    packets(rx)
        .into_iter()
        .filter(|packet| match packet {
            C::SetEntityData(data) => data.values.iter().any(|(index, _, _)| *index == 8),
            C::EntityEvent(e) => e.event == 9,
            _ => false,
        })
        .collect()
}

#[test]
#[ignore = "daily"]
fn a_veto_lowers_only_the_eaters_hand_without_completing_the_use() {
    with_policy(false, |game| {
        let eater = listen(game, 12);
        let other = listen(game, 13);
        for (hand, item, spin, flags) in [
            (Hand::Main, "minecraft:apple", 0, 0),
            (Hand::Off, "minecraft:potion", 5, 4),
        ] {
            game.as_guest(12, |g| {
                g.player.as_mut().unwrap().auto_spin_attack_ticks = spin;
                let stack = ItemStack::new(item, 1);
                g.with_hand(hand, |g| {
                    *g.held_mut() = Some(stack.clone());
                    assert!(g.start_using_item());
                });
                g.right = true;
                g.use_duration = 1;
                g.tick_using();
                assert!(g.using.is_none());
                assert_eq!(g.with_hand(hand, |g| g.held().cloned()), Some(stack));
            })
            .unwrap();
            let sent = use_packets(&eater);
            let [C::SetEntityData(data)] = sent.as_slice() else {
                panic!("expected one stop packet, got {sent:?}");
            };
            assert_eq!(data.id, 12);
            assert_eq!(data.values, [(8, serializer::BYTE, Value::Byte(flags))]);
            assert!(use_packets(&other).is_empty());
        }
        game.as_guest(13, |g| {
            *g.held_mut() = Some(ItemStack::new("minecraft:apple", 1));
            assert!(g.start_using_item());
            g.right = true;
            g.use_duration = 1;
            g.tick_using();
            assert!(g.held().is_none());
        })
        .unwrap();
        let sent = use_packets(&other);
        assert!(matches!(sent.as_slice(), [C::EntityEvent(e)] if e.id == 13 && e.event == 9));
        assert!(use_packets(&eater).is_empty());
    });
}

#[test]
#[ignore = "daily"]
fn refusing_a_meal_at_start_clears_the_predicted_use() {
    with_policy(true, |game| {
        let eater = listen(game, 12);
        let other = listen(game, 13);
        game.as_guest(12, |g| {
            *g.held_mut() = Some(ItemStack::new("minecraft:apple", 1));
            assert!(!g.start_using_item());
            assert!(g.using.is_none());
        })
        .unwrap();
        let sent = use_packets(&eater);
        let [C::SetEntityData(data)] = sent.as_slice() else {
            panic!("expected one stop packet, got {sent:?}");
        };
        assert_eq!(data.id, 12);
        assert_eq!(data.values, [(8, serializer::BYTE, Value::Byte(0))]);
        assert!(use_packets(&other).is_empty());
    });
}

#[test]
#[ignore = "daily"]
fn an_instant_veto_corrects_the_offhand_food_and_predicted_cooldown() {
    with_policy(false, |game| {
        let eater = listen(game, 12);
        let other = listen(game, 13);
        game.lan
            .as_mut()
            .unwrap()
            .hub
            .update_guest(12, |guest| {
                guest.food = 9;
                guest.saturation = 2.0;
            })
            .unwrap();
        let mut stack = ItemStack::new("minecraft:apple", 2);
        stack.data_mut().set_other(
            "minecraft:consumable",
            Some(Tag::compound([(
                "consume_seconds",
                Tag::Float(0f32.to_bits()),
            )])),
        );
        stack.data_mut().set_other(
            "minecraft:use_cooldown",
            Some(Tag::compound([
                ("seconds", Tag::Float(3f32.to_bits())),
                ("cooldown_group", Tag::String("probe:meal".into())),
            ])),
        );
        game.as_guest(12, |g| {
            let info = g.items().get(&stack.item).unwrap().clone();
            g.offhand = Some(stack.clone());
            assert!(g.with_hand(Hand::Off, |g| g.start_eating(&info)));
            assert_eq!(g.offhand, Some(stack));
            assert!(!g.cooldowns.is_on_cooldown("probe:meal"));
            assert!(g.using.is_none());
        })
        .unwrap();
        let sent = packets(&eater);
        assert!(sent.iter().any(|p| matches!(p, C::SetPlayerInventory(s)
            if s.slot == 40 && s.item.as_ref().is_some_and(|i| i.count == 2))));
        assert!(sent.iter().any(|p| matches!(p, C::SetHealth(h)
            if h.food == 9 && h.saturation == 2.0)));
        assert!(sent.iter().any(|p| matches!(p, C::Cooldown(c)
            if c.group == "probe:meal" && c.duration == 0)));
        assert!(
            !sent
                .iter()
                .any(|p| matches!(p, C::EntityEvent(e) if e.event == 9))
        );
        assert!(packets(&other).is_empty());
    });
}
