"""Disposable instances only. Provisioning must not touch game data or disclose keys."""
import importlib.util
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import tomllib
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("setup_panel", HERE / "setup-panel.py")
setup = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(setup)


class ProvisionPanel(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.toml = self.root / "server.toml"
        self.template = (HERE / "candidate-server.toml").read_text()
        self.toml.write_text(self.template)
        self.panel = "Panel.Example.org."
        self.offline = "Login.example.org"

    def files(self):
        return {p.name for p in self.root.iterdir()}

    def test_public_panel_and_private_auth_have_independent_keys_and_keep_original_settings(self):
        before = tomllib.loads(self.template)
        before["panel"]["public_url"] = "https://panel.example.org"
        run = subprocess.run(
            [sys.executable, "-IB", str(HERE / "setup-panel.py"), "--instance", str(self.root),
             "--panel-host", self.panel, "--offline-host", self.offline],
            check=True, capture_output=True, text=True,
        )
        self.assertEqual(tomllib.loads(self.toml.read_text()), before)
        proxy = (self.root / "Caddyfile.panel").read_text()
        self.assertEqual(proxy.strip().split(), ["https://panel.example.org", "{",
                                                "reverse_proxy", "127.0.0.1:18133", "}"])
        self.assertEqual((self.root / ".pigeonauth-host").read_text().strip(), "login.example.org")
        self.assertEqual(self.files(), {"server.toml", ".panel-access-key", "Caddyfile.panel",
                                        ".pigeonauth-key", ".pigeonauth-host"})
        keys = set()
        for name in [".pigeonauth-key", ".panel-access-key"]:
            file = self.root / name
            self.assertEqual(stat.S_IMODE(file.stat().st_mode), 0o600)
            key = file.read_text().strip()
            self.assertRegex(key, r"^[a-f0-9]{64}$")
            self.assertNotIn(key, run.stdout + run.stderr + proxy + self.toml.read_text())
            keys.add(key)
        self.assertEqual(len(keys), 2)
        snapshot = {p: p.read_bytes() for p in self.root.iterdir()}
        with self.assertRaises(ValueError):
            setup.prepare(self.root, self.panel, self.offline)
        self.assertEqual(snapshot, {p: p.read_bytes() for p in self.root.iterdir()})

    def test_private_game_and_custom_ipv6_port_are_preserved_without_auth(self):
        self.toml.write_text(self.template.replace("127.0.0.1:18133", "[::1]:19999"))
        setup.prepare(self.root, self.panel)
        self.assertEqual(self.files(), {"server.toml", ".panel-access-key", "Caddyfile.panel"})
        self.assertIn("reverse_proxy [::1]:19999", (self.root / "Caddyfile.panel").read_text())

    def test_reject_invalid_origins_and_unsafe_listeners_without_writing_any_files(self):
        for bad in ["http://a.b", "example.com:443", "p.a/b", "a.b\nstop", "127.0.0.1",
                    "a..b", "a.*", "a.b#c", "user@a.b", "foo", self.offline]:
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                setup.prepare(self.root, bad, self.offline)
        for key, value in [("127.0.0.1:18133", "0.0.0.0:18133"),
                           ("127.0.0.1:18133", "127.0.0.1:0"),
                           ("online_mode = true", "online_mode = false"),
                           ("enabled = false", "enabled = true")]:
            changed = self.template.replace(key, value)
            self.toml.write_text(changed)
            with self.assertRaises(ValueError):
                setup.prepare(self.root, self.panel, self.offline)
            self.assertEqual(self.toml.read_text(), changed)
        self.assertEqual(self.files(), {"server.toml"})

    def test_preexisting_keys_or_broken_symlinks_are_never_replaced(self):
        for name in [".panel-access-key", ".pigeonauth-key", ".pigeonauth-host", "Caddyfile.panel"]:
            file = self.root / name
            file.symlink_to("absent")
            with self.assertRaises(ValueError):
                setup.prepare(self.root, self.panel, self.offline)
            self.assertTrue(file.is_symlink())
            self.assertEqual(self.files(), {"server.toml", name})
            file.unlink()
        self.assertEqual(self.toml.read_text(), self.template)

    def test_link_failure_restores_private_instance(self):
        link = os.link

        def write(src, dest):
            if dest.name == ".pigeonauth-key":
                raise OSError("simulated storage error")
            link(src, dest)

        with patch.object(setup.os, "link", write), self.assertRaises(OSError):
            setup.prepare(self.root, self.panel, self.offline)
        self.assertEqual(self.files(), {"server.toml"})
        self.assertEqual(self.toml.read_text(), self.template)


if __name__ == "__main__":
    unittest.main()
