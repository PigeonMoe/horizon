//! Observe the packaged guest's two decisions around a timed use. The game
//! tests cover what the engine does with the second decision.
use super::PlayerHost;
use mod_api::{
    __private::{ModPhase, PhaseOwner, PlayerItemConsumePreCall, built},
    prelude::*,
    *,
};

fn configure(host: &mut PlayerHost, text: &str) {
    let _phase = PhaseOwner::scope(ModPhase::Config);
    dispatch_config_loading(
        HostSide::Server(host),
        &built::ConfigFile {
            mod_id: "slimefun".into(),
            kind: ConfigKind::Server,
            file: "slimefun-server.toml".into(),
            text: text.into(),
        }
        .into(),
    );
}

fn start(host: &mut PlayerHost, stack: &ItemStack, hand: Hand) -> bool {
    let mut duration = 32;
    let mut canceled = false;
    dispatch_living_entity_use_item_start(
        HostSide::Server(host),
        stack,
        None,
        hand,
        &mut duration,
        &mut canceled,
    );
    !canceled && duration > 0
}

fn refused(host: &mut PlayerHost, player: PlayerRef, hand: Hand, stack: &ItemStack) -> bool {
    let mut cancel = false;
    dispatch_player_item_consume_pre(
        host,
        PlayerItemConsumePreCall {
            player,
            hand,
            stack,
            cancel: &mut cancel,
        },
    );
    cancel
}

pub(super) fn check(host: &mut PlayerHost, player: PlayerRef) {
    assert!(mod_api::__private::listened(HookId::PlayerItemConsumePre));
    let owner = player.uuid();
    let previous = host.game.players.acting.replace(owner);
    let saved = host
        .game
        .players
        .get(owner)
        .unwrap()
        .persistent_data
        .clone();
    for (material, id, topic) in [
        ("minecraft:cookie", "KELP_COOKIE", "slimefun:kelp_cookie"),
        ("minecraft:potion", "APPLE_JUICE", "slimefun:juicer"),
    ] {
        configure(
            host,
            &format!("[item-permissions.{id}]\npermission = \"slimefun.test.consume\"\n"),
        );
        let key = host
            .item_key(&Identifier::parse(material).unwrap())
            .unwrap();
        let plain = ItemStack::new(key, 1).unwrap();
        let mut stack = plain.clone();
        stack
            .apply_components(&Compound::from([(
                "minecraft:custom_data".into(),
                Tag::compound([(
                    "PublicBukkitValues",
                    Tag::compound([("slimefun:slimefun_item", Tag::String(id.into()))]),
                )]),
            )]))
            .unwrap();
        let mut earned = saved.clone();
        let Some(Tag::Compound(data)) = earned.get_mut(&"PlayerPersisted".into()) else {
            panic!("missing saved research");
        };
        assert!(data.insert(topic.into(), Tag::Byte(1)).is_none());
        for hand in [Hand::Main, Hand::Off] {
            host.game.players.get_mut(owner).unwrap().persistent_data = earned.clone();
            for (permission, deny) in [
                (Ok(false), true),
                (Err(PermissionError::HandlerFailed), true),
                (Ok(true), false),
            ] {
                host.consume_allowed = Ok(true);
                assert!(start(host, &stack, hand), "{id} {hand:?} start");
                host.consume_allowed = permission;
                assert_eq!(
                    refused(host, player, hand, &stack),
                    deny,
                    "{id} {hand:?} policy {permission:?}"
                );
            }
            assert!(start(host, &stack, hand), "{id} {hand:?} before revocation");
            host.game.players.get_mut(owner).unwrap().persistent_data = saved.clone();
            assert!(
                refused(host, player, hand, &stack),
                "{id} {hand:?} research"
            );
            assert!(!start(host, &stack, hand), "{id} {hand:?} missing research");
            host.consume_allowed = Ok(false);
            assert!(start(host, &plain, hand), "{material} {hand:?} start");
            assert!(!refused(host, player, hand, &plain), "{material} {hand:?}");
        }
        // Changing server rules can revoke use without changing the player's grants.
        host.game.players.get_mut(owner).unwrap().persistent_data = earned;
        host.consume_allowed = Ok(true);
        for rules in [
            format!("[worlds.\"minecraft:overworld\".items]\n{id} = false\n"),
            format!("[item-settings.{id}]\nenabled = false\n"),
            "[player-sync]\nenabled = true\n".into(),
        ] {
            configure(host, "");
            assert!(start(host, &stack, Hand::Off));
            configure(host, &rules);
            assert!(refused(host, player, Hand::Off, &stack), "{id}: {rules}");
            assert_eq!(
                refused(host, player, Hand::Off, &plain),
                rules.starts_with("[player-sync]"),
                "only a pending profile should block the unmarked {material}"
            );
        }
        host.game.players.get_mut(owner).unwrap().persistent_data = saved.clone();
    }
    host.game.players.acting = previous;
    host.consume_allowed = Ok(true);
    configure(host, "");
    println!(
        "Slimefun passed both hands for cookie and juice, revocation, policy failure, research, world and item rules, pending profiles and vanilla controls"
    );
}
