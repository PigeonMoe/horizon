"""Read-only checks for a PurtmarsArea WASM deployment, before the supervisor starts."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import tomllib
import zipfile


WASM = b"\0asm\1\0\0\0"


def check_package(path: Path, native: bool) -> bool:
    if native and not path.exists():
        return False
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"expected a regular server package at {path}")
    with zipfile.ZipFile(path) as files:
        names = files.namelist()
        if len(set(names)) != len(names):
            raise ValueError(f"duplicate entries in {path}")
        manifest = tomllib.loads(files.read("horizon-mod.toml").decode())
        if manifest.get("id") != "purtmarsarea" or manifest.get("side") != "server":
            raise ValueError(f"unexpected server plugin in {path}")
        if "native" in manifest and "wasm" not in manifest and native:
            return False
        if native:
            raise ValueError("remove the old native PurtmarsArea installation before enabling the WASM package")
        if "wasm" not in manifest or "native" in manifest:
            raise ValueError(f"expected a WASM package at {path}")
        with files.open("mod.wasm") as module:
            header = module.read(len(WASM))
            digest = hashlib.sha512(header)
            for chunk in iter(lambda: module.read(1 << 20), b""):
                digest.update(chunk)
            if header != WASM or digest.hexdigest() != manifest["wasm"]["sha512"]:
                raise ValueError(f"invalid mod.wasm or digest mismatch in {path}")
    return True


def check(instance: Path) -> None:
    if not instance.is_dir():
        raise ValueError(f"expected a server instance directory at {instance}")
    switches = instance / "horizon-mods.txt"
    if not switches.exists():
        return
    # ModList::parse collects each enabled id independently of the other lines.
    if not any(k.strip() == "mod.purtmarsarea" and v.strip() == "true"
               for k, _, v in (line.partition(":") for line in switches.read_text().splitlines())):
        return
    server = instance / "server.toml"
    settings = tomllib.loads(server.read_text()) if server.exists() else {}
    engine = settings.get("engine", {}).get("path")
    # Bundles keep the engine beside the supervisor. A server.toml override is
    # relative to the instance, even when HORIZON_SERVER_DIR points elsewhere.
    runtime = Path(__file__).resolve().parent / "runtime"
    if engine:
        runtime = (instance / engine).resolve().parent
    elif not (runtime / "horizon-server").is_file():
        runtime = instance.parent / "runtime"
    record = runtime / "native-mods.json"
    libraries = json.loads(record.read_text())["libraries"] if record.exists() else []
    native = any(lib.get("mod") == "purtmarsarea" for lib in libraries)
    if not check_package(instance / "horizon-mods/purtmarsarea.hmod", native):
        return
    std = runtime / "horizon-wasm-std.wasm"
    if not std.is_file():
        raise ValueError(f"missing {std}")
    with std.open("rb") as library:
        if library.read(len(WASM)) != WASM or not library.read(1):
            raise ValueError(f"invalid {std}")

    old = instance / os.environ.get("PURTMARSAREA_DATA_DIR", "plugins/PurtmarsArea")
    data = instance / "horizon-mod-data/purtmarsarea"
    areas = data / "areas.yml"
    if any(p.is_symlink() for p in (data.parent, data, areas)):
        raise ValueError(f"the WASM data path cannot contain symbolic links: {areas}")
    if areas.exists():
        if not areas.is_file() or not 0 < areas.stat().st_size <= (64 << 20):
            raise ValueError(f"expected a non-empty areas.yml of at most 64 MiB at {areas}")
    elif any(os.path.lexists(p) for p in (old / "areas.yml", old / "areas.yml.bak", data / "areas.yml.bak")):
        raise ValueError(f"missing {areas}; migrate the legacy areas.yml offline or restore its backup before startup")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("instance", type=Path, help="Horizon server directory")
    args = parser.parse_args()
    try:
        check(args.instance.resolve(strict=True))
    except (OSError, ValueError, KeyError, RuntimeError, zipfile.BadZipFile) as error:
        raise SystemExit(f"PurtmarsArea preflight failed: {error}")
