"""Local packaging regressions. No Rust toolchain, SDK, game files or network required."""

from argparse import Namespace
from hashlib import sha512
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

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
                              supervisor=None, prepare=None)
        self.plugin(self.args.slimefun)

    def plugin(self, root):
        name = root.name
        (root / "panel-plugins").mkdir(parents=True)
        (root / "panel-plugins" / f"{name}.toml").write_text(f'title = "{name}"')
        manifest = f'id = "{name}"\nversion = "1.0.0"\nside = "server"\n'
        cargo = f'[package]\nname = "{name}"\nversion = "1.0.0"\n'
        files = {"Cargo.lock": b"", "src/lib.rs": b"// test only\n"}
        product = root / "target/horizon-mod"
        product.mkdir(parents=True)
        if name == "slimefun":
            cargo += f'[package.metadata.horizon]\nsdk = "{self.build}"\n'
            (product / "horizon-wasm-std.wasm").write_bytes(b"std")
            (root / "horizon-mod.toml").write_text(manifest)
            (root / "src").mkdir()
            (root / "src/guide.tsv").write_bytes(b"guide")
            files["mod.wasm"] = b"\0asmguide"
            manifest += f'[wasm]\nsha512 = "{sha512(files["mod.wasm"]).hexdigest()}"\n'
        else:
            manifest += f'[native]\nhorizon = "{self.build}"\n'
            files["data/example.txt"] = b"example"
        files.update({"horizon-mod.toml": manifest.encode(), "Cargo.toml": cargo.encode()})
        hmod = product / f"{name}.hmod"
        with zipfile.ZipFile(hmod, "w") as archive:
            for path, payload in files.items():
                archive.writestr(path, payload)
                if path == "mod.wasm" or (path == "horizon-mod.toml" and name == "slimefun"):
                    continue
                (root / path).parent.mkdir(parents=True, exist_ok=True)
                (root / path).write_bytes(payload)
        if name != "slimefun":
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

    def stage(self):
        calls = []

        def check_program(args, *, check, env, cwd=None):
            if args[0] == "rustc":
                self.assertIn("link-arg=-Wl,-stack_size,0x9000000", args)
                Path(args[args.index("-o") + 1]).touch()
                return
            self.assertTrue(check)
            self.assertEqual(Path(args[0]).stem, "pigeon_plugins_test")
            self.assertTrue((cwd / "horizon-mods/slimefun.hmod").is_file())
            self.assertEqual((self.output / "runtime/native-mods.json").exists(), args[1] == "--with-area")
            self.assertEqual((cwd / "panel-plugins/purtmarsarea.toml").exists(), args[1] == "--with-area")
            calls.append(args[1])

        with (patch.object(bundle.sdk, "check"), patch.object(bundle.sdk, "head", return_value=self.build),
              patch.object(bundle.sdk, "run", return_value=self.compiler),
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

    def test_native_overlay_moves_outside_both_discovery_roots(self):
        self.args.purtmarsarea = self.sdk.parent / "purtmarsarea"
        self.plugin(self.args.purtmarsarea)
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
        library = self.plugin(self.args.purtmarsarea)
        library.write_bytes(b"replaced")
        with self.assertRaisesRegex(ValueError, "one build"):
            self.stage()


if __name__ == "__main__":
    unittest.main()
