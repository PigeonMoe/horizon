//! Standalone probe linked against a dedicated server SDK. Never enters game startup.
use horizon_mod_host::{exit_if_compile_child, main_with};
use horizon_mod_package::{
    dependencies, manifest::Side, mod_list, runtime::Runtime, selection::LaunchArguments,
};
use mod_api::{
    __private::{game::Fields, listening_mods},
    HookId,
};
use std::{collections::BTreeMap, env};

#[allow(dead_code)]
#[path = "../../crates/horizon-mod-host/src/native_libraries.rs"]
mod native_libraries;

fn main() {
    horizon_guest_stack::run_main(|| {
        exit_if_compile_child();
        let executable = env::current_exe().unwrap();
        let engine = executable.parent().unwrap();
        let game = env::current_dir().unwrap();
        let launch =
            LaunchArguments::parse(["--dedicated".to_owned()].into_iter(), &game, &game, None)
                .unwrap();
        assert_eq!(launch.installation_side(), Side::Server);
        assert_eq!(
            horizon_mod_host::GAME_BUILD_ID,
            native_libraries::GAME_BUILD_ID
        );
        assert_eq!(
            horizon_mod_host::RUSTC_VERSION,
            native_libraries::RUSTC_VERSION
        );

        let libraries = native_libraries::load(engine).expect("native library validation");
        let (native_area, wasm_area) = match env::args().nth(1).as_deref() {
            Some("--with-area") => (true, false),
            Some("--with-wasm-area") => (false, true),
            Some("--slimefun-only") => (false, false),
            _ => panic!("expected an explicit server configuration"),
        };
        let area = native_area || wasm_area;
        let (native, mut mods) = if native_area {
            assert_eq!(libraries.len(), 1);
            let library = libraries[0];
            assert_eq!(library.built.len(), 1);
            assert_eq!(library.built[0].id, "purtmarsarea");
            assert!((library.installs)().is_empty());
            assert!((library.slots)().is_empty());
            let native = Runtime::load(&executable, library.built).unwrap();
            let manifest = &native.packages()[0].manifest;
            assert_eq!(
                manifest.native.as_ref().unwrap().horizon,
                horizon_mod_host::GAME_BUILD_ID
            );
            let mods = (library.entries)();
            assert_eq!(mods.len(), 1);
            assert_eq!(mods[0].fields().id, "purtmarsarea");
            (native, mods)
        } else {
            assert!(libraries.is_empty());
            (Runtime::load(&executable, &[]).unwrap(), Vec::new())
        };

        mod_api::__private::initialize().unwrap();
        let (mut wasm, _) = horizon_mod_wasm::load_installed(&launch, &game);
        assert!(wasm.refused.is_empty(), "{:?}", wasm.refused);
        let mut ids: Vec<_> = wasm.manifests.iter().map(|m| m.id.as_str()).collect();
        ids.sort_unstable();
        if wasm_area {
            assert_eq!(ids, ["purtmarsarea", "slimefun"]);
        } else {
            assert_eq!(ids, ["slimefun"]);
        }
        assert_eq!(wasm.mods.len(), ids.len());
        mods.append(&mut wasm.mods);
        let manifests: Vec<_> = native
            .packages()
            .iter()
            .map(|package| &package.manifest)
            .chain(&wasm.manifests)
            .collect();
        let overrides = dependencies::Overrides::read(&game.join(mod_list::DIR)).unwrap();
        let order = dependencies::resolve_manifests(&manifests, Side::Server, &overrides).unwrap();
        let mut entries: BTreeMap<_, _> = mods
            .into_iter()
            .map(|entry| (entry.fields().id, entry))
            .collect();
        let mut inventory = Vec::new();
        let mods: Vec<_> = order
            .order
            .iter()
            .map(|&i| {
                let m = manifests[i];
                assert_eq!(m.side, Side::Server);
                inventory.push(mod_api::PackageInfo::new(
                    m.id.clone(),
                    m.version.clone(),
                    mod_api::PackageKind::Code,
                    mod_api::Side::Server,
                    vec![m.id.clone()],
                    Vec::new(),
                ));
                entries.remove(m.id.as_str()).unwrap()
            })
            .collect();
        assert_eq!(mods.len(), if area { 2 } else { 1 });
        mod_api::__private::install(mods.into());
        wasm.initialize(&inventory)
            .expect("WASM plugin initialization");
        for hook in [
            HookId::RegisterCommands,
            HookId::ServerStarted,
            HookId::PlayerLoggedIn,
        ] {
            let mut ids = listening_mods(hook);
            ids.sort_unstable();
            if area {
                assert_eq!(ids, ["purtmarsarea", "slimefun"]);
            } else {
                assert_eq!(ids, ["slimefun"]);
            }
        }
        assert_eq!(
            listening_mods(HookId::PlayerTransferProfileCapture),
            ["slimefun"]
        );
        assert_eq!(
            listening_mods(HookId::PlayerTransferProfileStage),
            ["slimefun"]
        );
        let sf_version = &manifests
            .iter()
            .find(|m| m.id == "slimefun")
            .unwrap()
            .version;
        let dev = sf_version
            .strip_prefix("0.1.0-dev.")
            .and_then(|n| n.parse::<u32>().ok());
        // Older 26.4.1 packages predate the inventory guards. dev.65
        // guarded ordinary clicks; dev.66 widened that guard to all menus.
        let guarded = dev.is_none_or(|n| n >= 65);
        let mut opened = Vec::new();
        if area {
            opened.push("purtmarsarea");
            assert_eq!(listening_mods(HookId::PlayerTeleportPre), ["purtmarsarea"]);
        } else {
            assert!(listening_mods(HookId::PlayerTeleportPre).is_empty());
        }
        if guarded {
            opened.push("slimefun");
            assert_eq!(listening_mods(HookId::CreativeSlot), ["slimefun"]);
            let hook = if dev == Some(65) {
                HookId::ContainerClick
            } else {
                HookId::MenuInputPre
            };
            assert_eq!(listening_mods(hook), ["slimefun"]);
        }
        if dev.is_none_or(|n| n >= 68) {
            assert_eq!(listening_mods(HookId::PlayerItemConsumePre), ["slimefun"]);
        }
        let mut listeners = listening_mods(HookId::ContainerOpened);
        listeners.sort_unstable();
        assert_eq!(listeners, opened);
        for manifest in manifests {
            println!(
                "Verified server plugin {} {}",
                manifest.id, manifest.version
            );
        }
    });
}
