//! Line-based controller for check_multiplayer.py in a disposable loopback world.
use super::{
    C, Connection, Empty, Instant, S, Stack, acknowledge, command, guide_count, next, play, send,
    text,
};
use horizon_protocol::item::Component;
use std::{io, sync::mpsc, thread, time::Duration};

fn marker(stack: &Stack) -> Option<String> {
    stack.added.iter().find_map(|(_, c)| match c {
        Component::Nbt(tag) => tag.get("PublicBukkitValues").map(text),
        _ => None,
    })
}

fn report_slot(slot: usize, stack: &Option<Stack>) -> bool {
    let guide = guide_count(stack) == 1;
    let Some(stack) = stack else {
        println!("SLOT {slot} 0 empty");
        return false;
    };
    let marker = marker(stack);
    let label = marker
        .as_deref()
        .filter(|id| id.len() <= 64 && id.bytes().all(|x| x.is_ascii_alphanumeric() || x == b'_'))
        .unwrap_or("ordinary");
    println!("SLOT {slot} {} {label}", stack.count);
    guide
}

fn drive(line: &str, window: i32, sequence: i32) -> S {
    let args: Vec<_> = line.split_whitespace().collect();
    let number = |at: usize| args[at].parse::<i32>().unwrap();
    match args[0] {
        "hold" => S::SetCarriedItem(play::SetCarriedItem {
            slot: number(1) as i16,
        }),
        "on" => S::UseItemOn(play::UseItemOn {
            hand: 0,
            pos: [number(1), number(2), number(3)],
            face: 1,
            cursor: [0.5, 1., 0.5],
            inside: false,
            world_border: false,
            sequence,
        }),
        "swap" => S::PlayerAction(play::PlayerAction {
            action: 8,
            pos: [0; 3],
            direction: 0,
            sequence,
        }),
        "use" => S::UseItem(play::UseItem {
            hand: number(1),
            sequence,
            yaw: 0.,
            pitch: 0.,
        }),
        "close" => S::ContainerClose(play::ContainerClose { container: window }),
        _ => panic!("unexpected input for the test client"),
    }
}

/// Keep servicing keep-alives and chunk acknowledgments while the other player acts.
pub(super) fn run(client: &mut Connection) {
    let end = Instant::now() + Duration::from_secs(330);
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in io::stdin().lines() {
            if tx.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let mut loaded = false;
    let mut has_guide = false;
    let mut ready = false;
    let mut sequence = 5;
    let mut window = 0;
    loop {
        match next(client, end) {
            C::Login(p) => assert_eq!(p.spawn.dimension, "minecraft:overworld"),
            C::PlayerPosition(p) => {
                acknowledge(client, &p);
                if !loaded {
                    send(client, S::PlayerLoaded(Empty));
                    loaded = true;
                }
                println!("POS {:?}", p.position);
            }
            C::ChunkBatchFinished(_) => send(
                client,
                S::ChunkBatchReceived(play::ChunkBatchReceived {
                    chunks_per_tick: 4.0,
                }),
            ),
            C::ContainerSetContent(inv) if inv.container == 0 => {
                for (i, stack) in inv.items.iter().enumerate().filter(|(_, s)| s.is_some()) {
                    has_guide |= report_slot(i, stack);
                }
            }
            C::ContainerSetContent(inv) if inv.container == window => {
                let populated = inv
                    .items
                    .iter()
                    .take(inv.items.len().saturating_sub(36))
                    .flatten()
                    .count();
                println!("CONTENT {} {populated}", inv.items.len());
            }
            C::ContainerSetSlot(inv) if inv.container == 0 => {
                has_guide |= report_slot(inv.slot as usize, &inv.item);
            }
            C::SetPlayerInventory(p) => {
                let slot = match p.slot {
                    0..=8 => p.slot + 36,
                    40 => 45,
                    x => x,
                };
                has_guide |= report_slot(slot as usize, &p.item);
            }
            C::OpenScreen(p) => {
                window = p.container;
                let title = text(&p.title);
                assert!(!title.contains("pigeonmoe:life_skills_menu"));
                println!("MENU {}", title.replace(['\r', '\n'], " "));
            }
            C::ContainerClose(_) => window = 0,
            C::SystemChat(p) => println!("CHAT {}", text(&p.content).replace(['\r', '\n'], " ")),
            C::LevelParticles(p) if p.count == 16 && p.dist == [1.2, 0.0, 1.2] => {
                println!("EFFECT {:?}", p.pos)
            }
            C::SetEntityData(p) => {
                for (_, _, value) in p.values {
                    if let horizon_protocol::entity_data::Value::Item(Some(item)) = value
                        && marker(&item).as_deref() == Some("BLANK_RUNE")
                    {
                        println!("RUNE {} {}", p.id, item.count);
                    }
                }
            }
            C::BlockChangedAck(p) => println!("ACK {}", p.sequence),
            C::BlockUpdate(p) => println!("BLOCK {:?} {}", p.pos, p.state),
            _ => (),
        }
        if loaded && has_guide && !ready {
            ready = true;
            println!("READY");
        }
        for line in rx.try_iter() {
            sequence += 1;
            if line == "quit" {
                return;
            }
            if let Some(command_line) = line.strip_prefix("cmd pa ") {
                command(client, &format!("pa {command_line}"));
            } else {
                let packet = drive(&line, window, sequence);
                send(client, packet);
            }
            println!("SENT {sequence} {line}");
        }
    }
}
