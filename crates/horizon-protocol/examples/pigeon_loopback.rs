//! Local-only check of PigeonAuth's two configuration phases and the actual WASM menus.
//! Run via tools/pigeonmoe/check_loopback.py with a disposable instance. Password via stdin.
use horizon_core::nbt::Tag;
use horizon_protocol::{
    PROTOCOL_VERSION,
    connection::Connection,
    crypto::{
        KeyExchange, OPTION_ENCRYPTION, Peer, SessionInfo, SessionKeys, offline_uuid,
        public_key_from_der,
    },
    item::{Component, Stack},
    login_client::apply_connection_options,
    packets::{
        Empty, configuration as cfg, handshake, login,
        play::{self, Clientbound as C, Serverbound as S},
    },
};
use std::{
    env, io,
    net::{Ipv4Addr, TcpStream},
    time::{Duration, Instant},
};

#[path = "pigeon_loopback/interaction.rs"]
mod interaction;

fn login(port: u16, name: &str) -> Option<Connection> {
    let mut client =
        Connection::from_stream(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap()).unwrap();
    client
        .reader
        .set_read_timeout(Some(Duration::from_secs(25)))
        .unwrap();
    client
        .send(
            &handshake::Serverbound::Intention(handshake::Intention {
                protocol: PROTOCOL_VERSION,
                host: "offline.example.test".into(),
                port,
                intent: handshake::LOGIN,
            })
            .encode(),
        )
        .unwrap();
    client
        .send(
            &login::Serverbound::Hello(login::ServerHello {
                name: name.into(),
                uuid: offline_uuid(name),
            })
            .encode(),
        )
        .unwrap();
    let (id, raw) = client.recv().unwrap();
    let login::Clientbound::Key(hello) = login::Clientbound::decode(id, &raw).unwrap() else {
        panic!("expected a login challenge")
    };
    assert!(!hello.should_authenticate, "expected the offline host");
    let server_key = public_key_from_der(&hello.public_key).unwrap();
    let exchange = KeyExchange::generate().unwrap();
    let shared = exchange.agree(&server_key).unwrap();
    let client_der = exchange.public_key_der();
    let keys = SessionKeys::derive(
        &shared,
        SessionInfo {
            protocol: PROTOCOL_VERSION,
            salt: hello.salt,
            authentication_requested: false,
        },
        Peer {
            name: &hello.server_id,
            key_der: &hello.public_key,
        },
        Peer {
            name,
            key_der: &client_der,
        },
    );
    client
        .send(
            &login::Serverbound::Key(login::ClientKey {
                client_key: client_der.to_vec(),
                signature: keys.integrity_digest(),
            })
            .encode(),
        )
        .unwrap();
    let mut threshold = None;
    let mut encrypted = false;
    loop {
        let (id, raw) = client.recv().unwrap();
        match login::Clientbound::decode(id, &raw).unwrap() {
            login::Clientbound::ApplyOptions(p) => {
                assert_ne!(p.options & OPTION_ENCRYPTION, 0);
                apply_connection_options(
                    &mut client,
                    p.options,
                    None,
                    Some(&keys),
                    &login::Serverbound::OptionsApplied(Empty).encode(),
                )
                .unwrap();
                encrypted = true;
            }
            login::Clientbound::SetupCompression(p) => threshold = Some(p.threshold),
            login::Clientbound::LoginFinished(p) => {
                assert!(encrypted);
                let identity = format!("PigeonAuth:offline:{}", name.to_ascii_lowercase());
                assert_eq!(p.profile.uuid, offline_uuid(&identity));
                assert_eq!(p.profile.name, name);
                apply_connection_options(
                    &mut client,
                    p.options,
                    threshold,
                    None,
                    &login::Serverbound::LoginAcknowledged(Empty).encode(),
                )
                .unwrap();
                return Some(client);
            }
            login::Clientbound::Disconnect(reason) => {
                let reason: serde_json::Value = serde_json::from_str(&reason.reason_json).unwrap();
                assert_eq!(reason["translate"], "pigeonauth.unavailable");
                return None;
            }
            _ => panic!("unexpected login packet {id}"),
        }
    }
}

