mod api {
    pub struct DamagePlayer {
        pub uuid: u128,
    }
}

#[test]
fn owned_damage_is_vetoed_per_target_and_does_not_affect_unowned_hits() {
    struct Guard;
    #[mod_api::__subscriptions]
    impl Hooks for Guard {
        fn entity_damage_target_pre(
            &self,
            _: &mut dyn LevelRandomHost,
            event: &mut EntityDamageTargetPreEvent<'_>,
        ) -> Flow {
            if event.player.is_some_and(|p| p.uuid == 18) && event.position[0] < 0.0 {
                Flow::Cancel
            } else {
                Flow::Continue
            }
        }
    }
    install(vec![ModEntry::new("guard", Box::new(Guard))].into());
    let owner = generated::mod_api::DamagePlayer { uuid: 18 };
    for (x, player, veto) in [
        (-1.0, Some(&owner), true),
        (0.0, Some(&owner), false),
        (-1.0, None, false),
    ] {
        let mut cancel = false;
        dispatch_entity_damage_target_pre(
            &mut TestLevel,
            "minecraft:overworld",
            "minecraft:cow",
            [x, 64.0, 1.0],
            true,
            player,
            &mut cancel,
        );
        assert_eq!(cancel, veto);
    }
}
