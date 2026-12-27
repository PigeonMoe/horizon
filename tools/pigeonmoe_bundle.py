#!/usr/bin/env python3
"""Stage local, trusted PigeonMoe server builds. Run a plugin probe only, never the game."""

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import zipfile
from pathlib import Path

import lab
import prebuilt_game as sdk


def copy(source: Path, destination: Path) -> None:
    if source.is_symlink() or not source.is_file() or destination.exists():
        raise ValueError(f"Expected a regular input and a fresh destination: {source}, {destination}")
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(source, destination)


def toolchain_info(directory: Path) -> dict[str, str]:
    return dict(line.split(": ", 1) for line in sdk.run(["rustc", "-vV"], cwd=directory).splitlines() if ": " in line)


def runtime(source: Path, identity: dict, destination: Path) -> None:
    # Copy only the fixed server program, its shared libraries and the matching Rust std.
    # No Cargo outputs used solely for linking, player files, or prepared game data.
    for name in identity["slices"]["runtime"]:
        path = Path(name)
        if path == Path(sdk.RUNTIME) / sdk.EXECUTABLE:
            target = destination / ("horizon-engine" + path.suffix)
        elif path.parent == Path("deps") and path.suffix in {".dylib", ".so", ".dll"}:
            target = destination / path.name
        else:
            continue
        if sdk.sha256(source / path) != identity["files"][name]:
            raise ValueError(f"Runtime file differs from the SDK inventory: {path}")
        copy(source / path, target)
    if not (destination / ("horizon-engine" + Path(sdk.EXECUTABLE).suffix)).is_file():
        raise ValueError("Missing engine program in server SDK")
    libdir = Path(sdk.run(["rustc", "--print", "target-libdir"]).strip())
    std, = [p for p in libdir.glob("*std-*") if p.suffix in {".dylib", ".so", ".dll"}
            and p.name.startswith(("libstd-", "std-"))]
    copy(std, destination / std.name)


def check_wasm(files: zipfile.ZipFile, root: Path, manifest: dict, cargo: dict, build: str) -> None:
    """A local rebuild may reuse the same version. Do not mix its source, data or lockfile with a stale module."""
    name = manifest["id"]
    source = tomllib.loads((root / "horizon-mod.toml").read_text())
    if source != {k: v for k, v in manifest.items() if k != "wasm"}:
        raise ValueError(f"{name} manifest changed since packaging")
    # Both packers resolve the SDK against the enclosing checkout in their scratch projects.
    expected = (root / "Cargo.toml").read_text().replace(
        ".horizon/sdk/crates/horizon-mod-api", "../../crates/horizon-mod-api"
    )
    if cargo != tomllib.loads(expected) or files.read("Cargo.lock") != (root / "Cargo.lock").read_bytes():
        raise ValueError(f"{name} dependency manifest changed since packaging")
    # The pin is an API baseline. The installed probe still checks the actual guest/host layout.
    pin = cargo["package"].get("metadata", {}).get("horizon", {}).get("sdk")
    if not isinstance(pin, str) or not re.fullmatch("[0-9a-f]{40}", pin):
        raise ValueError(f"Invalid {name} SDK pin")
    if pin != build:
        try:
            sdk.run(["git", "merge-base", "--is-ancestor", pin, build], cwd=sdk.ROOT)
        except subprocess.CalledProcessError as exc:
            raise ValueError(f"The engine must contain the {name} SDK baseline {pin}") from exc
    module = files.read("mod.wasm")
    if not module.startswith(b"\0asm") or hashlib.sha512(module).hexdigest() != manifest["wasm"]["sha512"]:
        raise ValueError(f"{name} WASM digest mismatch")
    expected_files = {"Cargo.lock", "Cargo.toml", "horizon-mod.toml", "mod.wasm"}
    for path in sorted((root / "src").rglob("*")):
        if path.is_symlink():
            raise ValueError(f"Unexpected {name} source link: {path}")
        if not path.is_file():
            continue
        relative = path.relative_to(root).as_posix()
        if path.suffix == ".rs":
            expected_files.add(relative)
            if path.read_bytes() != files.read(relative):
                raise ValueError(f"{name} source changed since packaging: {relative}")
        # The loader reads these from include_str! inside the module. They are not ZIP entries.
        elif path.suffix in {".txt", ".json", ".tsv"} and path.read_bytes() not in module:
            raise ValueError(f"Missing embedded {name} data: {relative}")
    if name == "purtmarsarea":
        # The packaged defaults are also compiled into the module. Never include live claim files.
        for relative in ("data/purtmarsarea/config.yml", "data/purtmarsarea/starter_recipe.json"):
            path = root / relative
            data = path.read_bytes()
            if path.is_symlink() or not data or files.read(relative) != data or data not in module:
                raise ValueError(f"Stale or missing embedded {name} default: {relative}")
            expected_files.add(relative)
    if sorted(expected_files) != sorted(files.namelist()):
        raise ValueError(f"Unexpected {name} package contents")


