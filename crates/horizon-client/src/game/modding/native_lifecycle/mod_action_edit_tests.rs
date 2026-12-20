use super::{Game, MOD_EVENT_MAX_PAYLOAD_BYTES, MOD_EVENT_MAX_TOPIC_BYTES};
use crate::game::native_entity_refs::tests::{with_game, with_game_at};
use mod_api::{Flow, Hooks, Host, ModActionEditEvent, ModEntry, ServerHost, ServerTickEvent};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

struct Publisher(Box<dyn Fn(&mut dyn ServerHost) + Send + Sync>);

#[mod_api::__subscriptions]
impl Hooks for Publisher {
    fn server_tick(&self, host: &mut dyn ServerHost, _: &mut ServerTickEvent<'_>) {
        (self.0)(host);
    }
}

fn publisher(publish: impl Fn(&mut dyn ServerHost) + Send + Sync + 'static) -> ModEntry {
    ModEntry::new("publisher", Box::new(Publisher(Box::new(publish))))
}

fn with_action_world(mods: Vec<ModEntry>, run: impl FnOnce(&mut Game<'_>)) {
    mod_platform::testing::with_mods(mods.into(), || {
        with_game(|game| run_when_ready(game, run));
    });
}

fn run_when_ready(game: &mut Game<'_>, run: impl FnOnce(&mut Game<'_>)) {
    let _phase = mod_api::__private::PhaseOwner::scope(mod_api::__private::ModPhase::World);
    assert_eq!(
        game.edit_mod_action("publisher:action", "null", "null"),
        None
    );
    game.native_lifecycle.world_open_ready().unwrap();
    assert_eq!(
        game.edit_mod_action("publisher:action", "null", "null"),
        None
    );
    run(game);
    assert!(
        game.native_lifecycle
            .mod_events
            .0
            .lock()
            .unwrap()
            .is_empty()
    );
}

