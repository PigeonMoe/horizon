"""Test only candidate configuration and process wrappers. No engine, real accounts or saves."""

import hashlib
import json
import secrets
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import lab

bundle = Path(sys.argv[1]).resolve(strict=True)
required_version = json.loads((bundle / "prepare/research-lock.json").read_text())["minecraft"]["version"]
template = (
    Path(sys.argv[2] if len(sys.argv) > 2 else bundle / "instance/server.toml")
    .resolve(strict=True)
    .read_text()
)
with tempfile.TemporaryDirectory(prefix="PigeonMoe 认证检查 ") as root:
    root = Path(root).resolve()
    runtime = root / "runtime"
    runtime.mkdir()
    root_config = root / "instance"
    root_config.mkdir()
    (root / "tmp").mkdir()
    # This sentinel cannot be run. Preflight must not execute the engine.
    (runtime / "horizon-engine").write_bytes(b"not an executable")
    p = root_config / "server.toml"
    p.write_text(template)
    env = {
        k: str(root / k)
        for k in (
            "HORIZON_HOME",
            "HORIZON_LAUNCHER_HOME",
            "HORIZON_PROFILE",
            "HORIZON_INSTANCE_ROOT",
            "XDG_DATA_HOME",
            "XDG_CONFIG_HOME",
        )
    }
    env = lab.game_env(
        env,
        PATH="/usr/bin:/bin:/usr/sbin:/sbin",
        HOME=str(root),
        TMPDIR=str(root / "tmp"),
        HORIZON_SERVER_DIR=str(root_config),
    )
    key, access = secrets.token_hex(28), secrets.token_hex(32)

    def digest():
        return sorted(
            (
                f.relative_to(root_config),
                f.lstat().st_mode,
                hashlib.sha256(f.read_bytes()).hexdigest() if f.is_file() else None,
            )
            for f in root_config.rglob("*")
        )

    checks = []

    def check(label, auth=None, https=False, mc=None, reason=None, **overrides):
        before = digest()
        run = subprocess.run(
            [str(bundle / "run-service.sh"), "preflight"],
            cwd=root,
            env={**env, **overrides},
            capture_output=True,
            check=False,
            text=True,
            timeout=15,
        )
        assert run.returncode != 0, label
        assert all(s not in run.stdout + run.stderr for s in (key, access)), label
        assert before == digest(), label
        if reason is not None:
            assert not run.stdout.strip() and reason in run.stderr, (
                label,
                run.returncode,
                run.stderr.replace(key, "***").replace(access, "***")[:135],
            )
        else:
            assert "missing, incompatible or incomplete game resources" in run.stderr, (
                label,
                run.stderr.replace(key, "***").replace(access, "***")[:135],
            )
            facts = json.loads(run.stdout)
            assert all(facts.get(k) is True for k in ("engine_file", "server_config", "panel_enabled")), label
            assert (
                facts["required_minecraft"] == required_version
                and facts["prepared_minecraft"] == mc
                and facts["transfer_enabled"] is False
                and facts["resources_ready"] is False
            ), label
            assert facts["pigeonauth_configured"] == auth and facts["panel_https_proxy"] == https, label
        checks.append(label)

    check("private", False)
    shared = root_config / ".pigeonauth-key"
    shared.write_text(key + "\n")
    shared.chmod(0o644)
    check("insecure mode", reason="must belong to this user")
    shared.chmod(0o600)
    check("missing host", reason="HORIZON_PIGEONAUTH_OFFLINE_HOST")
    env["HORIZON_PIGEONAUTH_OFFLINE_HOST"] = "offline.example.com"
    check("private with auth", True)
    check("non-local auth", reason="loopback", HORIZON_PIGEONAUTH_URL="http://example.com:80")
    secret = root_config / "forwarding.secret"
    secret.write_text("local fixture")
    check("forwarding refused", reason="PigeonAuth requires direct")
    secret.unlink()
    p.write_text(template.replace("online_mode = true", "online_mode = false"))
    check("insecure login mode", reason="online-mode")
    p.write_text(template.replace("enabled = false", "enabled = true"))
    check("transfer refused", reason="PigeonAuth requires direct")
    p.write_text(template.replace('public_url = ""', 'public_url = "http://panel.example.com"'))
    check("plain HTTP", reason="invalid server.toml")
    https = template.replace('public_url = ""', 'public_url = "https://panel.example.com"')
    p.write_text(https)
    check("missing panel key", reason="HORIZON_PANEL_ACCESS_KEY")
    link = root_config / ".panel-access-key"
    other = root / "private"
    other.write_text(access)
    other.chmod(0o600)
    link.symlink_to(other)
    check("symlink refused", reason="regular file")
    link.unlink()
    link.write_text(access + "\n")
    link.chmod(0o400)
    check("HTTPS with auth", True, True)
    check("separate keys required", reason="different keys", HORIZON_PANEL_ACCESS_KEY=key)
    host = root_config / ".pigeonauth-host"
    host.write_text(env.pop("HORIZON_PIGEONAUTH_OFFLINE_HOST") + "\n")
    host.chmod(0o600)
    check("provisioned offline host", True, True)
    p.write_text(https.replace("127.0.0.1:18133", "0.0.0.0:18133"))
    check("public listener refused", reason="invalid server.toml")
    p.write_text(https)
    r = root_config / "resources"
    r.mkdir()
    for version in ["26.3", required_version]:
        (r / "horizon-resources.json").write_text(json.dumps({"minecraft": version}))
        check("incomplete " + version, True, True, version)
    assert not any(
        (root_config / x).exists() for x in ["eula.txt", "pigeonauth.sqlite3", "world", "server.properties"]
    )
    print(
        json.dumps(
            {"checks": checks, "passed": len(checks), "read_only": True, "game_started": False},
            ensure_ascii=False,
        )
    )
