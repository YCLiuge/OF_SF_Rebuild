"""Minimal loopback fixture for the native game's HTTP and PacketHead protocols."""
from contextlib import closing
from http.client import HTTPConnection
import json
import secrets
import socket
import time
import subprocess

from pg_lab import HOST, check, local, ports, wait_for


def varint(value):
    data = bytearray()
    while value >= 128:
        data.append((value & 127) | 128)
        value >>= 7
    data.append(value)
    return bytes(data)


def read_varint(data, cursor):
    value = 0
    for shift in range(0, 70, 7):
        check(cursor < len(data), "truncated varint")
        part = data[cursor]
        cursor += 1
        value |= (part & 127) << shift
        if part < 128:
            return value, cursor
    raise ValueError("invalid varint")


def fields(data):
    # Only the first occurrence of each top-level field is needed by this fixture.
    cursor, result = 0, {}
    while cursor < len(data):
        tag, cursor = read_varint(data, cursor)
        field, wire = divmod(tag, 8)
        check(field and wire in (0, 1, 2, 5), "unexpected wire type")
        if wire == 0:
            value, cursor = read_varint(data, cursor)
        else:
            if wire == 2:
                size, cursor = read_varint(data, cursor)
            else:
                size = 8 if wire == 1 else 4
            check(cursor + size <= len(data), "truncated field")
            value = data[cursor:cursor+size]
            cursor += size
        result.setdefault(field, value)
    return result


def exchange(stream, packet, message, body):
    header = b"\x08" + varint(packet) + b"\x10" + varint(message) + b"\x20" + varint(len(body))
    stream.write(len(header).to_bytes(2, "big") + header + body)
    stream.flush()
    return receive(stream, packet, message + 1)


def receive(stream, packet, message):
    for _ in range(128):
        length = int.from_bytes(stream.read(2), "big")
        check(1 <= length <= 128, "missing native game reply")
        head = fields(stream.read(length))
        size = head.get(4, 0)
        check(size <= 2 * 1024 * 1024 and not head.get(3), "bad packet")
        data = stream.read(size)
        check(len(data) == size, "truncated packet")
        if (head.get(1, 0), head.get(2)) == (packet, message):
            reply = fields(data)
            check(reply.get(1) == 1, f"native reply {message} failed")
            return reply
    raise RuntimeError("too many unsolicited packets")


