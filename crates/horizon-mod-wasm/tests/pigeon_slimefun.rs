//! Exercise the packaged server mod without opening a game or starting a listener.
use horizon_core::nbt::{Compound, Tag};
use horizon_mod_package::{manifest::Side, mod_list, selection::LaunchArguments};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf, process::Command};

#[path = "../src/test_stack.rs"]
mod test_stack;

fn main() {
    // The real loader spawns the current executable to compile each uncached module.
    if let Some(code) = horizon_mod_wasm::compile_child(std::env::args_os().skip(1)) {
        std::process::exit(code);
    }
    if std::env::var_os("HORIZON_SLIMEFUN_HMOD").is_none() {
        eprintln!(
            "skipping packaged Slimefun probe (set HORIZON_SLIMEFUN_HMOD and HORIZON_WASM_STD)"
        );
        return;
    }
    // The installed loader resolves the shared std beside the current executable.
    // Relocate only this test harness so no real install or game needs to run.
    const CHILD_ROOT: &str = "HORIZON_SLIMEFUN_TEST_ROOT";
    let Some(root) = std::env::var_os(CHILD_ROOT) else {
        let package = std::env::var_os("HORIZON_SLIMEFUN_HMOD").expect("HORIZON_SLIMEFUN_HMOD");
        let std = std::env::var_os("HORIZON_WASM_STD").expect("HORIZON_WASM_STD");
        let executable = std::env::current_exe().unwrap();
        let root = tempfile::tempdir_in(executable.parent().unwrap()).unwrap();
        let harness = root.path().join(executable.file_name().unwrap());
        fs::hard_link(&executable, &harness).unwrap();
        fs::copy(std, root.path().join("horizon-wasm-std.wasm")).unwrap();
        let mods = root.path().join(mod_list::DIR);
        fs::create_dir(&mods).unwrap();
        fs::copy(package, mods.join("slimefun.hmod")).unwrap();
        fs::write(root.path().join(mod_list::FILE), "mod.slimefun:true\n").unwrap();
        if let Some(native) = std::env::var_os("HORIZON_PURTMARSAREA_HMOD") {
            let natives = root.path().join(mod_list::NATIVE_DIR);
            fs::create_dir(&natives).unwrap();
            fs::copy(native, natives.join("purtmarsarea.hmod")).unwrap();
        }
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
    test_stack::on_guest_stack(|| {
        mod_api::__private::initialize().unwrap();
        let launch =
            LaunchArguments::parse(["--dedicated".to_owned()].into_iter(), &root, &root, None)
                .unwrap();
        assert_eq!(launch.installation_side(), Side::Server);
        let (loaded, reads) = horizon_mod_wasm::load_installed(&launch, &root);
        if std::env::var_os("HORIZON_PURTMARSAREA_HMOD").is_some() {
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
        assert_eq!(loaded.mods.len(), 1);
        assert_eq!(loaded.manifests.len(), 1);
        let manifest = &loaded.manifests[0];
        assert_eq!(manifest.id, "slimefun");
        assert_eq!(manifest.side, Side::Server);
        let info = mod_api::PackageInfo::new(
            manifest.id.clone(),
            manifest.version.clone(),
            mod_api::PackageKind::Code,
            mod_api::Side::Server,
            vec![manifest.id.clone()],
            Vec::new(),
        );
        loaded.initialize(&[info]).expect("guest initialization");
        mod_api::testing::with_mods(loaded.mods.into(), || {
            use mod_api::HookId;
            for (hook, name) in [
                (HookId::PlayerLogin, "player_login"),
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
            let _phase = mod_api::__private::PhaseOwner::scope(mod_api::__private::ModPhase::World);
            let mut host = mod_api::testing::FakeHost::new();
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
            host.transfer_profiles
                .insert((owner, id.clone()), (41, payload.clone()));
            let player = host.join(owner, 1);
            player.persistent_data = Compound::from([(
                "PlayerPersisted".into(),
                Tag::compound([("slimefun:advanced_circuit_board", Tag::Byte(1))]),
            )]);
            let captured = capture(&host, "slimefun").expect("online profile").unwrap();
            let candidate = Compound::from([
                (
                    "PlayerPersisted".into(),
                    Tag::compound([
                        ("slimefun:lumps", Tag::Byte(1)),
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
            assert!(!result.contains_key(&"slimefun:lumps".into()));
            assert!(!result.contains_key(&"unrelated_root".into()));
            let received = stage("slimefun", owner, 1, &captured).unwrap().unwrap();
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
    println!("Slimefun passed installed package, listener and player profile checks");
}
