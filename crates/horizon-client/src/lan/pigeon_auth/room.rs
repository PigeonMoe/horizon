//! A single connection's empty login scene. Nothing is constructed in a
//! server level: there is no Guest, inventory, chunk, mod transport or tick.
use super::{LoginMetadata, Message, RETRY, SUBMIT, TIMEOUT, UNAVAILABLE};
use crate::{
    chunk::LevelShapes,
    lan::{
        data::{CORE_PACK, SyncData},
        hub::game_event::LEVEL_CHUNKS_LOAD_START,
    },
};
use horizon_protocol::{
    connection::Connection,
    packets::{
        Empty, configuration as cfg,
        play::{self, Clientbound as C, Serverbound as S},
    },
};
use std::time::Instant;

const PLAYER: i32 = 1;
const LEVEL: &str = "pigeonauth:waiting";
// Outside every legal build height. The loading screen can then finish
// without the client waiting for a terrain section that will never arrive.
const ANCHOR: [f64; 3] = [0.5, 2048.0, 0.5];

#[derive(Default)]
pub(super) struct Room {
    pub(super) metadata: LoginMetadata,
    in_play: bool,
    teleport: i32,
    awaiting_position: bool,
    loaded: bool,
}

impl Room {
    pub(super) fn disconnect(&self, c: &mut Connection, reason: Message) {
        let packet = cfg::Disconnect {
            reason: reason.tag(),
        };
        let body = if self.in_play {
            C::Disconnect(packet).encode()
        } else {
            cfg::Clientbound::Disconnect(packet).encode()
        };
        let _ = c.send(&body);
    }

    pub(super) fn enter(
        &mut self,
        c: &mut Connection,
        sync: &SyncData,
        deadline: Instant,
    ) -> Result<(), Message> {
        let dimension_type = sync
            .id("minecraft:dimension_type", "minecraft:overworld")
            .ok_or(UNAVAILABLE)?;
        let effect = sync
            .id("minecraft:mob_effect", "minecraft:blindness")
            .ok_or(UNAVAILABLE)?;
        let packs = vec![cfg::KnownPack {
            namespace: CORE_PACK.0.into(),
            id: CORE_PACK.1.into(),
            version: CORE_PACK.2.into(),
        }];
        let send = |c: &mut Connection, p: cfg::Clientbound| {
            c.send(&p.try_encode().map_err(|_| UNAVAILABLE)?)
                .map_err(|_| TIMEOUT)
        };
        send(
            c,
            cfg::Clientbound::UpdateEnabledFeatures(cfg::UpdateEnabledFeatures {
                features: sync.features.clone(),
            }),
        )?;
        send(
            c,
            cfg::Clientbound::SelectKnownPacks(cfg::SelectKnownPacks {
                packs: packs.clone(),
            }),
        )?;
        let cfg::Serverbound::SelectKnownPacks(answer) = metadata(c, &mut self.metadata, deadline)?
        else {
            return Err(RETRY);
        };
        // A client needs the registry network ids before it can interpret
        // Login and UpdateMobEffect. Do not start the real mod handshake or
        // send the world's level list, players, recipes, or chunk stream.
        for packet in sync.registry_packets(answer.packs == packs, &LevelShapes::VANILLA) {
            send(c, cfg::Clientbound::RegistryData(packet))?;
        }
        send(c, cfg::Clientbound::UpdateTags(sync.tags.clone()))?;
        send(c, cfg::Clientbound::FinishConfiguration(Empty))?;
        if !matches!(
            metadata(c, &mut self.metadata, deadline)?,
            cfg::Serverbound::FinishConfiguration(_)
        ) {
            return Err(RETRY);
        }
        self.in_play = true;
        for packet in [
            C::Login(play::Login {
                player_id: PLAYER,
                hardcore: false,
                levels: vec![LEVEL.into()],
                max_players: 1,
                chunk_radius: 2,
                simulation_distance: 2,
                reduced_debug_info: true,
                show_death_screen: false,
                limited_crafting: true,
                spawn: play::SpawnInfo {
                    dimension_type,
                    dimension: LEVEL.into(),
                    game_type: 2, // Adventure
                    previous_game_type: None,
                    flat: true,
                    last_death: None,
                    portal_cooldown: 0,
                    sea_level: 63,
                },
                online_mode: true,
                enforces_secure_chat: false,
            }),
            C::PlayerAbilities(play::PlayerAbilities {
                flags: 7, // invulnerable, flying, may fly
                flying_speed: 0.0,
                walking_speed: 0.0,
            }),
            C::ContainerSetContent(play::ContainerSetContent {
                container: 0,
                state: 0,
                items: vec![None; 46],
                carried: None,
            }),
            C::UpdateMobEffect(play::UpdateMobEffect {
                id: PLAYER,
                effect,
                amplifier: 0,
                duration: -1,
                flags: 0,
            }),
            C::SetChunkCacheCenter(play::SetChunkCacheCenter { x: 0, z: 0 }),
        ] {
            c.send(&packet.encode()).map_err(|_| TIMEOUT)?;
        }
        self.anchor(c)?;
        c.send(
            &C::GameEvent(play::GameEvent {
                event: LEVEL_CHUNKS_LOAD_START,
                param: 0.0,
            })
            .encode(),
        )
        .map_err(|_| TIMEOUT)?;
        // Wait for the client to close its level loading screen before opening
        // the form. The same absolute deadline covers both configuration passes.
        while !self.loaded || self.awaiting_position {
            let (id, bytes) = receive(c, deadline)?;
            if self.input(c, id, &bytes, &mut None)?.is_some() {
                return Err(RETRY);
            }
        }
        Ok(())
    }