def package(root: Path, name: str, build: str, rustc: str, output: Path, sdk_path: Path) -> dict:
    product = root / "target/horizon-mod"
    archive = product / f"{name}.hmod"
    instance = output / "instance"
    engine = output / "runtime"
    with zipfile.ZipFile(archive) as files:
        manifest = tomllib.loads(files.read("horizon-mod.toml").decode())
        cargo = tomllib.loads(files.read("Cargo.toml").decode())
        if manifest["id"] != name or manifest["side"] != "server":
            raise ValueError(f"Unexpected package identity in {archive}")
        version = manifest["version"]
        if version != cargo["package"]["version"]:
            raise ValueError(f"Version mismatch in {archive}")
        if ("wasm" in manifest) == ("native" in manifest) or (name == "slimefun" and "wasm" not in manifest):
            raise ValueError(f"Unexpected plugin type in {archive}")
        if "wasm" in manifest:
            check_wasm(files, root, manifest, cargo, build)
            std = product / "horizon-wasm-std.wasm"
            if name == "slimefun":
                copy(std, engine / std.name)
                switches = instance / "horizon-mods.txt"
            else:
                if std.is_symlink() or sdk.sha256(std) != sdk.sha256(engine / std.name):
                    raise ValueError("Both WASM plugins must share the same horizon-wasm-std.wasm")
                optional = output / "optional" / name
                instance = optional / "instance"
                copy(root.parent / "scripts/migrate_wasm_data.py", optional / "migrate_wasm_data.py")
                # Ship only the new line outside the overlay. Copying the overlay must not clobber other mods.
                switches = optional / "horizon-mods.txt"
            copy(archive, instance / "horizon-mods" / archive.name)
            switches.write_text(f"mod.{name}:true\n")
        else:
            if manifest["native"]["horizon"] != build:
                raise ValueError("PurtmarsArea and the server must be built from the same commit")
            # Copy only source files present in the trusted checkout, byte-for-byte.
            wanted = {"Cargo.toml", "Cargo.lock", "horizon-mod.toml"}
            for folder in ("src", "data"):
                wanted.update(p.relative_to(root).as_posix() for p in (root / folder).rglob("*") if p.is_file())
            if sorted(wanted) != sorted(files.namelist()):
                raise ValueError(f"Unexpected source package contents in {archive}")
            for item in sorted(wanted):
                if (root / item).read_bytes() != files.read(item):
                    raise ValueError(f"Source changed since packaging: {item}")
                copy(root / item, engine / "horizon-native-mods" / name / item)
            copy(archive, output / "packages" / archive.name)
            native = product / "native" / build[:12] / "server"
            library, = [p for p in native.iterdir() if p.suffix in {".dylib", ".so", ".dll"}]
            proof = json.loads((native / "build.json").read_text())
            if (proof["horizon"] != build or proof["library"] != library.name
                    or proof["sdk_sha256"] != sdk.sha256(sdk_path / sdk.IDENTITY)
                    or proof["library_sha256"] != sdk.sha256(library)
                    or proof["package_sha256"] != sdk.sha256(archive)):
                raise ValueError("The native library, package and SDK must come from one build")
            copy(library, engine / library.name)
            record = {
                "target": "server", "base": f"developer-{build}", "horizon": build,
                "mods": [{"id": name, "version": version, "sha256": sdk.sha256(archive)}],
                "libraries": [{"file": library.name, "sha256": sdk.sha256(library), "kind": "mod", "mod": name,
                               "identity": f"{build} {name} {version} {rustc}"}],
            }
            (engine / "native-mods.json").write_text(json.dumps(record, indent=2) + "\n")
    card = Path("panel-plugins") / f"{name}.toml"
    copy(root / card, instance / card)
    return {"id": name, "version": version, "kind": "wasm" if "wasm" in manifest else "native",
            "sha256": sdk.sha256(archive)}


