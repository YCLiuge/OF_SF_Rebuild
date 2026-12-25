"""Two private GAME and HTTP relays. All ports belong to this loopback run."""
import asyncio
from contextlib import ExitStack
from functools import partial
import json
import multiprocessing
import re
import secrets
import socket
import time

from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey, Ed25519PublicKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat


HOST = "127.0.0.1"
REALM = "fixture"
VOTERS = ("data-a", "data-b", "data-c")
GAMES = ("game-a", "game-b", "game-c")
INGRESS = ("gateway-a", "gateway-b")
MAX_NS = 4_000_000_000
MAX_SESSIONS = 64


def encode(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False).encode("ascii")


class Blocked(Exception):
    pass


def require(condition, reason):
    if not condition:
        raise Blocked(reason)


class Policy:
    """One gateway's admission state. The private controller pipe carries no endpoint."""
    def __init__(self, name, public):
        require(name in INGRESS and set(public) == set(VOTERS + GAMES)
                and len(set(public.values())) == len(public), "pins")
        self.keys = {k: Ed25519PublicKey.from_public_bytes(v) for k, v in public.items()}
        self.name, self.boot = name, secrets.token_hex(16)
        self.epoch = self.revision = self.deadline = self.not_before = 0
        self.target = self.owner = None
        self.used = set()
        self.withdrawn = True

    def expire(self, now):
        if self.deadline and now >= self.deadline:
            self.not_before = self.deadline
            self.deadline = 0
            return True
        return False

    def apply(self, proof, now):
        self.expire(now)
        try:
            return self._apply(proof, now)
        except (Blocked, InvalidSignature, TypeError, ValueError, KeyError, RecursionError) as exc:
            # Do not extend even a previously valid route on incomplete evidence.
            self.deadline, self.not_before = 0, now
            return str(exc) if isinstance(exc, Blocked) else "invalid"

    def _apply(self, proof, now):
        claim, votes, ready = proof
        require(set(claim) == {"realm", "gateway", "boot", "epoch", "revision", "target",
                               "owner", "issued", "expires", "action"}, "fields")
        require(claim["realm"] == REALM and claim["gateway"] == self.name
                and claim["boot"] == self.boot, "scope")
        epoch, revision = claim["epoch"], claim["revision"]
        issued, expires = claim["issued"], claim["expires"]
        require(all(type(n) is int and 0 < n < 2**63 for n in (epoch, revision, issued, expires))
                and self.not_before <= issued <= now < expires <= issued + MAX_NS, "freshness")
        require(epoch >= self.epoch and revision > self.revision, "replay")
        target, owner, action = claim["target"], claim["owner"], claim["action"]
        require(target in GAMES and re.fullmatch("[0-9a-f]{64}", owner)
                and action in ("serve", "withdraw"), "target")
        if epoch == self.epoch:
            require((target, owner) == (self.target, self.owner), "generation")
            require(not self.withdrawn or action == "withdraw", "withdrawn")
        else:
            require(self.withdrawn and owner not in self.used, "handoff")
        body = encode(claim)
        seen = set()
        require(2 <= len(votes) <= 3, "quorum")
        for voter, signature in votes:
            require(voter in VOTERS and voter not in seen, "voter")
            self.keys[voter].verify(bytes.fromhex(signature), b"lease/1 " + body)
            seen.add(voter)
        # An authenticated new revision supersedes old evidence even when READY is absent.
        self.epoch, self.revision, self.target, self.owner = epoch, revision, target, owner
        self.used.add(owner)
        self.withdrawn = action == "withdraw"
        if self.withdrawn:
            self.deadline = 0
            return "withdrawn-ok"
        require(ready is not None, "not-ready")
        self.keys[target].verify(bytes.fromhex(ready), b"ready/1 " + body)
        self.deadline = expires
        return "serving"


