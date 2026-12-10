use super::*;
use crate::prelude::PlayersHost;
use crate::{
    __private::game,
    EntityRef, Host, PermissionContextKey, PermissionValueKind, Text, WorldEpoch,
    testing::FakeHost,
    wire::{Reader, Writer},
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

const HARVEST: PermissionNode<bool> = PermissionNode::new("garden.harvest");
const LIMIT: PermissionNode<i64> = PermissionNode::new("garden.harvest");
const LABEL: PermissionNode<String> = PermissionNode::new("garden.label");
const MESSAGE: PermissionNode<Text> = PermissionNode::new("garden.message");
const REGION: PermissionContextKey<String> = PermissionContextKey::new("region");
const FLAG: PermissionContextKey<bool> = PermissionContextKey::new("region");
const OWNER: &str = "garden";

fn register(error: StartupError) -> String {
    format!("{error:?}")
}

#[test]
fn types_subjects_declared_contexts_and_current_state() {
    let mut authority = FakeHost::new();
    let level = authority.level.level();
    authority.players.join(7, 3, level);
    let handle = authority.player(7).unwrap();
    let foreign = game::player_ref(EntityRef::new(WorldEpoch::new(2), 3), handle.uuid());
    let mut service = PermissionService::default();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    service
        .open(
            None,
            |_| Ok(()),
            |nodes| {
                nodes
                    .register(OWNER, &HARVEST, [REGION.key()], move |query| {
                        count.fetch_add(1, Ordering::Relaxed);
                        assert_eq!(query.contexts.get(&FLAG), None);
                        Ok(query.player.is_some() && query.contexts.get(&REGION).is_some())
                    })
                    .map_err(register)?;
                nodes
                    .register(OWNER, &LIMIT, [], |query| Ok(query.uuid as i64))
                    .map_err(register)?;
                nodes
                    .register(OWNER, &LABEL, [], |_| Ok("harvest".to_owned()))
                    .map_err(register)?;
                nodes
                    .register(OWNER, &MESSAGE, [], |_| Ok(Text::literal("Harvest")))
                    .map_err(register)
            },
        )
        .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 0);

    let mut contexts = PermissionContexts::default();
    contexts.insert(&REGION, "orchard".into());
    contexts.insert(&FLAG, true);
    let mut wire = Writer::new();
    wire.put(&contexts);
    let bytes = wire.into_bytes();
    let mut reader = Reader::new(&bytes);
    let contexts: PermissionContexts = reader.take().unwrap();
    assert_eq!(contexts.get(&REGION).map(String::as_str), Some("orchard"));
    assert_eq!(contexts.get(&FLAG), Some(&true));

    let online = PermissionTarget::Online(handle);
    let offline = PermissionTarget::Uuid(11);
    assert!(
        service
            .query(&authority, &HARVEST, online, &contexts)
            .unwrap()
    );
    assert!(
        !service
            .query(&authority, &HARVEST, offline, &contexts)
            .unwrap()
    );
    assert!(
        !service
            .query(&authority, &HARVEST, online, &PermissionContexts::default())
            .unwrap()
    );
    assert!(
        service
            .query(&authority, &HARVEST, PermissionTarget::Uuid(7), &contexts)
            .unwrap()
    );
    assert_eq!(
        service
            .query(&authority, &LIMIT, offline, &contexts)
            .unwrap(),
        11
    );
    assert_eq!(
        service
            .query(&authority, &LABEL, online, &contexts)
            .unwrap(),
        "harvest"
    );
    assert_eq!(
        service
            .query(&authority, &MESSAGE, online, &contexts)
            .unwrap(),
        Text::literal("Harvest")
    );

    let wrong_world = service
        .query(
            &authority,
            &HARVEST,
            PermissionTarget::Online(foreign),
            &contexts,
        )
        .unwrap_err();
    assert_eq!(wrong_world.failure, QueryFailure::WrongServerPlayer);
    let case_diff = PermissionNode::<bool>::new("Garden.harvest");
    let unregistered = service
        .query(&authority, &case_diff, online, &contexts)
        .unwrap_err();
    assert_eq!(unregistered.failure, QueryFailure::Unregistered);
    let wildcard = PermissionNode::<bool>::new("garden.*");
    let unregistered = service
        .query(&authority, &wildcard, online, &contexts)
        .unwrap_err();
    assert_eq!(unregistered.failure, QueryFailure::Unregistered);
    let mut malformed = Writer::new();
    malformed.put(&BTreeMap::from([(
        REGION.key(),
        PermissionValue::Bool(true),
    )]));
    let malformed = Reader::new(malformed.bytes()).take().unwrap();
    assert_eq!(
        service
            .query(&authority, &HARVEST, online, &malformed)
            .unwrap_err()
            .failure,
        QueryFailure::InvalidContext(REGION.key()),
    );
    assert_eq!(calls.load(Ordering::Relaxed), 4);
}

