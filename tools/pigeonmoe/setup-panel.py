#!/usr/bin/env python3
"""Provision one stopped, private instance. No network calls, EULA or game startup."""

import argparse
import ipaddress
import os
from pathlib import Path
import re
import secrets
import stat
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parent


def hostname(value: str) -> str:
    host = value.removesuffix(".").lower()
    labels = host.split(".")
    if (len(host) > 253 or len(labels) < 2 or labels[-1].isdigit()
            or any(not re.fullmatch(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?", x)
                   for x in labels)):
        raise ValueError("Use a DNS hostname without a scheme, port, path or wildcard")
    return host


def prepare(instance: Path, panel_host: str, offline_host: str | None = None) -> None:
    panel_host = hostname(panel_host)
    if offline_host is not None:
        offline_host = hostname(offline_host)
        if offline_host == panel_host:
            raise ValueError("Use distinct Panel and offline login hostnames")
    path = instance / "server.toml"
    if (not stat.S_ISDIR(instance.lstat().st_mode)
            or not stat.S_ISREG(path.lstat().st_mode)):
        raise ValueError("Expected an instance directory with a regular server.toml")
    original = path.read_bytes()
    source = original.decode("utf-8")
    config = tomllib.loads(source)
    panel = config.get("panel", {})
    if panel.get("public_url") != "" or panel.get("allow_public", False):
        raise ValueError("Expected a private Panel with an empty public_url")
    bind = panel.get("bind", "")
    match = re.fullmatch(r"(127(?:\.[0-9]{1,3}){3}|\[::1\]):([0-9]{1,5})", bind)
    if (not match or not ipaddress.ip_address(match[1].strip("[]")).is_loopback
            or not 1 <= int(match[2]) <= 65535):
        raise ValueError("Panel must have a loopback bind with an explicit nonzero port")
    if offline_host is not None:
        if (config.get("server", {}).get("online_mode") is not True
                or any(config.get(section, {}).get("enabled") for section in ("proxy", "transfer"))
                or os.path.lexists(instance / "forwarding.secret")):
            raise ValueError("PigeonAuth requires direct logins with online_mode enabled")
    # Preserve the operator's TOML including comments. Refuse ambiguous edits, and
    # prove that reparsing the new file changes exactly the desired field.
    origin = "https://" + panel_host
    updated, edits = re.subn(r'(?m)^([ \t]*public_url[ \t]*=[ \t]*)""(?=[ \t]*(?:#|\r?$))',
                             lambda m: m[1] + '"' + origin + '"', source)
    panel["public_url"] = origin
    if edits != 1 or tomllib.loads(updated) != config:
        raise ValueError('Expected one public_url = "" line in the [panel] section')

    items = {
        ".panel-access-key": secrets.token_hex(32),
        "Caddyfile.panel": f"{origin} {{\n\treverse_proxy {bind}\n}}",
    }
    if offline_host is not None:
        items[".pigeonauth-key"] = secrets.token_hex(32)
        items[".pigeonauth-host"] = offline_host
    for name in items:
        if os.path.lexists(instance / name):
            raise ValueError(f"Refusing to replace existing {name}")
    created = []
    try:
        with tempfile.TemporaryDirectory(prefix=".panel-setup-", dir=instance) as tmp:
            staged = Path(tmp)
            for name, content in {**items, "server.toml": updated}.items():
                candidate = staged / name
                with candidate.open("xb") as f:
                    candidate.chmod(0o600)
                    f.write((content if name == "server.toml" else content + "\n").encode())
                    f.flush()
                    os.fsync(f.fileno())
            for name in items:
                published = instance / name
                os.link(staged / name, published)
                created.append(published)
            if not stat.S_ISREG(path.lstat().st_mode) or path.read_bytes() != original:
                raise ValueError("server.toml changed while preparing the Panel")
            (staged / "server.toml").replace(path)
            created.clear()
    finally:
        for file in reversed(created):
            file.unlink(missing_ok=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--panel-host", required=True, help="HTTPS hostname of this Panel")
    parser.add_argument("--offline-host", help="also set up a new PigeonAuth offline login hostname")
    parser.add_argument("--instance", type=Path,
                        default=Path(os.getenv("HORIZON_SERVER_DIR", ROOT / "instance")))
    args = parser.parse_args()
    try:
        prepare(args.instance, args.panel_host, args.offline_host)
    except (OSError, ValueError) as error:
        if isinstance(error, (UnicodeError, tomllib.TOMLDecodeError)):
            parser.error("Invalid server.toml")
        parser.error(str(error))
    print("Created Caddyfile.panel and .panel-access-key in the instance directory.")
    if args.offline_host:
        print("Created an independent .pigeonauth-key and .pigeonauth-host.")
    print("Keep keys private. Check DNS and the local proxy, then run ./run-service.sh preflight.")


if __name__ == "__main__":
    main()