#[test]
#[ignore = "daily"]
fn edit_mod_action_chains_listeners_and_rejects_cancelled_or_invalid_results() {
    struct First(Arc<Mutex<Vec<String>>>);
    struct Last(Arc<Mutex<Vec<String>>>);

    #[mod_api::__subscriptions]
    impl Hooks for First {
        #[listener(priority = 20)]
        fn mod_action_edit(&self, _: &dyn Host, event: &mut ModActionEditEvent<'_>) -> Flow {
            assert_eq!(event.topic, "publisher:action");
            assert_eq!(event.result_json.as_str(), r#"{"count":1}"#);
            self.0.lock().unwrap().push(event.context_json.to_owned());
            *event.result_json = r#"{"count":2}"#.into();
            if event.context_json == r#""cancel""# {
                Flow::Cancel
            } else {
                Flow::Continue
            }
        }
    }

    #[mod_api::__subscriptions]
    impl Hooks for Last {
        fn mod_action_edit(&self, _: &dyn Host, event: &mut ModActionEditEvent<'_>) -> Flow {
            assert_eq!(event.result_json.as_str(), r#"{"count":2}"#);
            self.0.lock().unwrap().push(event.context_json.to_owned());
            *event.result_json = match event.context_json {
                r#""bad-result""# => "0 trailing".into(),
                r#""large-result""# => format!("\"{}\"", "x".repeat(MOD_EVENT_MAX_PAYLOAD_BYTES)),
                r#""edit""# => r#"{"count":3}"#.into(),
                other => panic!("Unexpected action context {other}"),
            };
            Flow::Continue
        }
    }

    let first = Arc::new(Mutex::new(Vec::new()));
    let last = Arc::new(Mutex::new(Vec::new()));
    with_action_world(
        vec![
            publisher(|host| {
                let propose = r#"{"count":1}"#;
                assert_eq!(
                    host.edit_mod_action("publisher:action", r#""edit""#, propose)
                        .as_deref(),
                    Some(r#"{"count":3}"#),
                );
                for context in [r#""cancel""#, r#""bad-result""#, r#""large-result""#] {
                    assert_eq!(
                        host.edit_mod_action("publisher:action", context, propose),
                        None
                    );
                }
                let long_topic = format!("publisher:{}", "a".repeat(MOD_EVENT_MAX_TOPIC_BYTES));
                let too_large = format!("\"{}\"", "x".repeat(MOD_EVENT_MAX_PAYLOAD_BYTES));
                for (topic, context, proposed) in [
                    ("other:action", "null", propose),
                    ("publisher", "null", propose),
                    ("publisher:UPPERCASE", "null", propose),
                    (long_topic.as_str(), "null", propose),
                    ("publisher:action", "null trailing", propose),
                    ("publisher:action", "null", "broken"),
                    ("publisher:action", too_large.as_str(), propose),
                    ("publisher:action", "null", too_large.as_str()),
                ] {
                    assert_eq!(
                        host.edit_mod_action(topic, context, proposed),
                        None,
                        "{topic}"
                    );
                }
            }),
            ModEntry::new("last", Box::new(Last(last.clone()))),
            ModEntry::new("first", Box::new(First(first.clone()))),
        ],
        |game| game.native_lifecycle_server_tick_start(true),
    );
    assert_eq!(
        *first.lock().unwrap(),
        [
            r#""edit""#,
            r#""cancel""#,
            r#""bad-result""#,
            r#""large-result""#
        ]
    );
    assert_eq!(
        *last.lock().unwrap(),
        [r#""edit""#, r#""bad-result""#, r#""large-result""#]
    );
}

#[test]
#[ignore = "daily"]
fn edit_mod_action_preserves_valid_input_without_listeners() {
    let ran = Arc::new(AtomicBool::new(false));
    let observed = ran.clone();
    with_action_world(
        vec![publisher(move |host| {
            let exact_limit = format!("\"{}\"", "x".repeat(MOD_EVENT_MAX_PAYLOAD_BYTES - 2));
            for proposed in [" { \"value\" : [1, 2] }\n", &exact_limit] {
                assert_eq!(
                    host.edit_mod_action("publisher:expect", "null", proposed)
                        .as_deref(),
                    Some(proposed),
                );
            }
            observed.store(true, Ordering::Relaxed);
        })],
        |game| game.native_lifecycle_server_tick_start(true),
    );
    assert!(ran.load(Ordering::Relaxed));
}

#[test]
#[ignore = "needs HORIZON_TEST_RESOURCES, HORIZON_WASM_FIXTURE and HORIZON_WASM_STD built from this tree"]
fn edit_mod_action_round_trips_between_compiled_wasm_and_native() {
    horizon_guest_stack::run_on_guest_stack(|| {
        horizon_mod_wasm::copy_probe::with_load_budget(wasm_round_trip);
    });
}

fn wasm_round_trip() {
    use horizon_mod_package::manifest::Package;
    use horizon_mod_wasm::{WasmPackage, load};
    use mod_api::{CommandSource, PackageInfo, PackageKind, PermissionLevel, Side};
    use std::path::PathBuf;

    struct NativeEdit;
    #[mod_api::__subscriptions]
    impl Hooks for NativeEdit {
        #[listener(priority = 20)]
        fn mod_action_edit(&self, _: &dyn Host, event: &mut ModActionEditEvent<'_>) -> Flow {
            if matches!(
                event.topic,
                "publisher:wasm_edit" | "wasm_fixture:wasm_edit"
            ) {
                assert_eq!(event.result_json.as_str(), r#""start""#);
                *event.result_json = r#""native""#.into();
            }
            Flow::Continue
        }
    }

    let path = PathBuf::from(std::env::var_os("HORIZON_WASM_FIXTURE").unwrap());
    let manifest = Package::read(&path).unwrap().manifest;
    let info = PackageInfo::new(
        manifest.id.clone(),
        manifest.version.clone(),
        PackageKind::Code,
        Side::Both,
        vec![manifest.id.clone()],
        vec![],
    );
    let loaded = load(
        &std::fs::read(std::env::var_os("HORIZON_WASM_STD").unwrap()).unwrap(),
        vec![WasmPackage {
            manifest,
            module: Package::read_wasm(&path).unwrap(),
        }],
    );
    assert!(loaded.refused.is_empty(), "{:?}", loaded.refused);
    assert_eq!(loaded.mods.len(), 1);
    loaded.initialize(&[info]).unwrap();
    let mut mods = loaded.mods;
    mods.push(ModEntry::new("native_edit", Box::new(NativeEdit)));
    let ran = Arc::new(AtomicBool::new(false));
    let observed = ran.clone();
    mods.push(publisher(move |host| {
        assert_eq!(
            host.edit_mod_action("publisher:wasm_edit", r#""edit""#, r#""start""#)
                .as_deref(),
            Some(r#""native then Wasm ⚡""#),
        );
        assert_eq!(
            host.edit_mod_action("publisher:wasm_edit", r#""cancel""#, r#""start""#),
            None,
        );
        observed.store(true, Ordering::Relaxed);
    }));
    let mods: mod_api::Mods = mods.into();
    mod_platform::testing::with_mods(mods.clone(), || {
        // The shared guest fixture also declares blocks. Build its registry overlay before Game.
        crate::game::api_values::install_parts(&mods).unwrap();
        mod_api::__private::mark_game_thread();
        let base = PathBuf::from(std::env::var_os("HORIZON_TEST_RESOURCES").unwrap());
        let resources = crate::game::mods::content_root(&base, &Default::default()).unwrap();
        with_game_at(resources.prepared().to_owned(), |game| {
            run_when_ready(game, |game| {
                game.native_lifecycle_server_tick_start(true);
                let invocation = game.native_invocation(vec!["wasmeditaction".into()], vec![]);
                let source = CommandSource::Console {
                    permission: PermissionLevel::Owners,
                };
                let mut wasm_reported_success = false;
                game.native_run_mod_command(&source, &invocation, &mut wasm_reported_success);
                assert!(wasm_reported_success);
            });
        });
    });
    assert!(ran.load(Ordering::Relaxed));
}
