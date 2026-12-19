"""Run the two of-mod-service roles against independent loopback fixtures."""
import contextlib
import hashlib
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import socket
import struct
import subprocess
import sys
import tempfile


@contextlib.contextmanager
def launch(exe, role, *args):
    process = subprocess.Popen(
        [exe, role, *args], stdout=subprocess.PIPE, text=True, encoding="utf-8"
    )
    addrs = []
    try:
        listeners = 2 if "--http-listen" in args else 1
        for _ in range(8):
            line = process.stdout.readline()
            if not line:
                raise AssertionError(f"{role} exited before listening")
            if "listening " in line:
                address = line.strip().split()[-1]
                addrs.append(int(address.rsplit(":", 1)[1]))
                if len(addrs) == listeners:
                    break
        assert len(addrs) == listeners, addrs
        yield addrs
    finally:
        process.terminate()
        process.wait(timeout=5)
        process.stdout.close()


class Client:
    def __init__(self, port, name):
        self.socket = socket.create_connection(("127.0.0.1", port), timeout=3)
        self.pipe = self.socket.makefile("rb")
        assert self.read("WELCOME")["version"] == "1.0"
        self.send("HELLO", nick=name)
        self.identity = self.read("OK")["sessionId"]

    def close(self):
        self.pipe.close()
        self.socket.close()

    def send(self, command, **body):
        self.socket.sendall(f"{command} {json.dumps(body, ensure_ascii=False)}\n".encode())

    def read(self, expected):
        packet = self.pipe.readline().decode().strip()
        command, _, body = packet.partition(" ")
        assert command == expected, (expected, packet)
        return json.loads(body) if body else {}

    def error(self, code):
        assert self.read("ERR")["code"] == code


def realtime(exe):
    with launch(exe, "realtime", "--listen", "127.0.0.1:0", "--default-channel", "") as (port,):
        with contextlib.ExitStack() as stack:
            a, b, c = (stack.enter_context(contextlib.closing(Client(port, name)))
                       for name in ("角色甲", "Beta", "Gamma"))
            for client, channel in ((a, "RoomA"), (b, "rooma"), (c, "RoomB")):
                client.send("JOIN", channel=channel)
                assert client.read("OK")["channel"] == ("RoomA" if client is not c else "RoomB")
            assert a.read("EVENT")["nick"] == "Beta"
            a.send("MSG", channel="RoomA", text="legacy opaque", id=3)
            assert a.read("OK") == {"id": 3, "channel": "RoomA", "delivered": 1}
            assert b.read("MSG")["text"] == "legacy opaque"
            c.send("PING", id=4)
            assert c.read("PONG") == {"id": 4}

            a.send("BOARD", channel="RoomA", text="棋盘")
            assert a.read("OK")["delivered"] == 1
            assert b.read("BOARDMSG")["fromId"] == a.identity

            a.send("GAME_CREATE", room="puzzle")
            game = a.read("OK")["room"]
            assert game["hostId"] == a.identity
            instance = game["instanceId"]
            c.send("GAME_JOIN", room="puzzle")
            c.error("game_not_found")
            b.send("GAME_JOIN", room="Puzzle")
            assert b.read("OK")["room"]["instanceId"] == instance
            assert a.read("GAME_EVENT")["type"] == "join"
            b.send("GAME_SEND", room="Puzzle", instanceId=instance, toId=b.identity, text="bad route")
            b.error("host_only_route")
            b.send("GAME_SEND", room="Puzzle", instanceId=instance, text="move")
            assert b.read("OK")["delivered"] == 1
            assert a.read("GAME_MSG")["text"] == "move"
            a.send("GAME_LEAVE", room="puzzle", instanceId="old")
            a.error("stale_game")
            a.send("GAME_LEAVE", room="puzzle", instanceId=instance)
            assert a.read("OK")["left"] == "puzzle"
            assert b.read("GAME_EVENT")["type"] == "closed"

            def screen(client, action, **fields):
                client.send("SCREEN", channel="RoomA", action=action, **fields)

            screen(a, "create", placement={"x": 1, "y": 0, "z": 2, "yaw": 20, "width": 2})
            assert a.read("SCREENMSG")["ownerId"] == a.identity
            assert a.read("OK")["screen"]["version"] == 1
            assert b.read("SCREENMSG")["exists"]
            screen(b, "resize", width=3)
            b.error("not_screen_owner")
            screen(a, "resize", width=3)
            assert a.read("SCREENMSG")["placement"]["width"] == 3
            assert a.read("OK")["screen"]["version"] == 2
            assert b.read("SCREENMSG")["placement"]["width"] == 3
            screen(a, "seek", positionMs=50)
            a.error("screen_no_video")
            screen(a, "setLive", roomId=900)
            assert a.read("SCREENMSG")["liveRoomId"] == 900
            assert a.read("OK")["screen"]["isPlaying"]
            assert b.read("SCREENMSG")["positionMs"] == 0
            screen(a, "seek", positionMs=50)
            a.error("screen_live_seek")
            screen(b, "snapshot")
            assert b.read("OK")["screen"]["version"] == 3

            sha = "a" * 64
            a.send("EMOJI", channel="RoomA", action="send", hash=sha, name="微笑")
            assert a.read("EMOJIMSG")["hash"] == sha
            assert a.read("OK") == {"hash": sha}
            assert b.read("EMOJIMSG")["name"] == "微笑"
            a.send("EMOJIPRIVATE", to="Gamma", hash=sha, id=7)
            assert a.read("OK") == {"id": 7, "hash": sha}
            assert c.read("EMOJIPRIVATEMSG") == {"from": "角色甲", "to": "Gamma", "hash": sha}
            b.send("PING")
            assert b.read("PONG") == {}
            a.send("EMOJIPRIVATE", to="Gamma", hash=sha, id="wrong")
            a.error("bad_emoji")

            a.send("LEAVE", channel="RoomA")
            assert a.read("OK")["members"] == ["Beta"]
            assert not b.read("SCREENMSG")["exists"]
            assert b.read("EVENT")["type"] == "leave"