struct Respond {
    answer: fn(&PermissionDefinition, &PermissionQuery<'_>) -> Answer,
}

impl PermissionHandler for Respond {
    fn resolve(&self, node: &PermissionDefinition, query: &PermissionQuery<'_>) -> Answer {
        (self.answer)(node, query)
    }
}

#[test]
fn selection_order_and_logical_server_lifetime() {
    let host = FakeHost::new();
    let mut service = PermissionService::default();
    let contexts = PermissionContexts::default();
    let offline = PermissionTarget::Uuid(3);
    assert_eq!(
        service
            .query(&host, &HARVEST, offline, &contexts)
            .unwrap_err()
            .failure,
        QueryFailure::Unavailable,
    );
    let phase = Arc::new(AtomicUsize::new(0));
    let build_phase = phase.clone();
    let chosen = service
        .open(
            Some("garden.policy"),
            |factories| {
                assert_eq!(phase.fetch_add(1, Ordering::Relaxed), 0);
                factories
                    .register(OWNER, "garden.policy", move |registry| {
                        assert_eq!(build_phase.fetch_add(1, Ordering::Relaxed), 2);
                        assert_eq!(registry.definitions().count(), 2);
                        Ok(Box::new(Respond {
                            answer: |node, query| {
                                if node.key().kind == PermissionValueKind::Bool && query.uuid == 3 {
                                    return Ok(PermissionValue::Bool(false));
                                }
                                node.resolve_default(query)
                            },
                        }))
                    })
                    .map_err(register)
            },
            |nodes| {
                assert_eq!(phase.fetch_add(1, Ordering::Relaxed), 1);
                nodes
                    .register(OWNER, &HARVEST, [], |_| Ok(true))
                    .map_err(register)?;
                nodes
                    .register(OWNER, &LIMIT, [], |_| Ok(40))
                    .map_err(register)
            },
        )
        .unwrap();
    assert_eq!(chosen.handler, "garden.policy");
    assert_eq!(chosen.missing, None);
    assert!(!service.query(&host, &HARVEST, offline, &contexts).unwrap());
    assert_eq!(
        service.query(&host, &LIMIT, offline, &contexts).unwrap(),
        40
    );
    assert_eq!(
        service.open(None, |_| panic!("late gather"), |_| panic!("late gather")),
        Err(StartupError::AlreadyOpen),
    );

    service.close();
    assert_eq!(
        service
            .query(&host, &HARVEST, offline, &contexts)
            .unwrap_err()
            .failure,
        QueryFailure::Unavailable,
    );
    let reopened = service
        .open(
            Some("garden.policy"),
            |_| Ok(()),
            |nodes| {
                nodes
                    .register(OWNER, &HARVEST, [], |_| Ok(true))
                    .map_err(register)
            },
        )
        .unwrap();
    assert_eq!(reopened.handler, DEFAULT_HANDLER_ID);
    assert_eq!(reopened.missing.as_deref(), Some("garden.policy"));
    assert!(service.query(&host, &HARVEST, offline, &contexts).unwrap());
    assert_eq!(
        service
            .query(&host, &LIMIT, offline, &contexts)
            .unwrap_err()
            .failure,
        QueryFailure::Unregistered,
    );
}

#[test]
fn rejected_registrations_and_factory_failures_never_publish() {
    let mut service = PermissionService::default();
    let error = service.open(
        None,
        |factories| {
            let _ = factories.register(OWNER, DEFAULT_HANDLER_ID, |_| unreachable!());
            Ok(())
        },
        |_| panic!("gather must stop after duplicate factory"),
    );
    assert!(matches!(error, Err(StartupError::DuplicateFactory { .. })));

    let error = service.open(
        None,
        |_| Ok(()),
        |nodes| {
            nodes
                .register(OWNER, &HARVEST, [], |_| Ok(true))
                .map_err(register)?;
            let _ = nodes.register(OWNER, &HARVEST, [], |_| Ok(false));
            Ok(())
        },
    );
    assert!(
        matches!(error, Err(StartupError::DuplicateNode { first, second, .. }) if first == OWNER && second == OWNER)
    );

    let error = service.open(
        None,
        |_| Ok(()),
        |nodes| {
            let _ = nodes.register(
                OWNER,
                &PermissionNode::<bool>::new("garden..crop"),
                [],
                |_| Ok(true),
            );
            Ok(())
        },
    );
    assert!(matches!(error, Err(StartupError::InvalidNode { .. })));

    let error = service.open(
        Some("garden.policy"),
        |factories| {
            factories
                .register(OWNER, "garden.policy", |_| {
                    Err("invalid policy file".to_owned())
                })
                .map_err(register)
        },
        |nodes| {
            nodes
                .register(OWNER, &HARVEST, [], |_| Ok(true))
                .map_err(register)
        },
    );
    assert!(
        matches!(error, Err(StartupError::Factory { id, reason, .. }) if id == "garden.policy" && reason == "invalid policy file")
    );
    assert_eq!(
        service
            .query(
                &FakeHost::new(),
                &HARVEST,
                PermissionTarget::Uuid(3),
                &PermissionContexts::default()
            )
            .unwrap_err()
            .failure,
        QueryFailure::Unavailable,
    );
}

#[test]
fn handler_failure_and_wrong_type_do_not_reach_a_permissive_default() {
    let mut service = PermissionService::default();
    service
        .open(
            Some("garden.policy"),
            |factories| {
                factories
                    .register(OWNER, "garden.policy", |_| {
                        Ok(Box::new(Respond {
                            answer: |_, query| match query.uuid {
                                1 => Err("policy failed".into()),
                                2 => Ok(PermissionValue::String("wrong type".into())),
                                3 => panic!("trapped"),
                                _ => Ok(PermissionValue::Bool(false)),
                            },
                        }))
                    })
                    .map_err(register)
            },
            |nodes| {
                nodes
                    .register(OWNER, &HARVEST, [], |_| panic!("fallback invoked"))
                    .map_err(register)
            },
        )
        .unwrap();

    let host = FakeHost::new();
    let contexts = PermissionContexts::default();
    let resolve = |uuid| service.query(&host, &HARVEST, PermissionTarget::Uuid(uuid), &contexts);
    let error = resolve(1).unwrap_err();
    assert_eq!(error.node, HARVEST.key());
    assert_eq!(error.handler.as_deref(), Some("garden.policy"));
    assert_eq!(error.failure, QueryFailure::Handler("policy failed".into()));
    assert_eq!(
        resolve(2).unwrap_err().failure,
        QueryFailure::InvalidValue(PermissionValueKind::String)
    );
    assert_eq!(
        resolve(3).unwrap_err().failure,
        QueryFailure::Handler("permission callback panicked".into())
    );
    assert!(!resolve(4).unwrap());
}

#[test]
fn a_caught_recursive_query_also_invalidates_the_enclosing_answer() {
    struct ReentrantHost {
        service: PermissionService,
    }
    impl Host for ReentrantHost {}
    mod_api::impl_host_areas!(ReentrantHost, except(players));
    impl ServerHost for ReentrantHost {}
    mod_api::impl_server_host_areas!(ReentrantHost);
    impl PlayersHost for ReentrantHost {
        fn player(&self, uuid: u128) -> Option<PlayerRef> {
            if uuid == 3 {
                let inner = self
                    .service
                    .query(
                        self,
                        &HARVEST,
                        PermissionTarget::Uuid(4),
                        &PermissionContexts::default(),
                    )
                    .unwrap_err();
                assert_eq!(inner.failure, QueryFailure::Recursive);
            }
            None
        }
    }
    let mut service = PermissionService::default();
    service
        .open(
            None,
            |_| Ok(()),
            |nodes| {
                nodes
                    .register(OWNER, &HARVEST, [], |query| {
                        if query.uuid == 1 {
                            assert_eq!(query.host.player(3), None);
                        }
                        Ok(true)
                    })
                    .map_err(register)
            },
        )
        .unwrap();
    let host = ReentrantHost { service };
    let resolve = |uuid| {
        host.service.query(
            &host,
            &HARVEST,
            PermissionTarget::Uuid(uuid),
            &PermissionContexts::default(),
        )
    };
    assert_eq!(resolve(1).unwrap_err().failure, QueryFailure::Recursive);
    assert!(resolve(2).unwrap());
}
