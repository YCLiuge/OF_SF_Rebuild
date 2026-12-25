"""Signed route checks and real loopback TCP through two independent processes."""
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import secrets
import socket
import socketserver
import sys
import threading
import time
import unittest
from unittest.mock import MagicMock, patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from gateway_lab import (Authority, Blocked, GAMES, Gateway, HOST, INGRESS, Lab, MAX_NS,
                         MAX_SESSIONS, Policy, Relay, VOTERS, encode)


class Startup(unittest.TestCase):
    def setUp(self):
        self.context = self.enterContext(patch("gateway_lab.multiprocessing.get_context")).return_value
        self.parent, self.child = MagicMock(), MagicMock()
        self.context.Pipe.return_value = self.parent, self.child
        self.process = self.context.Process.return_value

    def test_timeout_survives_forced_cleanup(self):
        self.parent.poll.return_value = False
        self.process.is_alive.return_value = True
        self.process.exitcode = -15
        with self.assertRaisesRegex(RuntimeError, "gateway-a timed out during startup") as error:
            Gateway(INGRESS[0], {}, {})
        self.assertIn("did not exit cleanly (-15)", error.exception.__notes__[0])
        self.parent.close.assert_called_once()
        self.process.terminate.assert_called_once()
        self.process.close.assert_called_once()

    def test_failed_spawn_releases_both_endpoints(self):
        self.process.pid = None
        self.process.start.side_effect = OSError("spawn refused")
        with self.assertRaisesRegex(OSError, "spawn refused"):
            Gateway(INGRESS[0], {}, {})
        self.child.__exit__.assert_called_once()
        self.parent.close.assert_called_once()
        self.process.close.assert_called_once()
        self.process.terminate.assert_not_called()


class Evidence(unittest.TestCase):
    def setUp(self):
        self.auth = Authority()
        self.gate = Policy(INGRESS[0], self.auth.public)

    def issue(self, *, epoch=1, node=GAMES[0], owner="a"*64, **kwargs):
        return self.auth.issue(self.gate, epoch, node, owner, **kwargs)

    def apply(self, proof):
        return self.gate.apply(proof, time.monotonic_ns())

    def test_topology(self):
        rows = [s.split() for s in (HERE / "topology.txt").read_text("utf-8").splitlines()
                if s and not s.startswith("#")]
        self.assertEqual([row[0] for row in rows if "voter" in row], list(VOTERS))
        self.assertEqual([row[0] for row in rows if {"realm-active", "realm-spare"} & set(row)],
                         list(GAMES))
        self.assertEqual([r[3] for r in rows if r[0] in VOTERS + GAMES], ["core"]*6)
        for pins in [dict(self.auth.public, extra=b""),
                     dict(self.auth.public, **{VOTERS[0]: self.auth.public[VOTERS[1]]})]:
            with self.assertRaises(Blocked):
                Policy(INGRESS[0], pins)

    def test_game_and_api_ports_are_distinct(self):
        ports = dict(zip(GAMES, (1, 2, 3)))
        for api in ({}, dict(zip(GAMES, (4, 5, 3))), dict(zip(GAMES, (4, 4, 5))),
                    dict(zip(GAMES, (4, 5, 0))), dict(zip(GAMES, (4, 5, False)))):
            with self.subTest(api=api), self.assertRaisesRegex(Blocked, "ports"):
                Relay(INGRESS[0], self.auth.public, ports, api)

    def test_reject_bad_evidence(self):
        for reason, changes in [
            ("quorum", dict(voters=VOTERS[:1])),
            ("voter", dict(voters=VOTERS[:1]*2)),
            ("voter", dict(voters=(VOTERS[0], GAMES[0]))),
            ("scope", dict(realm="other")), ("scope", dict(gateway=INGRESS[1])),
            ("fields", dict(address="127.0.0.1")), ("fields", dict(port=80)),
            ("target", dict(node="front-a", ready=False)), ("target", dict(action="promote")),
            ("freshness", dict(epoch=True)), ("freshness", dict(ttl=MAX_NS+1)),
            ("freshness", dict(ttl=0)), ("freshness", dict(issued=time.monotonic_ns()+3_000_000_000)),
            ("not-ready", dict(ready=False))
        ]:
            with self.subTest(reason=reason, changes=changes):
                self.assertEqual(self.apply(self.issue(**changes)), reason)
                self.assertEqual(self.gate.deadline, 0)
        for bad in (None, [], [{}, [], None], [[], None, {}]):
            self.assertNotEqual(self.apply(bad), "serving")
        proof = self.issue()
        proof[0]["expires"] -= 1
        self.assertEqual(self.apply(proof), "invalid")
        proof = self.issue()
        proof[2] = self.auth.keys[GAMES[1]].sign(b"ready/1 " + encode(proof[0])).hex()
        self.assertEqual(self.apply(proof), "invalid")
        proof = self.issue()
        proof[1][0] = self.issue()[1][0]
        self.assertEqual(self.apply(proof), "invalid")
        self.assertEqual(self.apply(self.issue()), "serving")

    def test_no_resurrection(self):
        first = self.issue()
        self.assertEqual(self.apply(first), "serving")
        self.assertEqual(self.apply(first), "replay")
        self.assertEqual(self.gate.deadline, 0)
        self.assertEqual(self.apply(self.issue(node=GAMES[1])), "generation")
        self.assertEqual(self.apply(self.issue(owner="b"*64)), "generation")
        self.assertEqual(self.apply(self.issue(epoch=2, owner="b"*64)), "handoff")
        self.assertEqual(self.apply(self.issue(action="withdraw")), "withdrawn-ok")
        self.assertEqual(self.apply(self.issue()), "withdrawn")
        self.assertEqual(self.apply(self.issue(epoch=2)), "handoff")
        self.assertEqual(self.apply(self.issue(epoch=2, node=GAMES[1], owner="b"*64)), "serving")
        self.assertEqual(self.apply(self.issue()), "replay")
        restarted = Policy(self.gate.name, self.auth.public)
        self.assertEqual(restarted.apply(first, time.monotonic_ns()), "scope")

    def test_expired_unseen_renewal(self):
        first = self.issue(issued=100, expires=200)
        self.assertEqual(self.gate.apply(first, 120), "serving")
        queued = self.issue(issued=180, expires=300)
        self.assertEqual(self.gate.apply(queued, 200), "freshness")
        self.assertEqual(self.gate.deadline, 0)