fn configure(client: &mut Connection) {
    let mut info = cfg::ClientInformation::new(3);
    info.language = "zh_cn".into();
    client
        .send(&cfg::Serverbound::ClientInformation(info).encode())
        .unwrap();
    loop {
        let (id, raw) = client.recv().unwrap();
        let reply = match cfg::Clientbound::decode(id, &raw).unwrap() {
            cfg::Clientbound::KeepAlive(p) => cfg::Serverbound::KeepAlive(p),
            cfg::Clientbound::Ping(p) => cfg::Serverbound::Pong(p),
            cfg::Clientbound::SelectKnownPacks(p) => cfg::Serverbound::SelectKnownPacks(p),
            cfg::Clientbound::FinishConfiguration(_) => {
                client
                    .send(&cfg::Serverbound::FinishConfiguration(Empty).encode())
                    .unwrap();
                return;
            }
            cfg::Clientbound::Disconnect(p) => panic!("configuration refused: {:?}", p.reason),
            _ => continue,
        };
        client.send(&reply.encode()).unwrap();
    }
}

fn send(client: &mut Connection, p: S) {
    client.send(&p.encode()).unwrap();
}

fn next(client: &mut Connection, end: Instant) -> C {
    loop {
        assert!(Instant::now() < end, "timed out waiting for the next phase");
        let (id, raw) = client.recv().unwrap();
        match C::decode(id, &raw).unwrap_or_else(|e| panic!("play packet {id}: {e}")) {
            C::KeepAlive(p) => send(client, S::KeepAlive(p)),
            C::Ping(p) => send(client, S::Pong(p)),
            C::Disconnect(p) => panic!("disconnected: {:?}", p.reason),
            p => return p,
        }
    }
}

fn acknowledge(client: &mut Connection, p: &play::PlayerPosition) {
    let [x, y, z] = p.position;
    send(
        client,
        S::AcceptTeleportation(play::AcceptTeleportation {
            id: p.teleport,
            x,
            y,
            z,
            yaw: p.yaw,
            pitch: p.pitch,
        }),
    );
}

fn text(tag: &Tag) -> String {
    match tag {
        Tag::String(value) => value.to_string_lossy(),
        Tag::List(list) => list.iter().map(text).collect(),
        Tag::Compound(map) => map.values().map(text).collect(),
        _ => String::new(),
    }
}

fn dialog_key(packet: C) -> (String, String) {
    let C::ShowDialog(play::ShowDialog {
        dialog: play::DialogHolder::Direct(form),
    }) = packet
    else {
        panic!("expected a login dialog")
    };
    let title = text(form.get("title").unwrap().get("translate").unwrap());
    let message = text(
        form.get("body")
            .unwrap()
            .get("contents")
            .unwrap()
            .get("translate")
            .unwrap(),
    );
    (title, message)
}

fn response(
    client: &mut Connection,
    end: Instant,
    password: &str,
    current: &str,
    expected: Option<&str>,
) {
    for attempt in 1..=2 {
        submit(client, password);
        let packet = next(client, end);
        if matches!(packet, C::ClearDialog(_)) {
            assert_eq!(expected, None);
            return;
        }
        let (title, message) = dialog_key(packet);
        if message == "pigeonauth.unavailable" && attempt == 1 {
            assert_eq!(title, current);
            println!("Upstream lookup unavailable. Still isolated, resubmitting once");
            continue;
        }
        assert_eq!(Some(message.as_str()), expected);
        assert_eq!(title, "pigeonauth.login");
        return;
    }
    unreachable!()
}

fn submit(client: &mut Connection, password: &str) {
    send(
        client,
        S::CustomClickAction(cfg::CustomClickAction {
            id: "pigeonauth:submit".into(),
            payload: Some(Tag::compound([("password", Tag::String(password.into()))])),
        }),
    );
}

fn command(client: &mut Connection, cmd: &str) {
    send(
        client,
        S::ChatCommand(play::ChatCommand {
            command: cmd.into(),
        }),
    );
}