    fn anchor(&mut self, c: &mut Connection) -> Result<(), Message> {
        self.teleport = self.teleport.checked_add(1).ok_or(RETRY)?;
        self.awaiting_position = true;
        c.send(
            &C::PlayerPosition(play::PlayerPosition {
                teleport: self.teleport,
                position: ANCHOR,
                delta: [0.; 3],
                yaw: 0.,
                pitch: 0.,
                relatives: 0,
            })
            .encode(),
        )
        .map_err(|_| TIMEOUT)
    }

    // No packet in this phase enters the server event queue. In particular
    // inventory, mining, attack and command packets cannot reach a player.
    pub(super) fn input(
        &mut self,
        c: &mut Connection,
        id: i32,
        bytes: &[u8],
        pending_ping: &mut Option<i64>,
    ) -> Result<Option<cfg::CustomClickAction>, Message> {
        match decode(id, bytes)? {
            S::KeepAlive(reply) if *pending_ping == Some(reply.id) => *pending_ping = None,
            S::KeepAlive(_) | S::ConfigurationAcknowledged(_) => return Err(RETRY),
            S::CustomClickAction(click) if click.id == SUBMIT => return Ok(Some(click)),
            S::ClientInformation(info) => self.metadata.info = Some(info),
            S::PlayerLoaded(_) => self.loaded = true,
            S::AcceptTeleportation(p) if p.id == self.teleport && self.awaiting_position => {
                if [p.x, p.y, p.z] != ANCHOR {
                    return Err(RETRY);
                }
                self.awaiting_position = false;
            }
            S::MovePlayerPos(p) if !self.awaiting_position && [p.x, p.y, p.z] != ANCHOR => {
                self.anchor(c)?
            }
            S::MovePlayerPosRot(p) if !self.awaiting_position && [p.x, p.y, p.z] != ANCHOR => {
                self.anchor(c)?
            }
            _ => {}
        }
        Ok(None)
    }

    pub(super) fn leave(&mut self, c: &mut Connection, deadline: Instant) -> Result<(), Message> {
        // The real Login creates a fresh local player with its saved effects.
        // Do not remove blindness from that player, even for a single tick.
        c.send(&C::ClearDialog(Empty).encode())
            .map_err(|_| TIMEOUT)?;
        c.send(&C::StartConfiguration(Empty).encode())
            .map_err(|_| TIMEOUT)?;
        loop {
            let (id, bytes) = receive(c, deadline)?;
            match decode(id, &bytes)? {
                S::ConfigurationAcknowledged(_) => {
                    self.in_play = false;
                    return Ok(());
                }
                S::ClientInformation(info) => self.metadata.info = Some(info),
                _ => {}
            }
        }
    }
}

fn receive(c: &mut Connection, deadline: Instant) -> Result<(i32, Vec<u8>), Message> {
    let left = deadline
        .checked_duration_since(Instant::now())
        .ok_or(TIMEOUT)?;
    c.reader
        .set_deadline(Some(deadline), left)
        .map_err(|_| TIMEOUT)?;
    let packet = c.recv().map_err(|_| TIMEOUT)?;
    if Instant::now() >= deadline {
        return Err(TIMEOUT);
    }
    Ok(packet)
}

fn decode(id: i32, bytes: &[u8]) -> Result<S, Message> {
    if bytes.len() > 8192 {
        return Err(RETRY);
    }
    S::decode(id, bytes).map_err(|_| RETRY)
}

// Client information and brand are normally sent only on first configuration.
// No custom requests or gameplay packets cross the admission boundary.
fn metadata(
    c: &mut Connection,
    saved: &mut LoginMetadata,
    deadline: Instant,
) -> Result<cfg::Serverbound, Message> {
    for _ in 0..=16 {
        let (id, bytes) = receive(c, deadline)?;
        if bytes.len() > 8192 {
            return Err(RETRY);
        }
        match cfg::Serverbound::decode(id, &bytes).map_err(|_| RETRY)? {
            cfg::Serverbound::CustomPayload(p) => {
                if p.channel == "minecraft:brand" {
                    saved.brand = Some((id, bytes));
                }
            }
            cfg::Serverbound::ClientInformation(info) => saved.info = Some(info),
            other => return Ok(other),
        }
    }
    Err(RETRY)
}