class Native:
    def __init__(self, cluster, args, routes=None):
        self.cluster = cluster
        self.routes = routes
        self.exe = local(args.server)
        self.resources = local(args.resources)
        self.child = None
        self.player = None
        self.account = dict(username="ha-" + secrets.token_hex(8), password=secrets.token_hex(12))
        self.identity = None
        self.session = None

    def __enter__(self):
        return self

    def __exit__(self, *unused):
        self.stop()

    def stop(self):
        if self.child is not None:
            # Only the fixture's retained process handle. Never target a PID, image or service.
            if self.child.poll() is None:
                self.child.terminate()
            self.child.wait(timeout=15)
            self.child = None
        if self.player:
            self.player.close()
            self.player = None

    def expect_lease_loss(self):
        proc = self.child
        check(proc is not None and proc.wait(timeout=25) != 0, "old owner did not fail closed")
        log = self.cluster.root / f"game-{self.session}.log"
        check(b"lost PostgreSQL realm ownership" in log.read_bytes(), "wrong game exit reason")
        self.stop()

    def request(self, path, data=None, expected=200, *, gateway=None):
        check(self.child is not None and self.child.poll() is None, "game process exited")
        if gateway is not None:
            check(self.routes is not None and gateway in self.routes.gates, "unexpected HTTP ingress")
        port = gateway.api_port if gateway is not None else self.api
        with closing(HTTPConnection(HOST, port, timeout=30)) as http:
            if data is None:
                http.request("GET", path)
            else:
                http.request("POST", "/local/v1/accounts/" + path, json.dumps(data),
                             {"Content-Type": "application/json"})
            response = http.getresponse()
            check(response.status == expected, f"{path} returned {response.status}")
            return json.loads(response.read())

    def healthy(self):
        try:
            reply = self.request("/healthz")
        except OSError:
            return False
        return reply.get("nativeSession") == self.session and reply.get("ok") is True

    def start(self):
        c = self.cluster
        check(c.primary in c.running and c.writer and self.child is None, "game start order")
        if self.routes:
            self.port, self.api = self.routes.game_port(c.primary), self.routes.api_port(c.primary)
        else:
            self.port, self.api = ports(2)
        self.session = secrets.token_hex(16)
        dsn = (f"postgresql://{c.roles[c.writer]}:{c.passwords[c.writer]}@{HOST}:"
               f"{c.ports[c.primary]}/postgres?sslmode=disable")
        self.env = dict(c.env, OFSF_DATABASE_URL=dsn, OF_ADMIN_PORT="0",
                        OF_REGISTRATION="closed", OF_ACCOUNT_REGISTRATION="open",
                        OF_NATIVE_SESSION=self.session)
        self.args = [self.exe, "--resources", self.resources, "--game", f"{HOST}:{self.port}",
                     "--http", f"{HOST}:{self.api}", "--workers", "3", "--pg-connections", "6"]
        with (c.root / f"game-{self.session}.log").open("xb") as log:
            self.child = subprocess.Popen(self.args, env=self.env, cwd=c.root, stdin=subprocess.DEVNULL,
                                          stdout=log, stderr=log, creationflags=subprocess.CREATE_NO_WINDOW)
        wait_for(self.healthy, "native game", seconds=100)

    def reject_second_owner(self):
        c = self.cluster
        result = c.invoke(self.args, env=self.env, allow_error=True)
        check(result.returncode != 0 and b"another game server owns this realm database" in result.stderr,
              "duplicate game was not refused by the realm lock")

    def login(self, gateway=None):
        check(self.player is None and self.healthy(), "login order")
        check((self.routes is None and gateway is None) or
              (self.routes is not None and gateway in self.routes.gates), "unexpected game ingress")
        if self.identity is None:
            account = self.request("register", dict(self.account, nickname="HAPlayer"), 201, gateway=gateway)
            self.slot = account["slot"]
        else:
            account = self.request("login", self.account, gateway=gateway)
            check(account["slot"] == self.slot, "character slot changed")
        launched = self.request("launch", dict(slot=self.slot, ticket=account["ticket"]), gateway=gateway)
        self.player = socket.create_connection((HOST, gateway.port if gateway else self.port), timeout=20)
        with self.player.makefile("rwb") as stream:
            token = launched["ticket"].encode("ascii")
            auth = exchange(stream, 1, 1001, b"\x1a" + varint(len(token)) + token)
            exchange(stream, 2, 1003, b"\x12\x07ha-test")
            main = exchange(stream, 3, 1005, b"")
            # 1006 precedes the transaction that records first entry. 1016 follows it.
            check(receive(stream, 0, 1016).get(2), "missing scene snapshot")
        check(auth[2] == main[2] and main[3] == b"HAPlayer" and main.get(14), "wrong character")
        identity = main[2], main[3], main[7]
        check(self.identity is None or self.identity == identity, "character changed on rejoin")
        self.identity = identity
        self.scene_at = time.monotonic()
        return account["gift_ticket"]

    def order(self, ticket):
        products = self.request("/private/gifts")["gifts"]
        gift = next(p for p in products if p["shop"] == 100 and p["grid"] == 1)
        return dict(ticket=ticket, request_id=secrets.token_hex(16), shop=100, grid=1, pool=gift["pool"])

    def replay(self, order, previous, *, gateway=None):
        check(self.claim(order, gateway=gateway) == previous, "original result changed")
        conflict = self.request("claim-gift", dict(order, grid=2), 409, gateway=gateway)
        check(conflict.get("error") == "gift_ticket_used", "changed input was accepted")

    def claim(self, order, *, gateway=None):
        reply = self.request("claim-gift", order, gateway=gateway)
        check(reply["claimed"] and reply["ok"] and reply["gift_ticket"] != order["ticket"],
              "gift failed")
        return reply["gift_ticket"]