def compile_probe(source: Path, identity: dict, root: Path) -> Path:
    """Link a disposable test executable against this SDK for relocation checks."""
    program = root / ("pigeon_plugins_test.exe" if os.name == "nt" else "pigeon_plugins_test")
    deps = source / "deps"
    args = ["rustc", "--edition", "2024", "-C", "prefer-dynamic", "-L", f"dependency={deps}",
            "-L", f"dependency={source / 'host'}", "-L", f"native={source / sdk.NATIVE}"]
    origin = {"darwin": "@executable_path", "linux": "$ORIGIN"}.get(sys.platform)
    if origin:
        args.extend(["-C", f"link-arg=-Wl,-rpath,{origin}"])
    # run_main checks the main thread's stack before dispatching to any guest code.
    # Follow the executable link flags recorded by the matching server SDK.
    for argument in identity["link_args"]:
        args.extend(["-C", f"link-arg={argument}"])
    for name in ("mod_api", "horizon_guest_stack", "horizon_client", "horizon_mod_host", "horizon_mod_package",
                 "horizon_mod_wasm", "libloading", "serde", "serde_json", "sha2"):
        args.extend(sdk.extern_args(deps, name))
    env = os.environ.copy()
    env["HORIZON_GAME_BUILD_ID"] = identity["commit"]
    env["HORIZON_RUSTC_VERSION"] = toolchain_info(source)["release"]
    args.extend(["-o", str(program), str(sdk.ROOT / "tools/pigeonmoe/installed_plugins.rs")])
    subprocess.run(args, check=True, env=env)
    return program


def probe(source: Path, identity: dict, output: Path, *, area_kind: str | None) -> None:
    root = output / "runtime"
    program = compile_probe(source, identity, root)
    env = os.environ.copy()
    # The executable-adjacent libraries must suffice without any help from the build environment.
    for key in ("DYLD_LIBRARY_PATH", "DYLD_FALLBACK_LIBRARY_PATH", "LD_LIBRARY_PATH"):
        env.pop(key, None)
    with tempfile.TemporaryDirectory(dir=output) as tmp:
        home = Path(tmp)
        for key in ("HORIZON_HOME", "HORIZON_PROFILE", "HORIZON_INSTANCE_ROOT", "HORIZON_LAUNCHER_HOME",
                    "HORIZON_LAUNCHER_TRASH", "HORIZON_LAUNCHER_CLIPBOARD", "HORIZON_LAUNCHER_DESKTOP",
                    "XDG_DATA_HOME", "XDG_CONFIG_HOME", "PURTMARSAREA_DATA_DIR"):
            env[key] = str(home / key)
        env = lab.game_env(env)
        if area_kind:
            game = home / "game"
            shutil.copytree(output / "instance", game)
            optional = output / "optional/purtmarsarea"
        if area_kind == "wasm":
            shutil.copytree(optional / "instance", game, dirs_exist_ok=True)
            with (game / "horizon-mods.txt").open("a") as switches:
                switches.write((optional / "horizon-mods.txt").read_text())
            subprocess.run([program, "--with-wasm-area"], check=True, cwd=game, env=env)
        elif area_kind == "native":
            subprocess.run([program, "--with-area"], check=True, cwd=game, env=env)

            # Ship with Slimefun only. Keep the matching native files outside both
            # discovery roots and verify the resulting default in a fresh process.
            library, = json.loads((root / "native-mods.json").read_text())["libraries"]
            for item in ("runtime/native-mods.json", "runtime/horizon-native-mods",
                         f"runtime/{library['file']}", "instance/panel-plugins/purtmarsarea.toml"):
                dest = optional / item
                dest.parent.mkdir(parents=True, exist_ok=True)
                (output / item).rename(dest)
        standalone = home / "slimefun-only"
        shutil.copytree(output / "instance", standalone)
        subprocess.run([program, "--slimefun-only"], check=True, cwd=standalone, env=env)
    program.unlink()


