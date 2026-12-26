//! `SpreadPlayersCommand.getNumberOfTeams` and `setPlayerPositions` key every
//! `Player` by `getTeam()`: a server's other players count by their team as
//! the player running the command does (#20669).
use super::*;
use crate::game::native_machines::tests::server_game;

#[test]
#[ignore = "daily"]
fn respect_teams_spreads_a_guest_with_its_team() {
    let mut resources = None;
    let mut game = server_game(&mut resources);
    game.build_registries();
    game.set_allow_commands(true);
    let _rx = crate::game::lan::world_spawn_sync_tests::host_for(&mut game);
    game.lan.as_mut().unwrap().hub.guests.update(0, |guest| {
        guest.name = "Guest".into();
        guest.dimension = "minecraft:overworld".into();
    });
    // A dedicated server has no local player. Give the team two real targets.
    let _second_rx = super::team_chat_tests::second_guest(&mut game);
    for command in [
        "forceload add 0 0",
        "fill 0 63 0 15 63 15 stone",
        "team add red",
        "team join red @a",
    ] {
        assert!(game.run_command(command), "{command}");
    }
    game.chat_capture = Some(Vec::new());
    assert!(game.run_command("spreadplayers 8 8 0 2 true @a"));
    let lines = game.chat_capture.take().unwrap();
    let line = lines
        .iter()
        .find(|l| l.translation_key() == Some("commands.spreadplayers.success.teams"))
        .unwrap_or_else(|| panic!("no spreadplayers reply in {lines:?}"));
    // Both guests are on red: one team, one position.
    let reply = line.component();
    assert_eq!(reply["with"][0].as_i64(), Some(1), "{reply}");
    let first = game.target_position(Target::Guest(1)).unwrap();
    let second = game.target_position(Target::Guest(7)).unwrap();
    assert_eq!([first[0], first[2]], [second[0], second[2]]);
    assert!((6.0..11.0).contains(&first[0]) && (6.0..11.0).contains(&first[2]));
}

#[test]
#[ignore = "daily"]
fn a_region_worker_offers_the_spread_destination_to_mods_before_transfer() {
    struct CancelSpread(std::sync::mpsc::Sender<(Option<u128>, String)>);
    #[mod_api::__subscriptions]
    impl mod_api::Hooks for CancelSpread {
        fn spread_players_teleport(
            &self,
            _: &mut dyn mod_api::ServerHost,
            event: &mut mod_api::SpreadPlayersTeleportEvent<'_>,
        ) -> mod_api::Flow {
            self.0
                .send((event.player, event.dimension.to_owned()))
                .unwrap();
            mod_api::Flow::Cancel
        }
    }

    let mut resources = None;
    let mut game = server_game(&mut resources);
    game.build_registries();
    game.set_allow_commands(true);
    let _rx = crate::game::lan::world_spawn_sync_tests::host_for(&mut game);
    game.lan.as_mut().unwrap().hub.guests.update(0, |guest| {
        guest.name = "Guest".into();
        guest.dimension = "minecraft:overworld".into();
    });
    assert!(game.run_command("forceload add 0 0"));
    assert!(game.run_command("fill 0 63 0 15 63 15 stone"));
    game.regions.worker = true;
    let before = game.target_position(Target::Guest(1)).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let mods = vec![mod_api::ModEntry::new(
        "cancel_spread",
        Box::new(CancelSpread(tx)),
    )]
    .into();
    mod_platform::testing::with_mods(mods, || {
        assert!(
            game.run_command(
                "execute in minecraft:the_nether run spreadplayers 8 8 0 2 false Guest"
            )
        );
    });
    assert_eq!(
        rx.try_iter().collect::<Vec<_>>(),
        [(Some(1), "minecraft:the_nether".to_owned())]
    );
    assert_eq!(game.target_position(Target::Guest(1)), Some(before));
    assert_eq!(
        game.target_level(Target::Guest(1)).id(),
        "minecraft:overworld"
    );
}
