"""Local packaging regressions. No Rust toolchain, SDK, game files or network required."""

import json
import subprocess
import sys
import tempfile
import unittest
import zipfile
from argparse import Namespace
from hashlib import sha512
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import pigeonmoe_bundle as bundle


class ServerBundle(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        root = Path(scratch.name)
        self.build = "1" * 40
        self.output = root / "candidate"
        self.sdk = root / "sdk"
        self.sdk.mkdir()
        self.compiler = "release: 1.99.1"
        self.identity = self.sdk / bundle.sdk.IDENTITY
        self.identity.write_text(json.dumps({
            "link_args": ["-Wl,-stack_size,0x9000000"],
            "side": "server", "target": "example-host", "commit": self.build, "rustc": self.compiler,
        }))
        self.args = Namespace(sdk=self.sdk, slimefun=root / "slimefun", purtmarsarea=None,
                              public=False, supervisor=None, prepare=None, pigeonauth=None, pigeonauth_bin=None)
        self.plugin(self.args.slimefun)

    def test_public_tools_reject_either_private_input(self):
        self.args.public = True
        for key in ("pigeonauth", "pigeonauth_bin"):
            with self.subTest(key=key), patch.object(self.args, key, self.sdk):
                with self.assertRaisesRegex(ValueError, "public bundle"):
                    bundle.services(self.args, self.output, self.build)
        self.assertFalse(self.output.exists())

    def test_public_panel_is_private_until_setup_and_contains_no_auth_program_or_keys(self):
        self.args.public = True
        self.args.supervisor = self.args.prepare = Path(sys.executable)
        self.output.mkdir()
        root = Path(__file__).resolve().parents[2]

        def tracked(_, revision, inputs):
            for name in inputs:
                path = root / name
                if path.is_file():
                    yield name, path.read_bytes()
            for name in ("crates/horizon-prepare/src/exporters.rs",
                         "mods/horizon/src/test/java/dev/horizonlab/parity/PrepareWorker.java"):
                yield name, b"fixture"

        with patch.object(bundle.sdk, "tracked_blobs", tracked):
            evidence = bundle.services(self.args, self.output, self.build)
        self.assertNotIn("pigeonauth", evidence)
        self.assertFalse((self.output / "auth").exists())
        self.assertEqual(sorted(p.name for p in (self.output / "instance").iterdir()), ["server.toml"])
        self.assertEqual(evidence["panel"]["mode"], "private")
        self.assertTrue((self.output / "setup-panel.py").is_file())
        self.assertTrue((self.output / "prepare/tools/lab.py").is_file())

    def plugin(self, root, *, native=False, pin=None, embed_defaults=True):
        name = root.name
        (root / "panel-plugins").mkdir(parents=True)
        (root / "panel-plugins" / f"{name}.toml").write_text(f'title = "{name}"')
        manifest = f'id = "{name}"\nversion = "1.0.0"\nside = "server"\n'
        cargo = f'[package]\nname = "{name}"\nversion = "1.0.0"\n'
        files = {"Cargo.lock": b"", "src/lib.rs": b"// test only\n"}
        product = root / "target/horizon-mod"
        product.mkdir(parents=True)
        if not native:
            cargo += f'[package.metadata.horizon]\nsdk = "{pin or self.build}"\n'
            (product / "horizon-wasm-std.wasm").write_bytes(b"\0asm\1\0\0\0std")
            (root / "horizon-mod.toml").write_text(manifest)
            files["mod.wasm"] = b"\0asm\1\0\0\0"
            if name == "slimefun":
                (root / "src").mkdir()
                (root / "src/guide.tsv").write_bytes(b"guide")
                files["mod.wasm"] += b"guide"
            else:
                (root.parent / "scripts").mkdir(exist_ok=True)
                (root.parent / "scripts/migrate_wasm_data.py").write_text("# offline migration")
                files["data/purtmarsarea/config.yml"] = b"Settings: {}"
                files["data/purtmarsarea/starter_recipe.json"] = b'{"recipe":true}'
                if embed_defaults:
                    files["mod.wasm"] += b'Settings: {}{"recipe":true}'
            manifest += f'[wasm]\nsha512 = "{sha512(files["mod.wasm"]).hexdigest()}"\n'
        else:
            manifest += f'[native]\nhorizon = "{self.build}"\n'
            files["data/example.txt"] = b"example"
        files.update({"horizon-mod.toml": manifest.encode(), "Cargo.toml": cargo.encode()})
        hmod = product / f"{name}.hmod"
        with zipfile.ZipFile(hmod, "w") as archive:
            for path, payload in files.items():
                archive.writestr(path, payload)
                if path == "mod.wasm" or (path == "horizon-mod.toml" and not native):
                    continue
                (root / path).parent.mkdir(parents=True, exist_ok=True)
                (root / path).write_bytes(payload)
        if native:
            native = product / "native" / self.build[:12] / "server"
            native.mkdir(parents=True)
            library = native / "test.dylib"
            library.write_bytes(b"native")
            (native / "build.json").write_text(json.dumps({
                "horizon": self.build, "library": library.name,
                "sdk_sha256": bundle.sdk.sha256(self.identity),
                "library_sha256": bundle.sdk.sha256(library), "package_sha256": bundle.sdk.sha256(hmod),
            }))
            return library

    def stage(self, *, ancestor=True):
        calls = []

        def sdk_run(args, **kwargs):
            if args[:2] == ["git", "merge-base"]:
                if not ancestor:
                    raise subprocess.CalledProcessError(1, args)
                return ""
            return self.compiler

        def check_program(args, *, check, env, cwd=None):
            if args[0] == "rustc":
                self.assertIn("link-arg=-Wl,-stack_size,0x9000000", args)
                Path(args[args.index("-o") + 1]).touch()
                return
            self.assertTrue(check)
            self.assertEqual(Path(args[0]).stem, "pigeon_plugins_test")
            self.assertTrue((cwd / "horizon-mods/slimefun.hmod").is_file())
            self.assertEqual((self.output / "runtime/native-mods.json").exists(), args[1] == "--with-area")
            self.assertEqual((cwd / "panel-plugins/purtmarsarea.toml").exists(), args[1] != "--slimefun-only")
            wasm_area = args[1] == "--with-wasm-area"
            self.assertEqual((cwd / "horizon-mods/purtmarsarea.hmod").exists(), wasm_area)
            expected = ["mod.slimefun:true"] + (["mod.purtmarsarea:true"] if wasm_area else [])
            self.assertEqual((cwd / "horizon-mods.txt").read_text().splitlines(), expected)
            calls.append(args[1])

        with (patch.object(bundle.sdk, "check"), patch.object(bundle.sdk, "head", return_value=self.build),
              patch.object(bundle.sdk, "run", side_effect=sdk_run),
              patch.object(bundle.sdk, "extern_args", return_value=[]),
              patch.object(bundle, "runtime"), patch.object(bundle.subprocess, "run", check_program)):
            bundle.build(self.args, self.output)
        return calls, json.loads((self.output / "verification.json").read_text())

    def test_standalone_needs_no_native_source_or_toolchain_artifact(self):
        calls, proof = self.stage()
        self.assertEqual(calls, ["--slimefun-only"])
        self.assertEqual(proof["optional"], [])
        self.assertEqual(proof["installed_package_probe"], {"slimefun_only": "passed"})
        self.assertFalse((self.output / "optional").exists())
        self.assertFalse((self.output / "packages").exists())

    def test_partial_authentication_packaging_is_refused(self):
        self.args.pigeonauth = self.sdk.parent / "auth"
        with self.assertRaisesRegex(ValueError, "--pigeonauth-bin"):
            self.stage()

    def test_services_add_a_private_instance_without_changing_game_plugins(self):
        repo = self.sdk.parent / "auth"
        self.args.pigeonauth = repo
        repo.mkdir()
        programs = []
        for name in ("horizon-server", "horizon-prepare", "pigeon-auth"):
            program = repo / name
            program.write_bytes(b"trusted test binary")
            program.chmod(0o755)
            programs.append(program)
        self.args.supervisor, self.args.prepare, self.args.pigeonauth_bin = programs
        (repo / ".pigeonauth-key").write_text("deliberately not packaged")
        card = "panel-plugins/pigeonauth.toml"

        def inputs(root, commit, paths):
            if root == repo:
                return {"Cargo.toml": b'[package]\nname="pigeon-auth"\nversion="0.1.7"\n',
                        card: b'title = "PigeonAuth"'}.items()
            self.assertEqual(commit, self.build)
            return [(s, b"test") for s in (*paths, "crates/horizon-prepare/src/exporters.rs",
                    "mods/horizon/src/test/java/dev/horizonlab/parity/PrepareWorker.java")
                    if s not in ("crates/horizon-prepare", "mods/horizon/src/test/java", "LICENSES")]

        with patch.object(bundle.sdk, "tracked_blobs", inputs):
            calls, proof = self.stage()
        self.assertEqual(calls, ["--slimefun-only"])
        self.assertEqual(proof["enabled_by_default"], ["slimefun"])
        self.assertEqual(proof["pigeonauth"]["version"], "0.1.7")
        self.assertFalse(proof["pigeonauth"]["configured_by_default"])
        self.assertEqual(proof["panel"]["mode"], "private")
        self.assertTrue((self.output / "instance" / card).is_file())
        self.assertFalse(list(self.output.rglob(".pigeonauth-key")))
        self.assertTrue((self.output / "auth/pigeon-auth").stat().st_mode & 0o100)
        self.assertTrue((self.output / "run-service.sh").stat().st_mode & 0o100)
        self.assertTrue((self.output / "preflight_area.py").is_file())
        self.assertTrue((self.output / "setup-panel.py").stat().st_mode & 0o100)
        self.assertFalse(list(self.output.rglob(".panel-access-key")))
        self.assertIn("instance/server.toml", (self.output / "SHA256SUMS").read_text())

    def test_two_wasm_plugins_share_std_and_leave_slimefun_enabled_by_default(self):
        self.args.purtmarsarea = self.sdk.parent / "purtmarsarea"
        self.plugin(self.args.purtmarsarea, pin="2" * 40)
        calls, proof = self.stage()
        self.assertEqual(calls, ["--with-wasm-area", "--slimefun-only"])
        self.assertEqual(proof["enabled_by_default"], ["slimefun"])
        self.assertEqual(proof["optional"], ["purtmarsarea"])
        self.assertEqual([p["kind"] for p in proof["plugins"]], ["wasm", "wasm"])
        self.assertEqual(proof["installed_package_probe"]["with_purtmarsarea"], "passed")
        self.assertEqual(list(self.output.rglob("horizon-wasm-std.wasm")),
                         [self.output / "runtime/horizon-wasm-std.wasm"])
        overlay = self.output / "optional/purtmarsarea"
        self.assertFalse((overlay / "runtime").exists())
        self.assertFalse((overlay / "instance/horizon-mods.txt").exists())
        self.assertTrue((overlay / "instance/panel-plugins/purtmarsarea.toml").is_file())
        self.assertEqual((overlay / "migrate_wasm_data.py").read_text(), "# offline migration")
        self.assertFalse((overlay / "instance/migrate_wasm_data.py").exists())
        self.assertEqual((overlay / "horizon-mods.txt").read_text(), "mod.purtmarsarea:true\n")
        area = overlay / "instance/horizon-mods/purtmarsarea.hmod"
        self.assertEqual(bundle.sdk.sha256(area), proof["plugins"][1]["sha256"])
        self.assertIn(area.relative_to(self.output).as_posix(), (self.output / "SHA256SUMS").read_text())

    def test_different_wasm_std_is_refused(self):
        self.args.purtmarsarea = self.sdk.parent / "purtmarsarea"
        self.plugin(self.args.purtmarsarea)
        (self.args.purtmarsarea / "target/horizon-mod/horizon-wasm-std.wasm").write_bytes(b"other")
        with self.assertRaisesRegex(ValueError, "share the same"):
            self.stage()

    def test_wasm_area_requires_defaults_in_the_module(self):
        self.args.purtmarsarea = self.sdk.parent / "purtmarsarea"
        self.plugin(self.args.purtmarsarea, embed_defaults=False)
        with self.assertRaisesRegex(ValueError, "embedded purtmarsarea default"):
            self.stage()

    def test_unrelated_area_sdk_is_refused(self):
        self.args.purtmarsarea = self.sdk.parent / "purtmarsarea"
        self.plugin(self.args.purtmarsarea, pin="2" * 40)
        with self.assertRaisesRegex(ValueError, "purtmarsarea SDK baseline"):
            self.stage(ancestor=False)

    def test_native_overlay_moves_outside_both_discovery_roots(self):
        self.args.purtmarsarea = self.sdk.parent / "purtmarsarea"
        self.plugin(self.args.purtmarsarea, native=True)
        calls, proof = self.stage()
        self.assertEqual(calls, ["--with-area", "--slimefun-only"])
        self.assertEqual(proof["enabled_by_default"], ["slimefun"])
        self.assertEqual(proof["optional"], ["purtmarsarea"])
        self.assertFalse((self.output / "runtime/test.dylib").exists())
        self.assertTrue((self.output / "optional/purtmarsarea/runtime/test.dylib").is_file())
        self.assertFalse((self.output / "runtime/horizon-native-mods").exists())

    def test_stale_source_and_resources_are_rejected(self):
        for name in ("src/guide.tsv", "src/lib.rs", "Cargo.lock"):
            src = self.args.slimefun / name
            before = src.read_bytes()
            with self.subTest(name=name), self.assertRaises(ValueError):
                src.write_bytes(b"updated")
                self.stage()
            src.write_bytes(before)

    def test_native_proof_does_not_cover_a_different_library(self):
        self.args.purtmarsarea = self.sdk.parent / "purtmarsarea"
        library = self.plugin(self.args.purtmarsarea, native=True)
        library.write_bytes(b"replaced")
        with self.assertRaisesRegex(ValueError, "one build"):
            self.stage()


if __name__ == "__main__":
    unittest.main()
