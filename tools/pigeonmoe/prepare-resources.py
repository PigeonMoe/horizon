#!/usr/bin/env python3
"""Prepare the operator's own 26.4.1 Java Edition files. This tool never runs the game."""

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent
SUPPORT = ROOT / "prepare"
sys.path.insert(0, str(SUPPORT / "tools" if SUPPORT.is_dir() else ROOT.parent))
import lab

VERSION = lab.VERSION
TAG = "developer-pigeon-server-tools-" + VERSION
TOOLS = ROOT / "runtime"
INSTANCE = ROOT / "instance"
OUT = INSTANCE / "resources"
LAUNCHER = Path("/Applications/Horizon.app/Contents/MacOS/horizon-launcher")
HOME = Path.home()
ACCOUNTS = HOME / "Library/Application Support/horizon-launcher/accounts.json"


def require(condition, problem):
    if not condition:
        raise SystemExit(problem)


def verify(resource_dir, env, work):
    require((resource_dir / "horizon-resources.json").is_file(), "缺少 26.4.1 资源清单。")
    subprocess.run(
        [str(TOOLS / "horizon-prepare"), "--check", "--root", str(SUPPORT), "--output", str(resource_dir)],
        check=True,
        cwd=work,
        env=env,
    )
    for item in ("facts.json", "registries.json", "block-tags.json", "commands.json"):
        require(
            (resource_dir / item).is_file() and (resource_dir / item).stat().st_size > 0, "资源缺少 " + item
        )
    for item in ("assets/minecraft/textures", "assets/minecraft/font"):
        require((resource_dir / item).is_dir() and any((resource_dir / item).iterdir()), "资源缺少 " + item)


def stage_tools(work, env):
    version = Path(env["HORIZON_LAUNCHER_HOME"]) / "versions" / TAG
    shutil.copytree(SUPPORT, version)
    for name in ("horizon-prepare", "horizon-server"):
        shutil.copy2(TOOLS / name, version / name)
        if sys.platform == "darwin":
            subprocess.run(["/usr/bin/codesign", "--verify", "--strict", str(version / name)], check=True)
    # A local developer build, only in our temporary private launcher directory.
    revision = json.loads((ROOT / "verification.json").read_text())["horizon"]
    (version / "developer.json").write_text(
        json.dumps({"revision": revision, "purpose": "Local dedicated server preparation tools"})
    )
    (version / ".installed").touch(exist_ok=False)
    if LAUNCHER.is_file():
        subprocess.run(["/usr/bin/codesign", "--verify", "--strict", str(LAUNCHER)], check=True)
        installed = subprocess.check_output(
            [str(LAUNCHER), "versions", "--installed", "--json"], env=env, cwd=work, text=True, timeout=30
        )
        require(TAG in installed and "nightly-" not in installed, "启动器未使用隔离的资源工作目录，已停止。")
    return version


