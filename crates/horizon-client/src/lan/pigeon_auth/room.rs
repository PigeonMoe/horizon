//! A single connection's empty login scene. Nothing is constructed in a
//! server level: there is no Guest, inventory, chunk, mod transport or tick.
use super::{LoginMetadata, Message, RETRY, SUBMIT, TIMEOUT, UNAVAILABLE};
use crate::{
    chunk::LevelShapes,
    lan::{
        data::{CORE_PACK, SyncData},
        hub::game_event::LEVEL_CHUNKS_LOAD_START,
    },
    raw_payloads::{Local, is_engine},
};
use horizon_protocol::{
    connection::Connection,
    packets::{
        Empty, configuration as cfg,
        play::{self, Clientbound as C, Serverbound as S},
    },
    payload_negotiation::{CHANNEL, Control, Manifest, Phase, RegistrationPhase},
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
        payloads: &Local,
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
        // Horizon clients check required channels even in the first, empty
        // scene. Ask before known packs so their Offer precedes the reply.
        let declarations = payloads
            .has_mod_declarations()
            .then_some(&payloads.manifest);
        if declarations.is_some() {
            send_control(c, Control::Query)?;
        }
        send(
            c,
            cfg::Clientbound::SelectKnownPacks(cfg::SelectKnownPacks {
                packs: packs.clone(),
            }),
        )?;
        let cfg::Serverbound::SelectKnownPacks(answer) =
            metadata(c, &mut self.metadata, deadline, declarations)?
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
            metadata(c, &mut self.metadata, deadline, None)?,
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

fn send_control(c: &mut Connection, control: Control) -> Result<(), Message> {
    let packet = cfg::Clientbound::CustomPayload(cfg::CustomPayload {
        channel: CHANNEL.into(),
        data: control.encode().map_err(|_| UNAVAILABLE)?,
    });
    c.send(&packet.try_encode().map_err(|_| UNAVAILABLE)?)
        .map_err(|_| TIMEOUT)
}

// Return only required client declarations actually supported here. No
// optional engine services, server-only declarations or application traffic.
// Manifests are sorted by (phase, id) by ManifestBuilder. The normal handshake
// after admission starts from scratch with both complete manifests.
fn waiting_offer(local: &Manifest, peer: Manifest) -> Result<Control, Message> {
    let mut reply = Manifest::builder();
    for request in peer.entries() {
        if request.optional() || is_engine(request.phase(), request.id()) {
            continue;
        }
        let key = (request.phase(), request.id());
        let Ok(index) = local
            .entries()
            .binary_search_by(|e| (e.phase(), e.id()).cmp(&key))
        else {
            continue;
        };
        let entry = &local.entries()[index];
        if request.version() != entry.version() || request.flow() != entry.flow() {
            continue;
        }
        let phase = match entry.phase() {
            Phase::Configuration => RegistrationPhase::Configuration,
            Phase::Play => RegistrationPhase::Play,
        };
        reply
            .register(
                phase,
                entry.id(),
                entry.flow(),
                entry.version(),
                entry.optional(),
            )
            .map_err(|_| UNAVAILABLE)?;
    }
    Ok(Control::Offer(reply.finish().map_err(|_| UNAVAILABLE)?))
}

// Client information and brand are normally sent only on first configuration.
// No custom requests or gameplay packets cross the admission boundary.
fn metadata(
    c: &mut Connection,
    saved: &mut LoginMetadata,
    deadline: Instant,
    mut declarations: Option<&Manifest>,
) -> Result<cfg::Serverbound, Message> {
    for _ in 0..=16 {
        let (id, bytes) = receive(c, deadline)?;
        // Only the single requested manifest may exceed the metadata limit.
        // Use the control codec alone, never a mod's payload registration.
        let large = bytes.len() > 8192;
        if large
            && (declarations.is_none()
                || id != horizon_protocol::ids::configuration::serverbound::CUSTOM_PAYLOAD)
        {
            return Err(RETRY);
        }
        match cfg::Serverbound::decode_with_payload_codecs(id, &bytes, &Local::empty().codecs)
            .map_err(|_| RETRY)?
        {
            cfg::Serverbound::CustomPayload(p) if p.channel == CHANNEL => {
                let local = declarations.take().ok_or(RETRY)?;
                let Control::Offer(peer) = Control::decode(&p.data).map_err(|_| RETRY)? else {
                    return Err(RETRY);
                };
                send_control(c, waiting_offer(local, peer)?)?;
            }
            _ if large => return Err(RETRY),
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

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_protocol::{
        connection::Pipe,
        payload_negotiation::{Flow, Negotiation},
    };
    use std::time::Duration;

    #[test]
    fn waiting_offer_omits_optional_private_and_incompatible_channels() {
        let mut local = Manifest::builder();
        let mut peer = Manifest::builder();
        for builder in [&mut local, &mut peer] {
            builder
                .register(
                    RegistrationPhase::Common,
                    "test:needed",
                    Flow::ToServer,
                    "1",
                    false,
                )
                .unwrap();
            builder
                .register(
                    RegistrationPhase::Play,
                    "test:optional",
                    Flow::ToServer,
                    "1",
                    true,
                )
                .unwrap();
        }
        local
            .register(
                RegistrationPhase::Play,
                "test:private",
                Flow::ToServer,
                "1",
                true,
            )
            .unwrap();
        let local = local.finish().unwrap();
        let offer = |peer| waiting_offer(&local, peer).unwrap_or_else(|e| panic!("{}", e.1));
        let peer = peer.finish().unwrap();
        let reply = offer(peer.clone());
        let Control::Offer(manifest) = &reply else {
            panic!("expected control offer")
        };
        assert_eq!(manifest.entries().len(), 2);
        assert!(manifest.entries().iter().all(|e| e.id() == "test:needed"));
        let mut client = Negotiation::new(peer);
        client.receive(Control::Query).unwrap();
        client.receive(reply).unwrap();
        client.finish_allowing_silent_peer().unwrap();

        for (id, flow, version) in [
            ("test:missing", Flow::ToServer, "1"),
            ("test:needed", Flow::ToServer, "2"),
            ("test:needed", Flow::ToClient, "1"),
        ] {
            let mut incompatible = Manifest::builder();
            incompatible
                .register(RegistrationPhase::Play, id, flow, version, false)
                .unwrap();
            let peer = incompatible.finish().unwrap();
            let mut client = Negotiation::new(peer.clone());
            client.receive(Control::Query).unwrap();
            assert!(client.receive(offer(peer)).is_err());
        }
    }

    #[test]
    fn only_one_requested_manifest_can_exceed_the_waiting_room_metadata_limit() {
        let mut peer = Manifest::builder();
        for index in 0..1024 {
            peer.register(
                RegistrationPhase::Play,
                &format!("test:option_{index}"),
                Flow::ToServer,
                "long_version_name",
                true,
            )
            .unwrap();
        }
        let data = Control::Offer(peer.finish().unwrap()).encode().unwrap();
        assert!(data.len() > 32_767);
        let packet = cfg::Serverbound::CustomPayload(cfg::CustomPayload {
            channel: CHANNEL.into(),
            data,
        })
        .try_encode_with_payload_codecs(&Local::empty().codecs)
        .unwrap();
        for count in 0..=2 {
            let (client, server) = Pipe::pair();
            let mut client = Connection::local(client);
            let mut server = Connection::local(server);
            if count >= 1 {
                client.send(&packet).unwrap();
            }
            if count == 2 {
                // A second Offer must be rejected even when it fits the
                // ordinary metadata limit. Keep the queued bytes below 64 KiB.
                client
                    .send(
                        &cfg::Serverbound::CustomPayload(cfg::CustomPayload {
                            channel: CHANNEL.into(),
                            data: Control::Offer(Manifest::default()).encode().unwrap(),
                        })
                        .encode(),
                    )
                    .unwrap();
            }
            client
                .send(
                    &cfg::Serverbound::SelectKnownPacks(cfg::SelectKnownPacks { packs: vec![] })
                        .encode(),
                )
                .unwrap();
            let result = metadata(
                &mut server,
                &mut LoginMetadata::default(),
                Instant::now() + Duration::from_secs(3),
                Some(&Manifest::default()),
            );
            if count == 2 {
                assert!(result.is_err());
            } else {
                assert!(matches!(result, Ok(cfg::Serverbound::SelectKnownPacks(_))));
            }
        }
    }
}