def legacy(port, name):
    text = name.encode()
    with socket.create_connection(("127.0.0.1", port), timeout=3) as s, s.makefile("rb") as pipe:
        s.sendall(struct.pack(">i", len(text)) + text)
        status, size = struct.unpack(">Bi", pipe.read(5))
        return status, pipe.read(size)


def http(port, method, path, headers=None):
    client = HTTPConnection("127.0.0.1", port, timeout=3)
    try:
        client.request(method, path, headers=headers or {})
        response = client.getresponse()
        return response.status, dict(response.getheaders()), response.read()
    finally:
        client.close()


def publish(exe, root, generation):
    legacy_root = root / "legacy"
    png = legacy_root / "images"
    png.mkdir(parents=True)
    version = f'{{"generation":{generation}}}'.encode()
    (legacy_root / "version.json").write_bytes(version)
    payload = bytes([generation]) * 200_000
    (legacy_root / "Logic.dll").write_bytes(payload)
    (png / "测试.png").write_bytes(b"test image")

    digest = hashlib.sha256(payload).hexdigest()
    objects = root / "objects"
    objects.mkdir()
    (objects / digest).write_bytes(payload)
    active = root / "manifests" / "realm" / "stable"
    active.mkdir(parents=True)
    manifest = json.dumps({
        "schema": 1, "realm": "realm", "channel": "stable", "sequence": generation,
        "release_id": f"generation-{generation}", "host_abi": "test-host",
        "issued_at": 1600000000, "expires_at": 1900000000,
        "objects": [{"sha256": digest, "size": len(payload), "type": "module", "path": "Mods/Logic.dll"}],
    }).encode()
    (active / "current.json").write_bytes(manifest)
    (active / "current.sig").write_text("ab" * 64, encoding="ascii")
    subprocess.run([exe, "index-legacy", "--release-root", root], check=True)
    return version, payload, digest, manifest


def content(exe, root):
    root_a, root_b = root / "gen-a", root / "gen-b"
    old = publish(exe, root_a, 1)
    new = publish(exe, root_b, 2)
    args = ["--listen", "127.0.0.1:0", "--http-listen", "127.0.0.1:0"]
    with launch(exe, "content", "--release-root", str(root_a), *args) as (port_a, http_port):
        with launch(exe, "content", "--release-root", str(root_b), *args) as (port_b, _):
            assert legacy(port_a, "version.json") == (0, old[0])
            assert legacy(port_b, "version.json") == (0, new[0])
            assert legacy(port_b, "Logic.dll") == (0, new[1])
            assert legacy(port_a, "Logic.dll") == (0, old[1])
            assert legacy(port_a, "LOGIC.DLL") == (0, old[1])
            assert legacy(port_a, "images\\测试.png") == (0, b"test image")
            assert legacy(port_a, "missing.dll") == (1, b"")
            assert legacy(port_a, "legacy-index.json") == (1, b"")
            assert legacy(port_a, "../version.json")[0] == 2
            assert legacy(port_a, "Logic.dll:alternate")[0] == 2

            path = "/mod/v1/realms/realm/channels/stable/current"
            status, headers, body = http(http_port, "GET", path)
            assert status == 200 and body == old[3] and headers["X-OF-Signature"] == "ab" * 64
            assert http(http_port, "GET", path, {"If-None-Match": headers["ETag"]})[0] == 304
            assert http(http_port, "GET", path + "/other")[0] == 404
            object_path = "/mod/v1/objects/" + old[2]
            status, headers, body = http(http_port, "HEAD", object_path)
            assert status == 200 and int(headers["Content-Length"]) == len(old[1]) and not body
            status, headers, body = http(http_port, "GET", object_path, {"Range": "bytes=60000-130000"})
            assert status == 206 and body == old[1][60000:130001]
            assert headers["Content-Range"] == f"bytes 60000-130000/{len(old[1])}"
            assert http(http_port, "GET", object_path, {"Range": "bytes=-5"})[2] == old[1][-5:]
            assert http(http_port, "GET", object_path, {"Range": "bytes=200000-"})[0] == 416
            assert http(http_port, "GET", object_path, {"Range": "bytes=0-4", "If-Range": '"other"'})[2] == old[1]
            assert http(http_port, "GET", "/mod/v1/objects/" + new[2])[0] == 404
        assert legacy(port_a, "Logic.dll") == (0, old[1])


if __name__ == "__main__":
    executable = Path(sys.argv[1]).resolve()
    realtime(executable)
    with tempfile.TemporaryDirectory(prefix="mod-service-", dir=os.environ.get("MOD_TEST_TEMP")) as folder:
        content(executable, Path(folder))
    print("realtime and content loopback checks passed")

