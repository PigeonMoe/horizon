"""Offline loopback probe. No profile service or real player database involved."""

import contextlib
import http.client
import json
import re
import secrets
import select
import sqlite3
import subprocess
import sys
import tempfile
from pathlib import Path

EXPECTED_VERSION = "0.1.7"

binary = Path(sys.argv[1]).resolve(strict=True)
key = secrets.token_hex(32)
password = secrets.token_hex(18)
with tempfile.TemporaryDirectory(prefix="hz-auth-check-") as scratch:
    db = Path(scratch) / "test.sqlite3"
    env = {
        "PATH": "/usr/bin:/bin",
        "HOME": scratch,
        "TMPDIR": scratch,
        "PIGEONAUTH_DATABASE": str(db),
        "PIGEONAUTH_BIND": "127.0.0.1:0",
        "HORIZON_PIGEONAUTH_KEY": key,
    }
    argv = [str(binary)]
    if binary.name == "run-service.sh":
        k = Path(scratch) / ".pigeonauth-key"
        k.write_text(key + "\n")
        k.chmod(0o600)
        env.pop("HORIZON_PIGEONAUTH_KEY")
        env["HORIZON_SERVER_DIR"] = scratch
        argv.append("auth")

    @contextlib.contextmanager
    def running():
        child = subprocess.Popen(
            argv,
            cwd=scratch,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            text=True,
        )
        try:
            if not select.select([child.stderr], [], [], 15)[0]:
                raise RuntimeError("sidecar startup timed out")
            match = re.fullmatch(
                rf"PigeonAuth {re.escape(EXPECTED_VERSION)} listening on 127\.0\.0\.1:(\d+)", child.stderr.readline().strip()
            )
            assert match, "sidecar startup or version mismatch"
            port = int(match[1])

            def request(action=None, secret=key, passwd=None, name="LocalFixture"):
                c = http.client.HTTPConnection("127.0.0.1", port, timeout=12)
                try:
                    data = (
                        None
                        if not action
                        else json.dumps(
                            {
                                "name": name,
                                "uuid": "00000000000040000000000000000002",
                                "ip": "127.0.0.1",
                                "action": action,
                                "password": passwd,
                            }
                        )
                    )
                    c.request(
                        "POST" if action else "GET",
                        "/v1/auth" if action else "/v1/status",
                        body=data,
                        headers={"Authorization": "Bearer " + secret, "Content-Type": "application/json"},
                    )
                    r = c.getresponse()
                    b = r.read(1024)
                    assert password.encode() not in b and key.encode() not in b
                    if secret != key:
                        assert r.status == 401
                        return
                    assert r.status == 200, r.status
                    resp = json.loads(b)
                    return resp["status" if action else "version"]
                finally:
                    c.close()

            yield request
        finally:
            if child.poll() is None:
                child.terminate()
            child.wait(timeout=10)
            child.stderr.close()

    with running() as send:
        send(secret="invalid")
        assert send() == EXPECTED_VERSION
        assert send("observe") == "prompt"
        assert send("set", passwd=password) == "ready"
        assert send("set", passwd=password) == "ready"
        assert send("set", passwd=secrets.token_hex(18)) == "denied"
    with running() as send:
        assert send("observe", name="RenamedUser") == "ready"
        assert send("set", passwd=password) == "denied"
        assert send("set", passwd=password, name="RENAMEDuser") == "ready"
    with sqlite3.connect(str(db)) as c:
        assert c.execute("pragma quick_check").fetchone() == ("ok",)
        for table, cols in [
            ("premium", ["uuid", "hash"]),
            ("premium_names", ["name"]),
            ("profile_bindings", ["revision", "name", "uuid", "verified"]),
            ("offline", ["name", "uuid", "hash"]),
        ]:
            assert [r[1] for r in c.execute("PRAGMA table_info(" + table + ")")] == cols
        assert db.stat().st_mode & 0o077 == 0
    assert password.encode() not in db.read_bytes()
    print(f"PigeonAuth {EXPECTED_VERSION} OK: private status, observe, set, retry, reject overwrite, restart, verified rename, SQLite check")