fn waiting(client: &mut Connection, password: &str, first: bool) {
    let end = Instant::now() + Duration::from_secs(60);
    let C::Login(l) = next(client, end) else {
        panic!("expected waiting room")
    };
    assert_eq!(l.levels, ["pigeonauth:waiting"]);
    assert_eq!(l.spawn.dimension, "pigeonauth:waiting");
    assert_eq!(l.spawn.game_type, 2);
    let C::PlayerAbilities(a) = next(client, end) else {
        panic!("expected abilities")
    };
    assert_eq!((a.flags, a.flying_speed, a.walking_speed), (7, 0.0, 0.0));
    let C::ContainerSetContent(inv) = next(client, end) else {
        panic!("expected inventory")
    };
    assert_eq!((inv.container, inv.items.len()), (0, 46));
    assert!(inv.items.iter().all(Option::is_none) && inv.carried.is_none());
    let C::UpdateMobEffect(effect) = next(client, end) else {
        panic!("expected blindness")
    };
    // minecraft:blindness is 14 in the 26.4.1 registry.
    assert_eq!(
        (effect.id, effect.effect, effect.duration),
        (l.player_id, 14, -1)
    );
    assert!(matches!(next(client, end), C::SetChunkCacheCenter(_)));
    let C::PlayerPosition(p) = next(client, end) else {
        panic!("expected anchor")
    };
    assert_eq!(p.position, [0.5, 2048.0, 0.5]);
    acknowledge(client, &p);
    assert!(matches!(
        next(client, end),
        C::GameEvent(play::GameEvent { event: 13, .. })
    ));
    send(client, S::PlayerLoaded(Empty));
    let (title, message) = dialog_key(next(client, end));
    assert_eq!(
        title,
        if first {
            "pigeonauth.register"
        } else {
            "pigeonauth.login"
        }
    );
    assert_eq!(message, "pigeonauth.password_format");
    command(client, "pa help");
    send(
        client,
        S::PlayerAction(play::PlayerAction {
            action: 0,
            pos: [0, 2047, 0],
            direction: 1,
            sequence: 1,
        }),
    );
    send(client, S::Attack(play::Attack { id: 2 }));
    send(
        client,
        S::MovePlayerPos(play::MovePlayerPos {
            x: 8.0,
            y: 2048.0,
            z: 0.5,
            flags: 0,
        }),
    );
    let C::PlayerPosition(back) = next(client, end) else {
        panic!("expected movement correction")
    };
    assert_eq!(back.position, p.position);
    assert_ne!(back.teleport, p.teleport);
    acknowledge(client, &back);
    println!(
        "PASS isolated room, empty inventory and cursor, blindness, invulnerability, action isolation, movement correction"
    );
    if first {
        response(
            client,
            end,
            password,
            "pigeonauth.register",
            Some("pigeonauth.registered"),
        );
        println!("PASS registration requires a separate login");
    }
    response(
        client,
        end,
        "deliberately-wrong-local-test",
        "pigeonauth.login",
        Some("pigeonauth.wrong_password"),
    );
    response(client, end, password, "pigeonauth.login", None);
    assert!(matches!(next(client, end), C::StartConfiguration(_)));
    send(client, S::ConfigurationAcknowledged(Empty));
    println!("PASS wrong password retained isolation, correct password started reconfiguration");
}

fn guide_count(slot: &Option<Stack>) -> i32 {
    let Some(item) = slot else {
        return 0;
    };
    if item.added.iter().any(|(_,c)| matches!(c, Component::Nbt(tag) if tag.get("PublicBukkitValues").and_then(|v|v.get("slimefun:slimefun_guide_mode")) == Some(&Tag::String("SURVIVAL_MODE".into())))) {
       item.count
    } else {
       0
    }
}

