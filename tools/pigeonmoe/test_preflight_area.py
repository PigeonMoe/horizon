"""Exercise both service entry points against a stub supervisor. Never run a game."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
import zipfile


@unittest.skipUnless(os.name == "posix", "run-service.sh requires a POSIX shell")
class AreaPreflight(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory(prefix="pigeon area ")
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.instance = self.root / "external instance"
        self.runtime = self.root / "custom runtime"
        self.runtime.mkdir()
        (self.instance / "horizon-mods").mkdir(parents=True)
        (self.instance / "server.toml").write_text('[engine]\npath = "../custom runtime/horizon-engine"\n')
        self.switches = self.instance / "horizon-mods.txt"
        self.switches.write_text("mod.slimefun:true\n mod.purtmarsarea : true \n")
        self.area = self.instance / "horizon-mods/purtmarsarea.hmod"
        self.std = self.runtime / "horizon-wasm-std.wasm"
        self.old = self.instance / "plugins/PurtmarsArea"
        self.new = self.instance / "horizon-mod-data/purtmarsarea"
        (self.root / "runtime").mkdir()
        supervisor = self.root / "runtime/horizon-server"
        supervisor.write_text('#!/bin/sh\necho "supervisor $3"\n')
        supervisor.chmod(0o700)
        for name in ("run-service.sh", "preflight_area.py"):
            shutil.copy2(Path(__file__).with_name(name), self.root / name)
        (self.root / "python3").symlink_to(sys.executable)

    def package(self, *, corrupt=False):
        module = b"\0asm\1\0\0\0test"
        digest = hashlib.sha512(module).hexdigest()
        with zipfile.ZipFile(self.area, "w") as package:
            package.writestr("mod.wasm", module + (b"bad" if corrupt else b""))
            package.writestr("horizon-mod.toml",
                             f'id="purtmarsarea"\nside="server"\n[wasm]\nsha512="{digest}"\n')

    def launch(self, action="preflight", *, refused=None, **env):
        before = set(self.instance.rglob("*"))
        result = subprocess.run(
            ["sh", str(self.root / "run-service.sh"), action],
            env={"PATH": f"{self.root}:/usr/bin:/bin", "HORIZON_SERVER_DIR": str(self.instance), **env},
            check=False, text=True, capture_output=True, timeout=10,
        )
        self.assertEqual(set(self.instance.rglob("*")), before)
        if refused:
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(refused, result.stderr)
            self.assertEqual(result.stdout, "")
        else:
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout.strip(), "supervisor run" if action == "server" else "supervisor preflight")

    def test_disabled_area_needs_no_deployment_or_migration(self):
        self.old.mkdir(parents=True)
        (self.old / "areas.yml").write_text("schema: 3")
        self.switches.write_text("mod.slimefun:true\nmod.purtmarsarea:false\n")
        self.launch()
        self.switches.unlink()
        self.launch("server")

    def test_missing_or_corrupted_wasm_stops_both_entry_points(self):
        self.launch(refused="purtmarsarea.hmod")
        self.launch("server", refused="purtmarsarea.hmod")
        self.package(corrupt=True)
        self.launch(refused="digest mismatch")
        self.package()
        self.launch(refused="horizon-wasm-std.wasm")
        self.std.write_bytes(b"empty")
        self.launch("server", refused="horizon-wasm-std.wasm")
        self.std.write_bytes(b"\0asm\1\0\0\0std")
        self.launch()

    def test_migration_required_before_starting_with_old_claims(self):
        self.package()
        self.std.write_bytes(b"\0asm\1\0\0\0std")
        self.old.mkdir(parents=True)
        (self.old / "areas.yml").write_text("schema: 3")
        self.launch("server", refused="migrate")
        custom = self.instance / "custom"
        self.old.rename(custom)
        self.launch(refused="migrate", PURTMARSAREA_DATA_DIR="custom")
        self.new.mkdir(parents=True)
        areas = self.new / "areas.yml"
        areas.symlink_to(custom / "areas.yml")
        self.launch(refused="symbolic links", PURTMARSAREA_DATA_DIR="custom")
        areas.unlink()
        shutil.copy2(custom / "areas.yml", areas)
        self.launch("server", PURTMARSAREA_DATA_DIR="custom")

    def test_native_deployment_is_distinct_from_duplicate_installation(self):
        native = self.runtime / "native-mods.json"
        native.write_text(json.dumps({"libraries": [{"mod": "purtmarsarea"}]}))
        self.launch()
        self.package()
        self.launch(refused="old native")
        native.write_text(json.dumps({"libraries": [{"mod": "other"}]}))
        self.launch(refused="horizon-wasm-std.wasm")


if __name__ == "__main__":
    unittest.main()