def from_launcher(work, env, version):
    require(LAUNCHER.is_file(), "本机缺少 Horizon.app，请选用 --installed 或 --import-prepared。")
    require(ACCOUNTS.is_file(), "请先在本机的 Horizon 启动器登录持有 Java 版的账号。")
    # Only the launcher's public local profile selection enters the temporary folder.
    # All credential handling and ownership checks remain in the installed launcher.
    meta = json.loads(ACCOUNTS.read_text())
    require(
        set(meta) == {"accounts", "selected"}
        and meta["accounts"]
        and all(set(entry) <= {"name", "uuid", "skin", "cape"} for entry in meta["accounts"]),
        "无法识别启动器的本地账号索引，请选用 --installed 或 --import-prepared。",
    )
    index = Path(env["HORIZON_LAUNCHER_HOME"]) / "accounts.json"
    try:
        with index.open("x") as f:
            json.dump(meta, f)
        proc = subprocess.run(
            [str(LAUNCHER), "prepare", "--version", TAG, "--download", "--json"],
            stdin=subprocess.DEVNULL,
            env=env,
            cwd=work,
            capture_output=True,
            check=False,
            text=True,
            errors="replace",
        )
    finally:
        index.unlink(missing_ok=True)
    if proc.returncode != 0:
        message = (proc.stdout + proc.stderr).lower()
        if any(
            k in message
            for k in (
                "user interaction is not allowed",
                "secure storage",
                "user interaction is not permitted",
            )
        ):
            raise SystemExit("启动器无法使用钥匙串。请在 本机已解锁的登录会话中执行资源准备。")
        if "account" in message or "ownership" in message or "sign in" in message:
            raise SystemExit("启动器未能确认 Java 版所有权。请先在本机完成正版账号登录，再试一次。")
        raise SystemExit(
            "启动器资源准备失败，退出码 "
            + str(proc.returncode)
            + "。也可用 --installed 或 --import-prepared。"
        )
    return version / ".local/horizon-client" / VERSION


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(
        description="只准备或检查 Minecraft Java 版 26.4.1 资源。不会启动游戏或修改现网。"
    )
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--check", action="store_true", help="只检查当前候选实例的资源")
    mode.add_argument("--import-prepared", type=Path, metavar="DIR", help="复制并验证已有的 26.4.1 资源目录")
    mode.add_argument(
        "--installed",
        nargs=2,
        metavar=("MINECRAFT_DIR", "SERVER_JAR"),
        type=Path,
        help="使用本机合法安装、同版官方服务端 JAR 和 JDK 25",
    )
    mode.add_argument(
        "--launcher", action="store_true", help="请在 本机使用已登录的 Horizon 启动器验证所有权并下载"
    )
    mode.add_argument("--check-tools", action="store_true", help="检查准备工具，不下载游戏文件")
    args = parser.parse_args()
    require(not INSTANCE.is_symlink() and INSTANCE.is_dir(), "找不到独立实例目录。")
    pin = json.loads((SUPPORT / "research-lock.json").read_text())["minecraft"]
    require(
        (pin["version"], pin["manifest_sha1"]) == (VERSION, "2e78ccd27d8b41f8450ba452a9d47689ee544578"),
        "版本清单与预期不符。",
    )
    for binary in ("horizon-prepare", "horizon-server"):
        require(os.access(TOOLS / binary, os.X_OK), "请检查程序执行权限。")
    require(not OUT.is_symlink(), "请使用候选实例内的实际资源目录。")
    if not args.check and not args.check_tools:
        require(not OUT.exists(), "资源目录已存在，未覆盖。请先用 --check 核对。")
    with tempfile.TemporaryDirectory(prefix=".prepare-2641-", dir=str(INSTANCE)) as td:
        work = Path(td)
        env = {
            k: v
            for k, v in os.environ.items()
            if k
            in (
                "HOME",
                "USER",
                "LOGNAME",
                "LANG",
                "PATH",
                "JAVA_HOME",
                "HTTPS_PROXY",
                "HTTP_PROXY",
                "NO_PROXY",
                "https_proxy",
                "http_proxy",
                "no_proxy",
                "__CF_USER_TEXT_ENCODING",
            )
        }
        for k in (
            "HORIZON_HOME",
            "HORIZON_LAUNCHER_HOME",
            "HORIZON_PROFILE",
            "HORIZON_INSTANCE_ROOT",
            "XDG_DATA_HOME",
            "XDG_CONFIG_HOME",
            "TMPDIR",
            "HORIZON_LAUNCHER_TRASH",
            "HORIZON_LAUNCHER_CLIPBOARD",
            "HORIZON_LAUNCHER_DESKTOP",
        ):
            (work / k).mkdir()
            env[k] = str(work / k)
        env = lab.game_env(
            env,
            HORIZON_NO_TELEMETRY="1",
            HORIZON_NO_UPDATE_CHECK="1",
        )
        jhome = (
            ACCOUNTS.parent
            / "minecraft/runtime/java-runtime-epsilon/mac-os-arm64/java-runtime-epsilon/jre.bundle/Contents/Home"
        )
        if "JAVA_HOME" not in env and (jhome / "bin/javac").is_file():
            env["JAVA_HOME"] = str(jhome)
        if "JAVA_HOME" in env:
            env["PATH"] = env["JAVA_HOME"] + "/bin:" + env.get("PATH", "/usr/bin:/bin")
        if args.check:
            verify(OUT, env, work)
            print("现有资源通过检查。")
            return
        if args.check_tools:
            stage_tools(work, env)
            print("26.4.1 资源工具通过检查。未下载游戏文件，未读取账号索引。")
            return
        if args.import_prepared:
            source = args.import_prepared.expanduser().resolve(strict=True)
            require(
                source.is_dir() and source != INSTANCE and source not in INSTANCE.parents,
                "请选择独立的资源目录。",
            )
            verify(source, env, work)
            require(
                not any(p.is_symlink() or not (p.is_dir() or p.is_file()) for p in source.rglob("*")),
                "请选择只含普通文件和目录的资源文件夹。",
            )
            staged = shutil.copytree(source, work / "resources")
        elif args.installed:
            minecraft, jar = [item.expanduser().resolve(strict=True) for item in args.installed]
            require(minecraft.is_dir() and jar.is_file(), "请提供合法游戏目录与同版服务端 JAR 文件。")
            version = shutil.copytree(SUPPORT, work / "local-tools")
            staged = work / "resources"
            subprocess.run(
                [
                    str(TOOLS / "horizon-prepare"),
                    "--root",
                    str(version),
                    "--prepare",
                    "--output",
                    str(staged),
                    "--minecraft-dir",
                    str(minecraft),
                    "--server-jar",
                    str(jar),
                ],
                check=True,
                env=env,
                cwd=work,
            )
        else:
            version = stage_tools(work, env)
            print("由已安装的 Horizon 启动器确认账号所有权并准备 26.4.1，可能需要几分钟。", flush=True)
            staged = from_launcher(work, env, version)
        verify(staged, env, work)
        require(not OUT.exists() and not OUT.is_symlink(), "目标已存在，未覆盖。")
        staged.rename(OUT)
        print("26.4.1 资源已准备到 instance/resources。下一步执行 ./run-service.sh preflight。")


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as failure:
        raise SystemExit("资源准备程序返回 " + str(failure.returncode) + "，没有安装资源。")