class Echo(socketserver.BaseRequestHandler):
    """The old upstream remains healthy for the entire test."""
    def handle(self):
        self.server.live.set()
        try:
            self.request.sendall(self.server.tag)
            while data := self.request.recv(65536):
                self.request.sendall(data)
        except OSError:
            pass
        finally:
            self.server.live.clear()


def connect(port):
    return socket.create_connection((HOST, port), timeout=3)


def read_exact(sock, size):
    data = bytearray()
    while len(data) < size:
        part = sock.recv(size-len(data))
        if not part:
            break
        data.extend(part)
    return bytes(data)


def start_server(test, server):
    thread = threading.Thread(target=server.serve_forever, args=(0.02,), daemon=True)
    thread.start()
    test.addCleanup(thread.join, 2)
    test.addCleanup(server.shutdown)


class Health(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        result = self.path.encode("ascii")
        self.send_response(200)
        self.send_header("Content-Length", str(len(result)))
        self.end_headers()
        self.wfile.write(result)

    def log_message(self, *args):
        pass


class Endpoints(unittest.TestCase):
    def test_reserved_ports_and_http_keepalive(self):
        lab = self.enterContext(Lab())
        gate = lab.gates[0]
        ports = [*lab.ports.values(), *lab.api_ports.values()]
        ports.extend(p for g in lab.gates for p in (g.port, g.api_port))
        self.assertEqual(len(set(ports)), 2 * (len(GAMES) + len(INGRESS)))
        game = self.enterContext(socketserver.ThreadingTCPServer((HOST, lab.game_port("a")), Echo))
        game.daemon_threads = True
        game.tag, game.live = b"game-a", threading.Event()
        start_server(self, game)
        self.assertEqual(game.server_address[1], lab.ports[GAMES[0]])
        self.assertEqual(lab.api_sockets[GAMES[0]].getsockname()[1], lab.api_ports[GAMES[0]])
        server = self.enterContext(ThreadingHTTPServer((HOST, lab.api_port("a")), Health))
        self.assertEqual(server.server_port, lab.api_ports[GAMES[0]])
        start_server(self, server)
        args = (gate, 1, GAMES[0], "a"*64)
        self.assertEqual(gate.apply(lab.authority.issue(*args)), ["serving", 0, 0])
        player = self.enterContext(connect(gate.port))
        self.assertEqual(read_exact(player, len(game.tag)), game.tag)
        http = HTTPConnection(HOST, gate.api_port, timeout=3)
        self.addCleanup(http.close)
        http.connect()
        original = http.sock
        for path in ("/healthz", "/fixture?check=2"):
            http.request("GET", path)
            with http.getresponse() as response:
                self.assertEqual(response.status, 200)
                self.assertEqual(response.read(), path.encode("ascii"))
            self.assertIs(http.sock, original)
            player.sendall(b"\x00\xff")
            self.assertEqual(read_exact(player, 2), b"\x00\xff")
        self.assertEqual(gate.apply(lab.authority.issue(*args)), ["serving", 2, 0])
        stop = lab.authority.issue(*args, action="withdraw")
        self.assertEqual(gate.apply(stop), ["withdrawn-ok", 0, 2])


class TCP(unittest.TestCase):
    def setUp(self):
        self.lab = self.enterContext(Lab())
        self.servers = self.upstreams(self.lab.sockets, "game")
        self.apis = self.upstreams(self.lab.api_sockets, "http")
        self.left, self.right = self.lab.gates
        self.assertNotEqual(self.left.process.pid, self.right.process.pid)

    def upstreams(self, sockets, service):
        servers = {}
        for node, sock in sockets.items():
            server = self.enterContext(socketserver.ThreadingTCPServer((HOST, 0), Echo,
                                                                       bind_and_activate=False))
            server.socket.close()
            server.socket = sock
            server.daemon_threads = True
            server.tag = node.replace("game", service).encode()
            server.live = threading.Event()
            server.server_activate()
            start_server(self, server)
            servers[node] = server
        return servers

    def issue(self, gate, epoch=1, node=GAMES[0], **kwargs):
        return self.lab.authority.issue(gate, epoch, node, f"{epoch:064x}", **kwargs)

    def opened(self, port, target):
        sock = self.enterContext(connect(port))
        self.assertEqual(read_exact(sock, len(target)), target.encode())
        return sock

    def pair(self, gate, node=GAMES[0]):
        return (self.opened(gate.port, node),
                self.opened(gate.api_port, node.replace("game", "http")))

    def echo(self, *sockets):
        for sock in sockets:
            payload = secrets.token_bytes(8193)
            sock.sendall(payload)
            self.assertEqual(read_exact(sock, len(payload)), payload)

    def closed(self, *sockets):
        for sock in sockets:
            try:
                self.assertEqual(sock.recv(1), b"")
            except (ConnectionResetError, ConnectionAbortedError):
                pass

    def blocked(self, gate):
        for port in (gate.port, gate.api_port):
            with connect(port) as sock:
                self.closed(sock)

    def test_legacy_game_only_gateway(self):
        gate = Gateway(INGRESS[0], self.lab.authority.public, self.lab.ports)
        self.addCleanup(gate.close)
        self.assertEqual(gate.apply(self.issue(gate)), ["serving", 0, 0])
        player = self.opened(gate.port, GAMES[0])
        with connect(gate.api_port) as sock:
            self.closed(sock)
        self.echo(player)
        self.assertEqual(gate.apply(self.issue(gate)), ["serving", 1, 0])
        self.assertEqual(gate.apply(self.issue(gate, action="withdraw")), ["withdrawn-ok", 0, 1])
        self.closed(player)

    def test_controlled_handoffs(self):
        for epoch, node in enumerate((*GAMES, GAMES[0]), 1):
            clients = []
            for gate in self.lab.gates:
                self.blocked(gate)
                voters = (VOTERS[(epoch-1) % 3], VOTERS[epoch % 3])
                proof = self.issue(gate, epoch, node, voters=voters)
                self.assertEqual(gate.apply(proof), ["serving", 0, 0])
                pair = self.pair(gate, node)
                clients.append(pair)
                self.echo(*pair)
                # Neither TCP stream is the control pipe.
                command = encode(self.issue(gate, epoch, node, action="withdraw"))
                for sock in pair:
                    sock.sendall(command)
                    self.assertEqual(read_exact(sock, len(command)), command)
                renewed = self.issue(gate, epoch, node, voters=VOTERS[1:])
                self.assertEqual(gate.apply(renewed), ["serving", 2, 0])
                self.echo(*pair)
            for gate, pair in zip(self.lab.gates, clients):
                stop = self.issue(gate, epoch, node, action="withdraw")
                self.assertEqual(gate.apply(stop), ["withdrawn-ok", 0, 2])
                self.closed(*pair)
                self.blocked(gate)
                self.assertEqual(gate.apply(self.issue(gate, epoch, node))[0], "withdrawn")
            self.echo(self.opened(self.lab.ports[node], node),
                      self.opened(self.lab.api_ports[node], node.replace("game", "http")))

    def test_handoff_requires_withdrawal(self):
        gate = self.left
        self.assertEqual(gate.apply(self.issue(gate)), ["serving", 0, 0])
        old = self.pair(gate)
        self.assertEqual(gate.apply(self.issue(gate, 2, GAMES[1])), ["handoff", 0, 2])
        self.closed(*old)
        self.blocked(gate)
        self.assertEqual(gate.apply(self.issue(gate, 2, GAMES[1])), ["handoff", 0, 0])
        self.assertEqual(gate.apply(self.issue(gate, action="withdraw")), ["withdrawn-ok", 0, 0])
        self.assertEqual(gate.apply(self.issue(gate, 2, GAMES[1])), ["serving", 0, 0])
        self.echo(*self.pair(gate, GAMES[1]))

    def test_local_quorum_loss_and_recovery(self):
        for gate in self.lab.gates:
            self.assertEqual(gate.apply(self.issue(gate))[0], "serving")
        peer = self.pair(self.right)
        for reason, proof in [
            ("quorum", lambda: self.issue(self.left, voters=VOTERS[:1])),
            ("not-ready", lambda: self.issue(self.left, ready=False)),
            ("scope", lambda: self.issue(self.right)),
            ("invalid", lambda: None),
        ]:
            clients = self.pair(self.left)
            self.assertEqual(self.left.apply(proof()), [reason, 0, 2])
            self.closed(*clients)
            self.blocked(self.left)
            self.echo(*peer)
            self.assertEqual(self.left.apply(self.issue(self.left))[0], "serving")
        replay = self.issue(self.left)
        self.assertEqual(self.left.apply(replay)[0], "serving")
        old = self.pair(self.left)
        self.assertEqual(self.left.apply(replay), ["replay", 0, 2])
        self.closed(*old)
        self.blocked(self.left)

    def test_idle_expiry_and_recovery(self):
        gate = self.left
        other = self.right
        self.assertEqual(other.apply(self.issue(other, node=GAMES[1])), ["serving", 0, 0])
        peer = self.pair(other, GAMES[1])
        proof = self.issue(gate, ttl=800_000_000)
        self.assertEqual(gate.apply(proof)[0], "serving")
        idle = self.pair(gate)
        self.echo(*idle)
        # Leave both client sockets connected without another control revision.
        self.closed(*idle)
        self.assertGreaterEqual(time.monotonic_ns(), proof[0]["expires"])
        self.blocked(gate)
        self.echo(*peer)
        self.assertEqual(other.apply(self.issue(other, node=GAMES[1])), ["serving", 2, 0])
        self.echo(*self.pair(other, GAMES[1]))
        limit = time.monotonic() + 2
        flags = (self.servers[GAMES[0]].live, self.apis[GAMES[0]].live)
        while any(flag.is_set() for flag in flags) and time.monotonic() < limit:
            time.sleep(0.01)
        self.assertFalse(any(flag.is_set() for flag in flags))
        self.assertEqual(gate.apply(proof)[0], "freshness")
        self.assertEqual(gate.apply(self.issue(gate))[0], "serving")
        self.echo(*self.pair(gate))

    def test_shared_connection_budget(self):
        gate = self.left
        clients = []
        for n in range(MAX_SESSIONS):
            if n % 8 == 0:
                self.assertEqual(gate.apply(self.issue(gate)), ["serving", n, 0])
            port, tag = (gate.api_port, "http-a") if n % 2 else (gate.port, GAMES[0])
            clients.append(self.opened(port, tag))
        self.assertEqual(gate.apply(self.issue(gate)), ["serving", MAX_SESSIONS, 0])
        self.blocked(gate)
        self.echo(clients[0], clients[-1])
        self.assertEqual(self.right.apply(self.issue(self.right)), ["serving", 0, 0])
        self.echo(*self.pair(self.right))
        stop = self.issue(gate, action="withdraw")
        self.assertEqual(gate.apply(stop), ["withdrawn-ok", 0, MAX_SESSIONS])
        self.closed(*clients)

    def test_controller_disconnect(self):
        for gate in self.lab.gates:
            self.assertEqual(gate.apply(self.issue(gate))[0], "serving")
        old = self.pair(self.left)
        peer = self.pair(self.right)
        self.left.pipe.close()
        self.closed(*old)
        self.left.process.join(3)
        self.assertEqual(self.left.process.exitcode, 0)
        self.echo(*peer)


if __name__ == "__main__":
    unittest.main()