def authentication(args: argparse.Namespace, output: Path) -> dict:
    """Include the separate service only in a private, operator-built bundle."""
    revision = sdk.run(["git", "rev-parse", "HEAD"], cwd=args.pigeonauth).strip()
    card = "panel-plugins/pigeonauth.toml"
    auth = dict(sdk.tracked_blobs(args.pigeonauth, revision, ("Cargo.toml", card)))
    package = tomllib.loads(auth["Cargo.toml"].decode())["package"]
    if (package["name"], package["version"]) != ("pigeon-auth", "0.1.7"):
        raise ValueError("Expected the PigeonAuth 0.1.7 checkout used to build --pigeonauth-bin")
    panel = tomllib.loads(auth[card].decode())
    if panel.get("title") != "PigeonAuth" or panel.get("actions"):
        raise ValueError("Expected a read-only PigeonAuth panel card")
    copy(args.pigeonauth_bin, output / "auth/pigeon-auth")
    (output / "instance" / card).write_bytes(auth[card])
    return {"version": package["version"], "revision": revision,
            "sha256": sdk.sha256(output / "auth/pigeon-auth"), "configured_by_default": False}


def services(args: argparse.Namespace, output: Path, build: str) -> dict:
    """Include operator tools without requiring any private binaries for public releases."""
    selected = args.pigeonauth is not None or args.pigeonauth_bin is not None
    if args.public and selected:
        raise ValueError("A public bundle cannot include PigeonAuth files")
    if not selected and not args.public:
        return {}
    if selected and not (args.pigeonauth and args.pigeonauth_bin):
        raise ValueError("Supply both --pigeonauth and --pigeonauth-bin")
    if not (args.supervisor and args.prepare):
        raise ValueError("Operator bundles need --supervisor and --prepare")
    programs = [args.supervisor, args.prepare]
    if selected:
        programs.append(args.pigeonauth_bin)
    if not all(p.is_file() and os.access(p, os.X_OK) for p in programs):
        raise ValueError("Expected executable service programs")
    evidence = {"panel": {"mode": "private", "https_reverse_proxy_supported": True},
                "external_sql_sync": False}
    if selected:
        evidence["pigeonauth"] = authentication(args, output)
    # Take only tracked inputs from the same SDK commit. Never package account, server or game data.
    entries = {
        "tools/pigeonmoe/candidate-server.toml": "instance/server.toml",
        "tools/pigeonmoe/setup-panel.py": "setup-panel.py",
        "tools/pigeonmoe/run-service.sh": "run-service.sh",
        "tools/pigeonmoe/preflight_area.py": "preflight_area.py",
        "tools/pigeonmoe/prepare-resources.py": "prepare-resources.py",
        "tools/lab.py": "prepare/tools/lab.py",
        "docs/pigeonauth.md": "docs/pigeonauth.md",
        "docs/pigeonmoe-26.4.1.md": "docs/pigeonmoe-26.4.1.md",
        "docs/hosting.md": "docs/hosting.md",
    }
    inputs = (*entries, "mods/horizon/src/test/java", "crates/horizon-prepare", "research-lock.json",
              "LICENSE", "LICENSES")
    missing = set(entries) | {"research-lock.json", "crates/horizon-prepare/src/exporters.rs",
                             "mods/horizon/src/test/java/dev/horizonlab/parity/PrepareWorker.java"}
    for name, data in sdk.tracked_blobs(sdk.ROOT, build, inputs):
        path = Path(name)
        if path.is_absolute() or ".." in path.parts or path.suffix in {".jar", ".class", ".db", ".sqlite3", ".pem", ".key"}:
            raise ValueError(f"Unexpected preparation file {name}")
        dest = output / entries.get(name, "prepare/" + name)
        dest.parent.mkdir(parents=True, exist_ok=True)
        with dest.open("xb") as file:
            file.write(data)
        missing.discard(name)
    if missing:
        raise ValueError(f"Missing preparation files: {sorted(missing)}")
    for name in ("run-service.sh", "prepare-resources.py", "setup-panel.py"):
        (output / name).chmod(0o755)
    return evidence