def listener():
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        if hasattr(socket, "SO_EXCLUSIVEADDRUSE"):
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
        sock.bind((HOST, 0))
        return sock
    except BaseException:
        sock.close()
        raise


class Relay:
    def __init__(self, name, public, ports, api_ports=None):
        # A legacy GAME-only caller gets no HTTP upstream, never a GAME fallback.
        tables = (ports,) if api_ports is None else (ports, api_ports)
        endpoints = [port for table in tables for port in table.values()]
        require(all(set(table) == set(GAMES) for table in tables)
                and all(type(n) is int and 0 < n < 65536 for n in endpoints)
                and len(set(endpoints)) == len(endpoints), "ports")
        self.policy = Policy(name, public)
        self.ports, self.api_ports = ports, api_ports
        self.sessions = {}
        self.timer = None

    def drop(self):
        if self.timer is not None:
            self.timer.cancel()
            self.timer = None
        count = len(self.sessions)
        for task, writers in self.sessions.items():
            for writer in writers:
                writer.transport.abort()
            task.cancel()
        self.sessions.clear()
        return count

    def current(self):
        if self.policy.expire(time.monotonic_ns()):
            self.drop()
        return bool(self.policy.deadline)

    def arm(self):
        if self.timer is not None:
            self.timer.cancel()
        if self.current():
            # Recheck monotonic time even when the event loop timer fires early.
            delay = (self.policy.deadline - time.monotonic_ns()) / 1e9
            self.timer = asyncio.get_running_loop().call_later(max(0.001, delay), self.arm)

    def accept(self, reader, writer, *, api=False):
        ports = self.api_ports if api else self.ports
        if ports is None or not self.current() or len(self.sessions) >= MAX_SESSIONS:
            writer.transport.abort()
            return
        writers = [writer]
        task = asyncio.create_task(self.forward(reader, writers, self.policy.epoch,
                                                ports[self.policy.target]))
        self.sessions[task] = writers

    async def forward(self, client, writers, epoch, port):
        async def copy(src, dst):
            while data := await src.read(65536):
                if not self.current() or self.policy.epoch != epoch:
                    return
                dst.write(data)
                await dst.drain()

        copies = []
        try:
            async with asyncio.timeout(2):
                server, upstream = await asyncio.open_connection(HOST, port, family=socket.AF_INET)
            writers.append(upstream)
            if not self.current() or self.policy.epoch != epoch:
                return
            copies = [asyncio.create_task(copy(client, upstream)),
                      asyncio.create_task(copy(server, writers[0]))]
            await asyncio.wait(copies, return_when=asyncio.FIRST_COMPLETED)
        except OSError:
            pass
        finally:
            self.sessions.pop(asyncio.current_task(), None)
            for writer in writers:
                writer.transport.abort()
            for task in copies:
                task.cancel()
            await asyncio.gather(*copies, return_exceptions=True)

    async def run(self, pipe):
        with listener() as game, listener() as api:
            # Only the listener selects the protocol. Both streams use the same
            # signed target, expiry timer, live-session budget and withdrawal.
            async with (
                await asyncio.start_server(self.accept, sock=game),
                await asyncio.start_server(partial(self.accept, api=True), sock=api),
            ):
                pipe.send_bytes(encode([game.getsockname()[1], api.getsockname()[1], self.policy.boot]))
                try:
                    while True:
                        data = await asyncio.to_thread(pipe.recv_bytes, 4096)
                        try:
                            proof = json.loads(data)
                        except (ValueError, RecursionError):
                            proof = None
                        now = time.monotonic_ns()
                        if self.policy.expire(now):
                            self.drop()
                        status = self.policy.apply(proof, now)
                        closed = self.drop() if not self.policy.deadline else 0
                        self.arm()
                        if status == "serving" and not self.policy.deadline:
                            status = "freshness"
                        reply = [status, len(self.sessions), closed]
                        await asyncio.to_thread(pipe.send_bytes, encode(reply))
                except (EOFError, BrokenPipeError):
                    pass
                finally:
                    self.drop()


