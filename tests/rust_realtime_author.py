"""Replay all 17 Chat.Server commands against the author and Rust TCP relays.

Copy only source to a temporary project, restore from the installed .NET 9
SDK, and disable the author's post-build handoff. All listeners are local.
"""
from argparse import ArgumentParser
from contextlib import ExitStack, closing, contextmanager
from hashlib import sha256
from itertools import count
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
from tempfile import TemporaryDirectory
from time import monotonic, sleep

from rust_mod_relay import Plain, Relay, line, verify_board_and_game, verify_home

ROOT = Path(__file__).resolve().parents[1]
COMMANDS = set("HELLO JOIN LEAVE MSG LIST PING PONG QUIT GAME_CREATE GAME_JOIN GAME_LEAVE GAME_SEND "
               "EMOJI EMOJIPRIVATE SCREEN BOARD ARCADE".split())


def build_author(directory, source):
    for name in ["Chat.Server", "Chat.Protocol"]:
        target = directory / name
        target.mkdir()
        for file in (source / name).glob("*.cs"):
            shutil.copyfile(file, target / file.name)
    config = directory / "NuGet.Config"
    config.write_text("<configuration><packageSources><clear/></packageSources></configuration>")
    project = directory / "Chat.Server/Chat.Server.csproj"
    shutil.copyfile(source / "Chat.Server" / project.name, project)
    env = dict(os.environ, DOTNET_CLI_HOME=str(directory), DOTNET_CLI_TELEMETRY_OPTOUT="1",
               DOTNET_NOLOGO="1", DOTNET_SKIP_FIRST_TIME_EXPERIENCE="1",
               DOTNET_ADD_GLOBAL_TOOLS_TO_PATH="0", APPDATA=str(directory), LOCALAPPDATA=str(directory),
               NUGET_PACKAGES=str(directory / "packages"))
    subprocess.run(["dotnet", "build", project, "--configuration", "Release", "--nologo",
                    "-p:SyncServerOutput=false", "-p:NuGetAudit=false", "-p:UseSharedCompilation=false",
                    f"-p:RestoreConfigFile={config}"], env=env, cwd=directory, check=True)
    return project.parent / "bin/Release/net9.0/Chat.Server.dll"


@contextmanager
def server(program, author):
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    cmd = (["dotnet", program, "--host", "127.0.0.1", "--port", str(port)] if author
           else [program, "realtime", "--listen", f"127.0.0.1:{port}"])
    with subprocess.Popen([*cmd, "--default-channel", "4"], stdout=subprocess.DEVNULL) as child:
        try:
            deadline = monotonic() + 20
            while True:
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=.5):
                        break
                except OSError:
                    if monotonic() >= deadline or child.poll() is not None:
                        raise
                    sleep(.1)
            yield port
        finally:
            if child.poll() is None:
                child.terminate()


def exercise(port):
    sent = set()
    serial = count(100)
    with ExitStack() as stack:
        def peer(name):
            stream = stack.enter_context(closing(socket.create_connection(("127.0.0.1", port), 8)))
            stream.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            wire = Plain(stream)
            pending = bytearray()

            def track(data):
                pending.extend(data)
                while b"\n" in pending:
                    end = pending.index(10)
                    sent.add(bytes(pending[:end]).split()[0].decode("ascii"))
                    del pending[:end + 1]
                stream.sendall(data)

            wire.send = track
            return Relay(wire, 4, name)

        host, partner = peer("甲"), peer("乙")
        host.ws.send(line("PONG", id=next(serial)))
        assert host.call("LIST", next(serial))["online"] == 2
        verify_board_and_game(host, partner, serial)
        guest = peer("丙")
        verify_home(host, partner, guest, serial)
        guest.call("LEAVE", next(serial), channel="4")
        guest.call("JOIN", next(serial), channel="4")
        guest.ws.send(line("QUIT", reason="done"))
        assert guest.read("BYE")["reason"] == "done"
        digest = sha256(b"fixture").hexdigest()
        number = next(serial)
        host.ws.send(line("EMOJI", id=number, channel="4", action="send", name="笑脸", hash=digest))
        notice = host.read("EMOJIMSG")
        assert notice == partner.read("EMOJIMSG") and notice["hash"] == digest and "fromUid" not in notice
        host.read("OK", number)
        host.call("EMOJIPRIVATE", next(serial), to=partner.nick, hash=digest)
        assert partner.read("EMOJIPRIVATEMSG")["from"] == host.nick

        def screen(action, **fields):
            number = next(serial)
            host.ws.send(line("SCREEN", id=number, channel="4", action=action, **fields))
            result = host.read("SCREENMSG")
            assert partner.read("SCREENMSG") == result == host.read("OK", number)["screen"]
            return result

        placement = dict(x=1, y=2, z=3, yaw=0, width=5)
        assert screen("create", placement=placement)["exists"]
        assert screen("resize", width=6)["placement"]["width"] == 6
        screen("setVideo", bvid="BV1xx411c7mD", page=2)
        assert screen("play")["isPlaying"]
        assert not screen("pause")["isPlaying"]
        assert screen("seek", positionMs=400)["positionMs"] == 400
        assert screen("setLive", roomId=123)["liveRoomId"] == 123
        assert partner.call("SCREEN", next(serial), action="snapshot", channel="4")["screen"]["exists"]
        assert not screen("remove")["exists"]

        def action(player, verb, expected=None, **fields):
            reply = player.call("ARCADE", next(serial), channel="4", action=verb, **fields)
            event = host.read("ARCADE_EVENT")
            assert event == partner.read("ARCADE_EVENT") and event["type"] == (expected or verb)
            if verb != "leave":
                assert event["arcade"] == reply["arcade"]
            return event["arcade"]

        first = action(host, "create", headId=17)
        match = dict(matchId=first["matchId"])
        assert partner.call("ARCADE", next(serial), channel="4", action="snapshot")["rooms"]
        assert action(partner, "join", **match, headId=42)["players"][1]["headId"] == 42
        beacon = dict(scene="test", ownerId=123, placed=True, x=0.5, y=0, z=-3, yaw=90)
        assert action(host, "beacon", **match, beacon=beacon)["beacon"] == beacon
        assert action(partner, "leave", **match)["phase"] == "lobby"
        action(partner, "join", **match)
        started = action(host, "start", **match)
        assert started["startAtMs"] - started["serverNowMs"] == 3000
        sleep(3.1)
        ended = action(partner, "fall", "finished", **match)
        assert ended["phase"] == "podium" and ended["ranking"][0]["id"] == host.identity
        assert sent == COMMANDS, sent ^ COMMANDS
        return sorted(sent)


if __name__ == "__main__":
    cli = ArgumentParser(description=__doc__)
    cli.add_argument("--source", type=Path, default=ROOT.parent / "OF_Launcher_Cpp/artifacts/managed-inputs/author-60484ca/服务器")
    cli.add_argument("--binary", type=Path, default=ROOT / "target/release/of-mod-service.exe")
    cli.add_argument("--output", type=Path)
    args = cli.parse_args()
    report = {}
    with TemporaryDirectory(prefix="realtime-", dir=ROOT / "target/tmp") as work:
        baseline = build_author(Path(work), args.source.resolve(strict=True))
        for name, program in (("author", baseline), ("rust", args.binary.resolve(strict=True))):
            with server(program, name == "author") as port:
                report[name] = dict(sha256=sha256(program.read_bytes()).hexdigest(), commands=exercise(port))
                print(f"PASS {name}: {len(report[name]['commands'])} TCP commands, 9 screen controls, 7 arcade actions")
    if args.output:
        args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