def build(args: argparse.Namespace, output: Path) -> None:
    source = args.sdk.resolve()
    sdk.check(source)
    identity = json.loads((source / sdk.IDENTITY).read_text())
    build = sdk.head()
    if identity["side"] != "server" or identity["commit"] != build:
        raise ValueError(f"Expected a dedicated server SDK built from {build}")
    if sdk.run(["rustc", "-vV"]).strip() != identity["rustc"]:
        raise ValueError("Rust compiler differs from the server SDK")
    release = toolchain_info(source)["release"]
    runtime(source, identity, output / "runtime")
    for program, name in ((args.supervisor, "horizon-server"), (args.prepare, "horizon-prepare")):
        if program:
            binary = name + (".exe" if os.name == "nt" else "")
            copy(program, output / "runtime" / binary)
    plugins = [package(args.slimefun, "slimefun", build, release, output, source)]
    if args.purtmarsarea:
        plugins.append(package(args.purtmarsarea, "purtmarsarea", build, release, output, source))
    probe(source, identity, output, area_kind=plugins[1]["kind"] if args.purtmarsarea else None)
    results = {"slimefun_only": "passed"}
    if args.purtmarsarea:
        results["with_purtmarsarea"] = "passed"
    evidence = {
        "horizon": build, "rustc": release, "target": identity["target"], "plugins": plugins,
        "enabled_by_default": ["slimefun"], "optional": ["purtmarsarea"] if args.purtmarsarea else [],
        "installed_package_probe": results, "server_started": False, "client_started": False,
        "player_acceptance": "not_run", "game_resources_included": False,
    }
    evidence.update(services(args, output, build))
    (output / "verification.json").write_text(json.dumps(evidence, indent=2) + "\n")
    hashes = [f"{sdk.sha256(p)}  {p.relative_to(output).as_posix()}\n" for p in sorted(output.rglob("*")) if p.is_file()]
    (output / "SHA256SUMS").write_text("".join(hashes))


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk", type=Path, required=True, help="Local dedicated server SDK folder")
    parser.add_argument("--slimefun", type=Path, required=True, help="Slimefun horizon/ folder after build")
    parser.add_argument("--purtmarsarea", type=Path, help="Optional PurtmarsArea horizon/ after WASM or native build")
    parser.add_argument("--supervisor", type=Path, help="Optional matching horizon-server binary")
    parser.add_argument("--prepare", type=Path, help="Optional matching horizon-prepare binary")
    parser.add_argument("--public", action="store_true",
                        help="include operator tools and the private-by-default Panel, reject private auth files")
    parser.add_argument("--pigeonauth", type=Path, help="Matching local PigeonAuth source checkout")
    parser.add_argument("--pigeonauth-bin", type=Path, help="Trusted PigeonAuth release binary built from that checkout")
    parser.add_argument("out", type=Path, help="New output folder, never an existing installation")
    args = parser.parse_args()
    out = args.out.absolute()
    if out.exists() or out.is_symlink():
        parser.error(f"Please choose a new output folder: {out}")
    out.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=out.parent) as temp:
        staged = Path(temp) / "bundle"
        build(args, staged)
        staged.rename(out)
    print(out)


if __name__ == "__main__":
    main()