fn world(client: &mut Connection, plugins: &str) {
    let end = Instant::now() + Duration::from_secs(65);
    let mut joined = false;
    let mut loaded = false;
    let mut hotbar = [0; 9];
    let mut opened = None;
    let mut requested = false;
    let mut guide = false;
    let mut inventory = false;
    loop {
        match next(client, end) {
            C::Login(info) => {
                assert_ne!(info.spawn.dimension, "pigeonauth:waiting");
                println!("Entered {}", info.spawn.dimension);
                joined = true;
            }
            C::PlayerPosition(p) => {
                acknowledge(client, &p);
                if !loaded {
                    send(client, S::PlayerLoaded(Empty));
                    loaded = true;
                }
            }
            C::ChunkBatchFinished(_) => send(
                client,
                S::ChunkBatchReceived(play::ChunkBatchReceived {
                    chunks_per_tick: 4.0,
                }),
            ),
            C::ContainerSetContent(inv) if inv.container == 0 => {
                inventory = true;
                if plugins == "purtmarsarea" {
                    assert!(inv.items.iter().all(Option::is_none));
                    assert!(inv.carried.is_none());
                }
                for (count, slot) in hotbar.iter_mut().zip(&inv.items[36..45]) {
                    *count = guide_count(slot);
                }
            }
            C::ContainerSetSlot(inv) if inv.container == 0 && (36..45).contains(&inv.slot) => {
                hotbar[inv.slot as usize - 36] = guide_count(&inv.item);
            }
            C::SetPlayerInventory(p) if (0..9).contains(&p.slot) => {
                hotbar[p.slot as usize] = guide_count(&p.item)
            }
            C::OpenScreen(p) => {
                assert!(requested);
                opened = Some(p.container);
            }
            C::ContainerSetContent(inv) if Some(inv.container) == opened => {
                assert_eq!(inv.items.len(), 54 + 36);
                assert!(inv.items[..54].iter().flatten().count() > 5);
                assert!(inv.carried.is_none());
                assert_eq!(
                    inv.items[54..].iter().map(guide_count).sum::<i32>(),
                    1,
                    "one survival guide in inventory"
                );
                send(
                    client,
                    S::ContainerClose(play::ContainerClose {
                        container: inv.container,
                    }),
                );
                guide = true;
                opened = None;
                println!("PASS joined world, restored inventory, opened populated 54-slot guide");
                if plugins == "slimefun" {
                    return;
                }
                command(client, "pa help");
            }
            C::SystemChat(p) => {
                let msg = text(&p.content);

                if (guide || plugins == "purtmarsarea") && requested && msg.contains("/pa info") {
                    println!("PASS PurtmarsArea help delivered in the world");
                    return;
                }
            }
            _ => (),
        }
        if joined && loaded && inventory && !requested && plugins == "purtmarsarea" {
            println!("PASS joined PurtmarsArea without a Slimefun inventory");
            requested = true;
            command(client, "pa help");
        }
        if joined
            && loaded
            && !requested
            && let Some(slot) = hotbar.iter().position(|count| *count > 0)
        {
            println!("Using physical survival guide in hotbar slot {slot}");
            requested = true;
            send(
                client,
                S::SetCarriedItem(play::SetCarriedItem { slot: slot as i16 }),
            );
            send(
                client,
                S::UseItem(play::UseItem {
                    hand: 0,
                    sequence: 2,
                    yaw: 0.,
                    pitch: 0.,
                }),
            );
        }
    }
}

fn main() {
    let mut args = env::args().skip(1);
    let port = args.next().unwrap().parse::<u16>().unwrap();
    let name = args.next().unwrap();
    let first = match args.next().as_deref() {
        Some("register") => true,
        Some("rejoin") => false,
        _ => panic!("expected register or rejoin"),
    };
    let plugins = args.next().unwrap_or_else(|| "both".into());
    assert!(matches!(
        plugins.as_str(),
        "both" | "slimefun" | "purtmarsarea" | "interaction"
    ));
    let mut password = String::new();
    io::stdin().read_line(&mut password).unwrap();
    let password = password.trim_end();
    assert!((10..=64).contains(&password.len()));
    let mut client = login(port, &name)
        .or_else(|| {
            println!("Upstream lookup unavailable before admission, reconnecting once");
            login(port, &name)
        })
        .expect("official name lookup unavailable twice");
    configure(&mut client);
    waiting(&mut client, password, first);
    configure(&mut client);
    if plugins == "interaction" {
        interaction::run(&mut client);
    } else {
        world(&mut client, &plugins);
    }
}
