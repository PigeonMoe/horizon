"""Two real, non-operator protocol clients sharing a disposable flat world."""

from contextlib import contextmanager
import queue
import re
import secrets
import subprocess
import threading
import time


class Player:
    def __init__(self, label):
        self.name = label + secrets.token_hex(4)
        self.password = secrets.token_hex(16)

    @contextmanager
    def connect(self, client, root, env, port, mode):
        self.events = queue.Queue()
        self.slots = {}
        username = self.name if mode == "register" else self.name.lower()
        process = subprocess.Popen(
            [client, str(port), username, mode, "interaction"], cwd=root, env=env, text=True,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        )
        self.pipe = process.stdin

        def read():
            for line in process.stdout:
                if line.startswith(("PASS ", "Upstream lookup unavailable")):
                    print(line.strip(), flush=True)
                self.events.put(line.rstrip())
            self.events.put(None)

        reader = threading.Thread(target=read, daemon=True)
        reader.start()
        try:
            self.pipe.write(self.password + "\n")
            self.pipe.flush()
            self.expect("^READY$", 85)
            yield
        finally:
            if process.poll() is None:
                try:
                    self.pipe.write("quit\n")
                    self.pipe.flush()
                    process.wait(timeout=5)
                except (BrokenPipeError, subprocess.TimeoutExpired):
                    process.kill()
                    process.wait()
            reader.join(timeout=3)
            self.pipe.close()
            process.stdout.close()

    def expect(self, pattern, timeout=18):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            try:
                line = self.events.get(timeout=max(0.01, end - time.monotonic()))
            except queue.Empty:
                break
            if line is None:
                raise RuntimeError(f"Protocol client disconnected waiting for {pattern}")
            if line.startswith("SLOT "):
                _, slot, count, item = line.split()
                self.slots[int(slot)] = (int(count), item)
            if re.search(pattern, line):
                return line
        raise TimeoutError(f"Timed out waiting for {pattern}")

    def send(self, line):
        self.pipe.write(line + "\n")
        self.pipe.flush()
        return self.expect(r"^SENT [0-9]+ " + re.escape(line) + "$").split()[1]

    def area(self, command, reply):
        self.send("cmd pa " + command)
        return self.expect("^CHAT .*" + reply)

    def move(self, console, x, z, y=-60):
        console(f"tp {self.name} {x} {y} {z}")
        self.expect("^POS " + re.escape(str([float(x), float(y), float(z)])))

    def receive(self, console, item, count=1):
        command = "give" if item.startswith("minecraft:") else "sf give"
        console(f"{command} {self.name} {item} {count}")
        line = self.expect(r"^SLOT (?:3[6-9]|4[0-4]) " + str(count) + " ")
        slot = int(line.split()[1])
        self.send(f"hold {slot - 36}")
        return slot

    def use_at(self, x, z, y=-61):
        seq = self.send(f"on {x} {y} {z}")
        self.expect("^ACK " + seq + "$")

    def guide(self):
        # The fresh starter book is the only item. Swap it back before building.
        self.send("hold 0")
        for hand in (0, 1):
            if hand:
                self.send("swap")
                self.expect("^SLOT 45 1 SURVIVAL_MODE$")
            self.send(f"use {hand}")
            self.expect("^MENU ")
            self.expect("^CONTENT 90 [1-9]")
            self.send("close")
        self.send("swap")
        self.expect("^SLOT 36 1 SURVIVAL_MODE$")
        print("PASS one physical survival guide opened from the main hand and offhand")

    def check_claim(self):
        self.area("info", "核心 world 143,-60,140 .*4×4×4")
        # On the second visit the guest must still be absent after the restart.
        self.expect(r"^CHAT .*成员：\s*\| 扩展 0$")
        self.send("on 143 -60 140")
        self.expect("^MENU .*领地核心")
        self.expect("^CONTENT 45 [1-9]")
        self.send("close")
        self.send("cmd pa travel")
        self.expect("^MENU 领地传送$")
        self.expect("^CONTENT 90 [1-9]")
        self.send("close")
        print("PASS vanilla claim travel menu with one or more destinations")

    def collect_rune(self, console, slot):
        # Paper's dropItemNaturally adds a random offset and velocity. The
        # output can roll off the altar before its pickup delay expires.
        self.expect(r"^RUNE -?\d+ 1$", 50)
        for offset in (None, (1, 0), (1, 1), (0, 1), (-1, 1), (-1, 0),
                       (-1, -1), (0, -1), (1, -1), (2, 0), (0, 2), (-2, 0), (0, -2)):
            if offset:
                x, z = offset
                console(f"tp {self.name} {147.5 + x} -60 {140.5 + z}")
            try:
                self.expect(f"^SLOT {slot} 1 BLANK_RUNE$", 2)
                return
            except TimeoutError:
                continue
        raise TimeoutError("The Blank Rune spawned but the guest did not collect it")


