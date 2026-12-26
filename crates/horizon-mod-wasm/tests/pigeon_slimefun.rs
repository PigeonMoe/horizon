//! Exercise either or both packaged server mods without opening a game or starting a listener.
use horizon_core::nbt::{Compound, Tag};
use horizon_mod_package::{manifest::Side, mod_list, selection::LaunchArguments};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf, process::Command};

#[path = "support/bulk_files.rs"]
mod bulk_files;

#[path = "support/purtmarsarea.rs"]
mod purtmarsarea;

#[path = "support/slimefun_player.rs"]
mod slimefun_player;

#[path = "../src/test_stack.rs"]
mod test_stack;

// A trapped guest stops answering hooks. Report the original fault alongside
// the failed observable assertion, including the failing guest call and stack.
struct ProbeLog;
impl log::Log for ProbeLog {
    fn enabled(&self, meta: &log::Metadata<'_>) -> bool {
        meta.level() <= log::Level::Warn
    }
    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            eprintln!("{} {}: {}", record.level(), record.target(), record.args());
        }
    }
    fn flush(&self) {}
}

fn check_commands(host: &mut mod_api::testing::FakeHost) {
    use mod_api::{
        CommandArgument, CommandArgumentValue, CommandInvocation, CommandSource, DimensionKey,
        PermissionLevel,
    };

    let mut registered = Vec::new();
    mod_api::dispatch_register_commands(host, &mut registered);
    for root in ["sf", "slimefun"] {
        for (subcommand, level) in [
            ("guide", 0),
            ("status", 0),
            ("versions", 0),
            ("recipe <item:text>", 0),
            ("storage", 2),
        ] {
            let expected = format!("{root} {subcommand}");
            let levels: Vec<_> = registered
                .iter()
                .filter(|cmd| cmd.usage == expected)
                .map(|cmd| cmd.level)
                .collect();
            assert_eq!(levels, [level], "{expected}");
        }
    }
    let source = CommandSource::Console {
        permission: PermissionLevel::All,
    };
    let mut answers = Vec::new();
    for root in ["unrelated", "sf", "slimefun"] {
        let invocation = CommandInvocation::new(
            vec![root.into(), "status".into()],
            Vec::new(),
            DimensionKey::OVERWORLD,
            [0.0; 3],
        );
        let mut ran = false;
        mod_api::dispatch_run_mod_command(host, &source, &invocation, &mut ran);
        if root == "unrelated" {
            assert!(!ran);
            assert!(host.commands.feedback.is_empty());
        } else {
            assert!(ran, "missing command {root} status");
            assert_eq!(host.commands.feedback.len(), 1);
            let line = host.commands.feedback.pop().unwrap().plain();
            assert!(line.contains("磨石 26") && line.contains("研究 "), "{line}");
            answers.push(line);
        }
    }
    assert_eq!(answers[0], answers[1]);

    // Carry a parsed argument into the guest, then read a multi-line recipe back on the host.
    let recipe = CommandInvocation::new(
        vec!["sf".into(), "recipe".into()],
        vec![CommandArgument::new(
            "item".into(),
            CommandArgumentValue::String("NETHER_GOLD_PAN".into()),
        )],
        DimensionKey::OVERWORLD,
        [0.0; 3],
    );
    let mut ran = false;
    mod_api::dispatch_run_mod_command(host, &source, &recipe, &mut ran);
    assert!(ran);
    let lines: Vec<_> = host
        .commands
        .feedback
        .drain(..)
        .map(|line| line.plain())
        .collect();
    assert_eq!(
        lines,
        [
            "Enhanced Crafting Table | 1 × NETHER_GOLD_PAN | research nether_gold_pan",
            "- | - | -",
            "minecraft:nether_brick | GOLD_PAN | minecraft:nether_brick",
            "minecraft:nether_brick | minecraft:nether_brick | minecraft:nether_brick",
        ]
    );
    println!(
        "Slimefun registered {} commands, answered both status aliases and returned the nether gold pan recipe",
        registered.len()
    );
}