def run_gateway(pipe, name, public, ports, api_ports=None):
    with pipe:
        asyncio.run(Relay(name, public, ports, api_ports).run(pipe))


class Gateway:
    """Only the parent gets the control endpoint. TCP clients see a byte stream."""
    def __init__(self, name, public, ports, api_ports=None):
        self.name = name
        context = multiprocessing.get_context("spawn")
        self.pipe, child = context.Pipe()
        self.process = context.Process(target=run_gateway, args=(child, name, public, ports, api_ports))
        try:
            with child:
                self.process.start()
            self.port, self.api_port, self.boot = self.receive()
        except BaseException as startup:
            # A child blocked in spawn may need termination. Preserve the
            # original handshake error even when forced cleanup exits nonzero.
            try:
                if self.process.pid is None:
                    self.pipe.close()
                    self.process.close()
                else:
                    self.close()
            except Exception as cleanup:
                startup.add_note(f"{name} cleanup also failed: {cleanup}")
            raise

    def receive(self):
        phase = "control update" if hasattr(self, "port") else "startup"
        if not self.pipe.poll(10):
            raise RuntimeError(f"{self.name} timed out during {phase}")
        try:
            return json.loads(self.pipe.recv_bytes(4096))
        except (EOFError, BrokenPipeError, ConnectionResetError):
            raise RuntimeError(f"{self.name} closed its control pipe during {phase}") from None

    def apply(self, proof):
        self.pipe.send_bytes(encode(proof))
        return self.receive()

    def close(self):
        self.pipe.close()
        self.process.join(5)
        if self.process.is_alive():
            self.process.terminate()
            self.process.join(5)
        code = self.process.exitcode
        self.process.close()
        if code != 0:
            raise RuntimeError(f"gateway did not exit cleanly ({code})")


class Authority:
    """Synthetic voters and READY signers. Private keys stay in the fixture controller."""
    def __init__(self):
        self.keys = {n: Ed25519PrivateKey.generate() for n in VOTERS + GAMES}
        self.public = {n: k.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw)
                       for n, k in self.keys.items()}
        self.revision = 0

    def issue(self, gate, epoch, target, owner, *, action="serve", voters=VOTERS[:2],
              ready=True, ttl=MAX_NS, **changes):
        self.revision += 1
        now = time.monotonic_ns()
        claim = dict(gateway=gate.name, boot=gate.boot, realm=REALM, action=action, epoch=epoch,
                     revision=self.revision, target=target, owner=owner, issued=now, expires=now+ttl)
        claim.update(changes)
        body = encode(claim)
        votes = [[n, self.keys[n].sign(b"lease/1 " + body).hex()] for n in voters]
        proof = self.keys[target].sign(b"ready/1 " + body).hex() if ready and action == "serve" else None
        return [claim, votes, proof]


class Lab(ExitStack):
    """No addresses, private keys or voters from operator input."""
    def _reserve(self):
        sockets = {n: self.enter_context(listener()) for n in GAMES}
        return sockets, {n: s.getsockname()[1] for n, s in sockets.items()}

    def __enter__(self):
        super().__enter__()
        try:
            self.authority = Authority()
            self.history = []
            self.sockets, self.ports = self._reserve()
            self.api_sockets, self.api_ports = self._reserve()
            self.gates = []
            for name in INGRESS:
                gate = Gateway(name, self.authority.public, self.ports, self.api_ports)
                self.callback(gate.close)
                self.gates.append(gate)
            return self
        except BaseException:
            self.close()
            raise

    def game_port(self, node):
        target = "game-" + node
        self.sockets[target].close()  # Release the reservation only when our game is about to bind.
        return self.ports[target]

    def api_port(self, node):
        target = "game-" + node
        self.api_sockets[target].close()
        return self.api_ports[target]