def build_and_revoke(console, owner, guest):
    guest.move(console, 142.5, 141.5)
    slot = guest.receive(console, "minecraft:cobblestone", 5)
    guest.send("on 143 -61 141")
    guest.expect("^CHAT .*此处不允许：建筑与水桶")
    guest.expect(r"^BLOCK \[143, -60, 141\] 0$")
    owner.area("add " + guest.name, "成员已更新")
    owner.area("set build true " + guest.name, "已设置 .*true")
    guest.send("on 143 -61 141")
    guest.expect(r"^BLOCK \[143, -60, 141\] [1-9]")
    guest.expect(f"^SLOT {slot} 4 ")
    owner.area("set build false " + guest.name, "已设置 .*false")
    guest.send("on 144 -61 141")
    guest.expect(r"^BLOCK \[144, -60, 141\] 0$")
    owner.area("remove " + guest.name, "成员已更新")
    print("PASS guest denial, immediate member grant, one block spent, revocation and removal")


def ritual(console, owner, guest):
    # Only the western pedestal at (144, -60, 140) sits inside the owner's claim.
    ring = [(149, 138), (150, 140), (149, 142), (147, 143), (145, 142), (144, 140), (145, 138), (147, 137)]
    for player in (owner, guest):
        console("sf research all " + player.name)
    owner.move(console, 147.5, 141.5)
    owner.receive(console, "ANCIENT_ALTAR")
    owner.use_at(147, 140)
    owner.receive(console, "ANCIENT_PEDESTAL", 8)
    for x, z in ring:
        owner.use_at(x, z)
    for item, locations in (("minecraft:stone", ring[::2]), ("MAGIC_LUMP_1", ring[1::2])):
        owner.receive(console, item, 4)
        for x, z in locations:
            owner.use_at(x, z, -60)
    owner.move(console, 142.5, 140.5)
    guest.move(console, 146.5, 140.5)
    slot = guest.receive(console, "minecraft:obsidian")
    seq = guest.send("on 147 -60 140")
    guest.expect("^CHAT .*此处不允许：容器")
    guest.expect("^ACK " + seq + "$")
    owner.area("add " + guest.name, "成员已更新")
    owner.area("set container true " + guest.name, "已设置 .*true")
    guest.send("on 147 -60 140")
    guest.expect(f"^SLOT {slot} 0 empty$")
    print("PASS protected pedestal blocked startup, then accepted the same catalyst and eight offerings")
    guest.move(console, 147.5, 140.5, -59)
    guest.expect(r"^EFFECT \[147.5, -58.7, 140.5\]$")
    guest.collect_rune(console, slot)
    owner.area("remove " + guest.name, "成员已更新")
    print("PASS altar particles and pickup of a single Blank Rune")


class SharedWorld:
    def __init__(self):
        self.owner = Player("QaOwner")
        self.guest = Player("QaGuest")

    def check(self, client, root, env, port, mode):
        def console(line):
            subprocess.run([root / "runtime/horizon-server", "--dir", root / "instance", "cmd", line],
                           cwd=root, env=env, check=True, capture_output=True, timeout=30)

        owner, guest = self.owner, self.guest
        with owner.connect(client, root, env, port, mode):
            if mode == "register":
                owner.guide()
                owner.move(console, 142.5, 140.5)
                console("pa item starter " + owner.name + " 1")
                owner.expect("^SLOT 37 1 starter$")
                owner.send("hold 1")
                owner.use_at(143, 140)
                owner.expect("^SLOT 37 0 empty$")
            else:
                owner.move(console, 142.5, 140.5)
            owner.check_claim()
            print("PASS owner's 4x4x4 claim, physical core and management menu", mode)
            with guest.connect(client, root, env, port, mode):
                if mode == "register":
                    build_and_revoke(console, owner, guest)
                    ritual(console, owner, guest)
                else:
                    if guest.slots.get(38) != (1, "BLANK_RUNE"):
                        guest.expect("^SLOT 38 1 BLANK_RUNE$")
                    if sum(count for count, item in guest.slots.values() if item == "BLANK_RUNE") != 1:
                        raise RuntimeError("Expected exactly one persisted rune")
                    print("PASS persisted ritual output on the guest account after restart")
