"""Signed route checks and real loopback TCP through two independent processes."""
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
from gateway_lab import Authority, Blocked, GAMES, Gateway, HOST, INGRESS, Lab, MAX_NS, Policy, VOTERS, encode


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


class TCP(unittest.TestCase):
    def setUp(self):
        self.lab = self.enterContext(Lab())
        self.servers = {}
        for node, sock in self.lab.sockets.items():
            server = self.enterContext(socketserver.ThreadingTCPServer((HOST, 0), Echo,
                                                                       bind_and_activate=False))
            server.socket.close()
            server.socket = sock
            server.daemon_threads = True
            server.tag, server.live = node.encode(), threading.Event()
            server.server_activate()
            thread = threading.Thread(target=server.serve_forever, args=(0.02,), daemon=True)
            thread.start()
            self.addCleanup(thread.join, 2)
            self.addCleanup(server.shutdown)
            self.servers[node] = server
        self.left, self.right = self.lab.gates
        self.assertNotEqual(self.left.process.pid, self.right.process.pid)

    def issue(self, gate, epoch=1, node=GAMES[0], **kwargs):
        return self.lab.authority.issue(gate, epoch, node, f"{epoch:064x}", **kwargs)

    def opened(self, port, target):
        sock = self.enterContext(connect(port))
        self.assertEqual(read_exact(sock, len(target)), target.encode())
        return sock

    def echo(self, sock):
        payload = secrets.token_bytes(8193)
        sock.sendall(payload)
        self.assertEqual(read_exact(sock, len(payload)), payload)

    def closed(self, sock):
        try:
            self.assertEqual(sock.recv(1), b"")
        except (ConnectionResetError, ConnectionAbortedError):
            pass

    def blocked(self, gate):
        with connect(gate.port) as sock:
            self.closed(sock)

    def test_controlled_handoffs(self):
        for epoch, node in enumerate((*GAMES, GAMES[0]), 1):
            clients = []
            for gate in self.lab.gates:
                self.blocked(gate)
                voters = (VOTERS[(epoch-1) % 3], VOTERS[epoch % 3])
                proof = self.issue(gate, epoch, node, voters=voters)
                self.assertEqual(gate.apply(proof), ["serving", 0, 0])
                sock = self.opened(gate.port, node)
                clients.append(sock)
                self.echo(sock)
                # Even a correctly signed withdrawal on the player socket is just game data.
                command = encode(self.issue(gate, epoch, node, action="withdraw"))
                sock.sendall(command)
                self.assertEqual(read_exact(sock, len(command)), command)
                renewed = self.issue(gate, epoch, node, voters=VOTERS[1:])
                self.assertEqual(gate.apply(renewed), ["serving", 1, 0])
                self.echo(sock)
            for gate, client in zip(self.lab.gates, clients):
                stop = self.issue(gate, epoch, node, action="withdraw")
                self.assertEqual(gate.apply(stop), ["withdrawn-ok", 0, 1])
                self.closed(client)
                self.blocked(gate)
                self.assertEqual(gate.apply(self.issue(gate, epoch, node))[0], "withdrawn")
            self.echo(self.opened(self.lab.ports[node], node))

    def test_local_quorum_loss_and_recovery(self):
        for gate in self.lab.gates:
            self.assertEqual(gate.apply(self.issue(gate))[0], "serving")
        peer = self.opened(self.right.port, GAMES[0])
        for reason, proof in [
            ("quorum", lambda: self.issue(self.left, voters=VOTERS[:1])),
            ("not-ready", lambda: self.issue(self.left, ready=False)),
            ("scope", lambda: self.issue(self.right)),
            ("invalid", lambda: None),
        ]:
            client = self.opened(self.left.port, GAMES[0])
            self.assertEqual(self.left.apply(proof()), [reason, 0, 1])
            self.closed(client)
            self.blocked(self.left)
            self.echo(peer)
            self.assertEqual(self.left.apply(self.issue(self.left))[0], "serving")
        replay = self.issue(self.left)
        self.assertEqual(self.left.apply(replay)[0], "serving")
        old = self.opened(self.left.port, GAMES[0])
        self.assertEqual(self.left.apply(replay), ["replay", 0, 1])
        self.closed(old)
        self.blocked(self.left)

    def test_idle_expiry_and_recovery(self):
        gate = self.left
        proof = self.issue(gate, ttl=600_000_000)
        self.assertEqual(gate.apply(proof)[0], "serving")
        idle = self.opened(gate.port, GAMES[0])
        self.closed(idle)
        self.assertGreaterEqual(time.monotonic_ns(), proof[0]["expires"])
        self.blocked(gate)
        limit = time.monotonic() + 2
        while self.servers[GAMES[0]].live.is_set() and time.monotonic() < limit:
            time.sleep(0.01)
        self.assertFalse(self.servers[GAMES[0]].live.is_set())
        self.assertEqual(gate.apply(proof)[0], "freshness")
        self.assertEqual(gate.apply(self.issue(gate))[0], "serving")
        self.echo(self.opened(gate.port, GAMES[0]))

    def test_controller_disconnect(self):
        for gate in self.lab.gates:
            self.assertEqual(gate.apply(self.issue(gate))[0], "serving")
        old = self.opened(self.left.port, GAMES[0])
        peer = self.opened(self.right.port, GAMES[0])
        self.left.pipe.close()
        self.closed(old)
        self.left.process.join(3)
        self.assertEqual(self.left.process.exitcode, 0)
        self.echo(peer)


if __name__ == "__main__":
    unittest.main()
