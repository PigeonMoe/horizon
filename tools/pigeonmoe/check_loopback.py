#!/usr/bin/env python3
"""Start a disposable 26.4.1 instance on loopback, using the owner's prepared files.
PigeonAuth checks a random test name with the official profile service. No production data.
"""

import argparse
import contextlib
from pathlib import Path
import os
import queue
import secrets
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import tomllib

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import lab

PANEL = "https://panel.example.test"
WORLD = """
[world]
seed = "13938"
level_type = "minecraft:flat"
generator_settings = '{"biome":"minecraft:plains","layers":[{"block":"minecraft:bedrock","height":1},{"block":"minecraft:dirt","height":2},{"block":"minecraft:grass_block","height":1}]}'
generate_structures = false
difficulty = "peaceful"
[backups]
every = "0"
"""


def environment(root):
    # Don't inherit other instance paths, keys, auth endpoints, or launcher settings.
    keep = ("PATH", "LANG", "LC_ALL", "NODE_PATH", "PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH",
            "PLAYWRIGHT_BROWSERS_PATH", "PIGEONAUTH_PROFILE_PROXY", "HTTPS_PROXY", "https_proxy")
    env = {key: os.environ[key] for key in keep if key in os.environ}
    for key in ("HOME", "TMPDIR", "HORIZON_HOME", "HORIZON_LAUNCHER_HOME", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "HORIZON_LAUNCHER_TRASH", "HORIZON_LAUNCHER_CLIPBOARD",
                "HORIZON_LAUNCHER_DESKTOP"):
        (root / key).mkdir()
        env[key] = str(root / key)
    bypass = os.environ.get("NO_PROXY", os.environ.get("no_proxy", ""))
    return lab.game_env(env, HORIZON_NO_UPDATE_CHECK="1", HORIZON_NO_TELEMETRY="1",
                        NO_PROXY="127.0.0.1,localhost,::1," + bypass)


def ports(count):
    with contextlib.ExitStack() as stack:
        sockets = [stack.enter_context(socket.socket()) for _ in range(count)]
        for s in sockets:
            s.bind(("127.0.0.1", 0))
        return [s.getsockname()[1] for s in sockets]


def stage(args, root, game, panel):
    bundle = args.bundle
    instance = root / "instance"
    if "eula=true" not in args.accepted_eula.read_text().splitlines():
        raise ValueError("Supply an existing accepted eula.txt for the test instance")
    if not (args.resources / "horizon-resources.json").is_file():
        raise ValueError("Expected a prepared resources directory")
    # Use only the stock candidate template. Never clone an operator's world or credentials.
    template = (HERE / "candidate-server.toml").read_text()
    if (bundle / "instance/server.toml").read_text() != template:
        raise ValueError("Use an unconfigured distribution")
    for path in ("runtime", "auth"):
        shutil.copytree(bundle / path, root / path)
    for file in ("setup-panel.py", "run-service.sh", "preflight_area.py"):
        shutil.copy2(bundle / file, root / file)
    mods = instance / "horizon-mods"
    cards = instance / "panel-plugins"
    mods.mkdir(parents=True)
    cards.mkdir()
    overlay = bundle / "optional/purtmarsarea"
    selection = []
    for base, name in ((bundle, "slimefun"), (overlay, "purtmarsarea")):
        if args.plugins not in ("both", name):
            continue
        folder = base / "instance"
        selection.append((folder if base == bundle else base) / "horizon-mods.txt")
        shutil.copy2(folder / "horizon-mods" / (name + ".hmod"), mods)
        shutil.copy2(folder / "panel-plugins" / (name + ".toml"), cards)
    shutil.copy2(bundle / "instance/panel-plugins/pigeonauth.toml", cards)
    (instance / "horizon-mods.txt").write_text("".join(path.read_text() for path in selection))
    shutil.copytree(args.resources, instance / "resources")
    shutil.copy2(args.accepted_eula, instance / "eula.txt")
    config = (template.replace("port = 25567", f"port = {game}\nview_distance = 3\nsimulation_distance = 3")
              .replace("whitelist = true", "whitelist = false")
              .replace("127.0.0.1:18133", f"127.0.0.1:{panel}") + WORLD)
    if args.regions:
        config += "\n[regions]\nenabled = true\n"
    settings = tomllib.loads(config)
    if (settings["server"]["bind"] != "127.0.0.1" or settings["server"]["port"] != game
            or settings["panel"]["bind"] != f"127.0.0.1:{panel}"):
        raise ValueError("Expected dedicated loopback ports")
    (instance / "server.toml").write_text(config)
    return instance