fn main() {
    // The real loader spawns the current executable to compile each uncached module.
    if let Some(code) = horizon_mod_wasm::compile_child(std::env::args_os().skip(1)) {
        std::process::exit(code);
    }
    let slimefun = std::env::var_os("HORIZON_SLIMEFUN_HMOD");
    let area = std::env::var_os("HORIZON_PURTMARSAREA_HMOD");
    if slimefun.is_none() && area.is_none() {
        eprintln!(
            "skipping packaged mod probe (set HORIZON_WASM_STD and HORIZON_SLIMEFUN_HMOD or HORIZON_PURTMARSAREA_HMOD)"
        );
        return;
    }
    // The installed loader resolves the shared std beside the current executable.
    // Relocate only this test harness so no real install or game needs to run.
    const CHILD_ROOT: &str = "HORIZON_SLIMEFUN_TEST_ROOT";
    let Some(root) = std::env::var_os(CHILD_ROOT) else {
        let std = std::env::var_os("HORIZON_WASM_STD").expect("HORIZON_WASM_STD");
        let executable = std::env::current_exe().unwrap();
        let root = tempfile::tempdir_in(executable.parent().unwrap()).unwrap();
        let harness = root.path().join(executable.file_name().unwrap());
        fs::hard_link(&executable, &harness).unwrap();
        fs::copy(std, root.path().join("horizon-wasm-std.wasm")).unwrap();
        let mods = root.path().join(mod_list::DIR);
        fs::create_dir(&mods).unwrap();
        let mut enabled = String::new();
        if let Some(package) = slimefun {
            fs::copy(package, mods.join("slimefun.hmod")).unwrap();
            enabled.push_str("mod.slimefun:true\n");
        }
        if let Some(package) = area {
            let package = PathBuf::from(package);
            let metadata = horizon_mod_package::Package::read(&package).unwrap();
            assert_eq!(metadata.manifest.id, "purtmarsarea");
            if metadata.is_native() {
                // Preserve the existing Slimefun + historical native source package scan.
                assert!(!enabled.is_empty(), "expected a PurtmarsArea WASM package");
                let natives = root.path().join(mod_list::NATIVE_DIR);
                fs::create_dir(&natives).unwrap();
                fs::copy(package, natives.join("purtmarsarea.hmod")).unwrap();
            } else {
                assert!(metadata.manifest.wasm.is_some());
                fs::copy(package, mods.join("purtmarsarea.hmod")).unwrap();
                enabled.push_str("mod.purtmarsarea:true\n");
            }
        }
        fs::write(root.path().join(mod_list::FILE), enabled).unwrap();
        let status = Command::new(harness)
            .env(CHILD_ROOT, root.path())
            .current_dir(root.path())
            .status()
            .unwrap();
        assert!(status.success());
        assert!(root.path().join("roundtrip-ok").is_file());
        return;
    };
    let root = PathBuf::from(root);
    log::set_logger(&ProbeLog).unwrap();
    log::set_max_level(log::LevelFilter::Warn);
    test_stack::on_guest_stack(|| {
        mod_api::__private::initialize().unwrap();
        let launch =
            LaunchArguments::parse(["--dedicated".to_owned()].into_iter(), &root, &root, None)
                .unwrap();
        assert_eq!(launch.installation_side(), Side::Server);
        let (loaded, reads) = horizon_mod_wasm::load_installed(&launch, &root);
        let area_wasm = root.join(mod_list::DIR).join("purtmarsarea.hmod").is_file();
        if area.is_some() && !area_wasm {
            let path = root.join(mod_list::NATIVE_DIR).join("purtmarsarea.hmod");
            let package = reads
                .get(&path)
                .expect("native package scan")
                .expect("valid native package");
            assert!(package.is_native());
            assert_eq!(package.manifest.id, "purtmarsarea");
            assert_eq!(package.manifest.side, Side::Server);
            let native = package.manifest.native.as_ref().unwrap();
            assert_eq!(native.game, horizon_core::version::VERSION_ID);
            if let Ok(build) = std::env::var("HORIZON_EXPECTED_NATIVE_BUILD") {
                assert_eq!(native.horizon, build);
            }
        }
        assert!(loaded.refused.is_empty(), "{:?}", loaded.refused);
        let count = usize::from(slimefun.is_some()) + usize::from(area_wasm);
        assert_eq!(loaded.mods.len(), count);
        assert_eq!(loaded.manifests.len(), count);
        let mut inventory = Vec::new();
        for (id, enabled) in [
            ("slimefun", slimefun.is_some()),
            ("purtmarsarea", area_wasm),
        ] {
            if !enabled {
                continue;
            }
            let manifest = loaded.manifests.iter().find(|m| m.id == id).expect(id);
            assert_eq!(manifest.side, Side::Server);
            assert!(manifest.wasm.is_some());
            inventory.push(mod_api::PackageInfo::new(
                id.to_owned(),
                manifest.version.clone(),
                mod_api::PackageKind::Code,
                mod_api::Side::Server,
                vec![id.to_owned()],
                Vec::new(),
            ));
        }
        loaded.initialize(&inventory).expect("guest initialization");
        mod_api::testing::with_mods(loaded.mods.into(), || {
            use mod_api::HookId;
            let _phase = mod_api::__private::PhaseOwner::scope(mod_api::__private::ModPhase::World);
            // The load freezes one item table. Install both fixtures' materials
            // before either guest can resolve its first item key.
            let mut host = mod_api::testing::FakeHost::new();
            host.registries
                .resolve_items(
                    ["enchanted_book", "white_stained_glass", "ghast_tear"]
                        .into_iter()
                        .chain(slimefun_player::GUIDE_ITEMS.iter().copied())
                        .map(|name| {
                            mod_api::Identifier::parse(&format!("minecraft:{name}")).unwrap()
                        }),
                )
                .unwrap();
            if area_wasm {
                purtmarsarea::check();
            }
            if slimefun.is_none() {
                return;
            }
            for (hook, name) in [
                (HookId::PlayerLogin, "player_login"),
                (HookId::RunModCommand, "run_mod_command"),
                (HookId::RegisterCommands, "register_commands"),
                (
                    HookId::PlayerTransferProfileCapture,
                    "player_transfer_profile_capture",
                ),
                (
                    HookId::PlayerTransferProfileStage,
                    "player_transfer_profile_stage",
                ),
            ] {
                assert!(mod_api::__private::listened(hook), "missing {name}");
            }
            let package = inventory.iter().find(|p| p.id() == "slimefun").unwrap();
            check_commands(&mut host);
            let owner = 0x8c0e7dd0005e48a59d4928afb237bc91_u128;
            let id = mod_api::Identifier::parse("slimefun:profile").unwrap();
            // No player is online. The owner must still answer this request, while
            // the same hook with an unrelated package id must never enter Slimefun.
            let capture = |host: &mod_api::testing::FakeHost, mod_id: &str| {
                let mut reply = None;
                mod_api::dispatch_player_transfer_profile_capture(
                    host,
                    mod_api::__private::PlayerTransferProfileCaptureCall {
                        mod_id,
                        owner,
                        id: &id,
                        schema: 1,
                        reply: &mut reply,
                    },
                );
                reply
            };
            assert!(capture(&host, "unrelated").is_none());
            assert!(
                capture(&host, "slimefun")
                    .expect("offline player refusal")
                    .is_err()
            );
            // SFP1 with no researches, backpacks or optional sections.
            let mut payload = b"SFP1".to_vec();
            payload.extend_from_slice(&owner.to_be_bytes());
            payload.extend_from_slice(&[0; 13]);
            payload.extend_from_slice(&Sha256::digest(&payload));
            // The committed empty baseline must yield to the player's live research.
            // Reuse the same player, inventory and saved research produced by the guest commands.
            let mut host = slimefun_player::check(owner, package.version());
            host.transfer_profiles
                .insert((owner, id.clone()), (41, payload.clone()));
            let player = host.players.get_mut(owner).unwrap();
            let Some(Tag::Compound(earned)) =
                player.persistent_data.get_mut(&"PlayerPersisted".into())
            else {
                panic!("research command did not persist the unlock")
            };
            assert_eq!(earned.get(&"slimefun:lumps".into()), Some(&Tag::Byte(1)));
            earned.insert("slimefun:advanced_circuit_board".into(), Tag::Byte(1));
            let captured = capture(&host, "slimefun").expect("online profile").unwrap();
            // Even if a previous read populated the guest's cache, a fresh
            // export must check this generation again before transferring it.
            let key = (owner, id.clone());
            host.transfer_profiles.get_mut(&key).unwrap().1[20] ^= 1;
            assert!(
                capture(&host, "slimefun")
                    .expect("damaged profile")
                    .is_err(),
                "export accepted damaged data from a cached generation"
            );
            host.transfer_profiles.get_mut(&key).unwrap().1 = payload.clone();
            assert_eq!(
                capture(&host, "slimefun")
                    .expect("repaired profile")
                    .unwrap(),
                captured
            );
            println!("Slimefun refused a damaged generation and retried the repaired capture");
            let candidate = Compound::from([
                (
                    "PlayerPersisted".into(),
                    Tag::compound([
                        ("slimefun:kelp_cookie", Tag::Byte(1)),
                        ("slimefun:other_setting", Tag::Int(4)),
                    ]),
                ),
                ("unrelated_root".into(), Tag::Byte(1)),
            ]);
            let stage = |mod_id: &str, owner, schema, payload: &[u8]| {
                let mut reply = None;
                mod_api::dispatch_player_transfer_profile_stage(
                    &host,
                    mod_api::__private::PlayerTransferProfileStageCall {
                        mod_id,
                        owner,
                        id: &id,
                        schema,
                        payload,
                        candidate: &candidate,
                        reply: &mut reply,
                    },
                );
                reply
            };
            assert!(stage("unrelated", owner, 1, &payload).is_none());
            let result = stage("slimefun", owner, 1, &payload)
                .expect("profile reply")
                .unwrap();
            assert_eq!(
                result.get(&"slimefun:other_setting".into()),
                Some(&Tag::Int(4))
            );
            assert!(!result.contains_key(&"slimefun:kelp_cookie".into()));
            assert!(!result.contains_key(&"unrelated_root".into()));
            let received = stage("slimefun", owner, 1, &captured).unwrap().unwrap();
            assert!(!received.contains_key(&"slimefun:kelp_cookie".into()));
            assert_eq!(received.get(&"slimefun:lumps".into()), Some(&Tag::Byte(1)));
            assert_eq!(
                received.get(&"slimefun:other_setting".into()),
                Some(&Tag::Int(4))
            );
            assert_eq!(
                received.get(&"slimefun:advanced_circuit_board".into()),
                Some(&Tag::Byte(1))
            );
            assert!(stage("slimefun", owner, 2, &payload).unwrap().is_err());
            assert!(stage("slimefun", owner + 1, 1, &payload).unwrap().is_err());
            assert!(stage("slimefun", owner, 1, &payload[..8]).unwrap().is_err());
            payload[20] ^= 1;
            assert!(stage("slimefun", owner, 1, &payload).unwrap().is_err());
        });
    });
    fs::write(root.join("roundtrip-ok"), b"ok").unwrap();
    if slimefun.is_some() {
        println!("Slimefun passed installed package, listener and player profile checks");
    }
}