@contextlib.contextmanager
def process(root, env, label, argv, ready):
    # Pipe raw logs only to this thread. A child can print a one-use private Panel URL.
    child = subprocess.Popen(argv, cwd=root, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                             stderr=subprocess.STDOUT, start_new_session=True, text=True, errors="replace")
    events = queue.Queue()

    def read():
        for line in child.stdout:
            if ready in line:
                events.put(True)
            if line.startswith("PigeonAuth unavailable "):
                print(line.strip(), flush=True)
        events.put(False)

    reader = threading.Thread(target=read, daemon=True)
    reader.start()
    try:
        if not events.get(timeout=240):
            raise RuntimeError(f"{label} exited before readiness")
        print(f"{label} ready on loopback", flush=True)
        yield
    finally:
        try:
            if child.poll() is None:
                if label == "game":
                    subprocess.run([root / "runtime/horizon-server", "--dir", root / "instance", "stop"],
                                   cwd=root, env=env, capture_output=True, check=True, timeout=60)
                else:
                    child.terminate()
                child.wait(timeout=40)
        finally:
            if child.poll() is None:
                os.killpg(child.pid, signal.SIGTERM)
                try:
                    child.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    os.killpg(child.pid, signal.SIGKILL)
                    child.wait()
            reader.join(timeout=3)
            child.stdin.close()
            child.stdout.close()
        if label == "game" and child.returncode:
            raise RuntimeError("Game did not stop cleanly")


def run(args, root):
    env = environment(root)
    game, panel, tls, auth = ports(4)
    env["PIGEONAUTH_BIND"] = f"127.0.0.1:{auth}"
    instance = stage(args, root, game, panel)

    def execute(command, **opts):
        return subprocess.run(command, env=env, cwd=root, check=True, timeout=180, **opts)

    execute([sys.executable, "-IB", "setup-panel.py", "--panel-host", "panel.example.test",
             "--offline-host", "offline.example.test"])
    name = "PgnQA" + secrets.token_hex(5)
    password = secrets.token_hex(16)
    shared = None
    if args.multiplayer:
        from check_multiplayer import SharedWorld
        shared = SharedWorld()
    accounts = (shared.owner, shared.guest) if shared else ()
    expected = sorted(p.name.lower() for p in accounts) if shared else [name.lower()]
    with contextlib.ExitStack() as proxy:
        if args.caddy:
            config = instance / "server.toml"
            config.write_text(config.read_text().replace(PANEL, f"{PANEL}:{tls}"))
            execute(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-subj",
                     "/CN=panel.example.test", "-days", "1", "-keyout", "key.pem", "-out", "cert.pem"],
                    capture_output=True)
            site = (instance / "Caddyfile.panel").read_text()
            if site != f"{PANEL} {{\n\treverse_proxy 127.0.0.1:{panel}\n}}\n":
                raise RuntimeError("Unexpected proxy configuration")
            (root / "Caddyfile").write_text(
                "{\n\tadmin off\n\tauto_https off\n}\n" +
                site.replace(PANEL + " {", f"{PANEL}:{tls} {{\n\tbind 127.0.0.1\n\ttls cert.pem key.pem")
            )
            proxy.enter_context(process(root, env, "proxy", [args.caddy, "run", "--config", "Caddyfile",
                                                               "--adapter", "caddyfile"], "serving initial configuration"))
        execute(["./run-service.sh", "preflight"])
        for mode in ("register", "rejoin"):
            with (process(root, env, "auth", ["./run-service.sh", "auth"], "listening on"),
                  process(root, env, "game", ["./run-service.sh", "server"], "Done (")):
                if args.caddy and mode == "register":
                    execute(["node", HERE / "check_live_panel.cjs", str(tls), args.plugins])
                if shared:
                    shared.check(args.client, root, env, game, mode)
                else:
                    username = name if mode == "register" else name.lower()
                    execute([args.client, str(game), username, mode, args.plugins], input=password + "\n", text=True)
            with contextlib.closing(sqlite3.connect((instance / "pigeonauth.sqlite3").as_uri() + "?mode=ro",
                                                     uri=True)) as db:
                if [row[0] for row in db.execute("SELECT name FROM offline ORDER BY name")] != expected:
                    raise RuntimeError("Account identities changed")
        passwords = [p.password.encode() for p in accounts] if shared else [password.encode()]
        if any(secret in p.read_bytes() for p in (instance / "logs").glob("*.log") for secret in passwords):
            raise RuntimeError("Unexpected credential in game log")
        print("PASS authentication and world restart, case-insensitive reconnect, accounts", len(expected))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("--bundle", "--client", "--accepted-eula", "--resources"):
        parser.add_argument(arg, type=lambda p: Path(p).resolve(strict=True), required=True)
    parser.add_argument("--caddy", type=lambda p: Path(p).resolve(strict=True),
                        help="also test the HTTPS Panel with Caddy, Chromium and Playwright")
    parser.add_argument("--regions", action="store_true")
    parser.add_argument("--multiplayer", action="store_true",
                        help="check member permissions and an Ancient Altar crossing a claim boundary")
    parser.add_argument("--plugins", default="both", choices=("both", "slimefun", "purtmarsarea"),
                        help="select only these in-game plugins, retaining the standalone login service")
    args = parser.parse_args()
    if args.multiplayer and args.plugins != "both":
        parser.error("--multiplayer needs both server plugins")
    with tempfile.TemporaryDirectory(prefix="pigeon-loopback-") as tmp:
        run(args, Path(tmp).resolve())


if __name__ == "__main__":
    main()
