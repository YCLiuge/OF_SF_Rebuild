"""Bounded native game readers for a realm that consumes its own private tickets.

Each connection lives on an existing sender shard. Its reader awaits one complete
command at a time; SQLite/gameplay and orderly logout run on bounded worker pools.
"""
import asyncio
from bisect import bisect_left
from collections import Counter
from concurrent.futures import ThreadPoolExecutor, wait
from contextlib import asynccontextmanager
from itertools import count
import os
import logging
import queue
import socket
import sqlite3
import sys
from threading import Lock
import time

from google.protobuf.message import DecodeError
from local_game_service import MsgId, pb, realm_uids
from local_game_wire import MAX_BODY, MAX_HEADER, SessionWriter, decode_snappy, encode
from local_identity import SLOT, consume_game_ticket
import realm_accounts
from utils import db

_starting = Lock()
_log = logging.getLogger("overfield.shared_input")
_LANES = ("login", "work", "preferences", "mods", "realtime", "ticks")
_PREFERENCES = frozenset((MsgId.GetArchiveInfoReq, MsgId.SetArchiveInfoReq))
_WAIT_MS = (1, 5, 10, 25, 50, 100, 500)
_WAIT_NS = tuple(ms * 1_000_000 for ms in _WAIT_MS)
_INLINE_FRAMES = 16
_INLINE_RECIPIENTS = 64


def _error_site(exc):
    trace = exc.__traceback__
    while trace is not None and trace.tb_next is not None:
        trace = trace.tb_next
    if trace is None:
        return type(exc).__name__
    return f"{type(exc).__name__}@{trace.tb_frame.f_code.co_name}:{trace.tb_lineno}"


class _OwnerLoop:
    def __init__(self, shard):
        self.shard = shard

    def shard_for(self, _uid):
        return self.shard


class _DuplexWriter(SessionWriter):
    async def _send_rest(self, remaining):
        # The shared reader already registered this exact handle with its IOCP.
        # Registering a duplicate for a partial write fails on Windows. Duplex
        # reads and writes may use the original socket simultaneously on its loop.
        async with asyncio.timeout(120):
            while remaining:
                sent = await self._shard.loop.sock_sendall(self.socket, remaining)
                if sent is None:
                    return
                if not sent:
                    raise ConnectionError("Native socket closed during write")
                remaining = remaining[sent:]


class _ShardBudget:
    def __init__(self, workers):
        self.free_bytes = 16 * 1024 * 1024
        self.available = asyncio.Condition()
        self.work = asyncio.Semaphore(workers)
        self.preferences = asyncio.Semaphore(workers)
        self.mods = asyncio.Semaphore(min(workers, 4))
        self.login = asyncio.Semaphore(min(workers, 4))
        self.realtime = asyncio.Semaphore(min(workers, 8))
        self.ticks = asyncio.Semaphore(min(workers, 4))
        self.commands = dict.fromkeys(_LANES, 0)
        self.wait_samples = {lane: [0] * (len(_WAIT_MS) + 1) for lane in _LANES}
        self.movements = {"direct": 0, "worker": 0}
        self.direct_recipients = self.recipient_yields = 0

    @asynccontextmanager
    async def reserve(self, amount):
        if amount == 0:
            yield
            return
        # Leave room for interactive packets if several large uploads are slow.
        required = amount + (512 * 1024 if amount > 4096 else 0)
        async with self.available:
            await self.available.wait_for(lambda: self.free_bytes >= required)
            self.free_bytes -= amount
        try:
            yield
        finally:
            async with self.available:
                self.free_bytes += amount
                self.available.notify_all()


class _Client:
    def __init__(self, listener, sock, shard):
        self.listener = listener
        self.host = listener.owner
        self.sock = sock
        self.shard = shard
        self.loop = shard.loop
        self.session = None
        self.digest = None
        self.reason = "server_stop"
        self.task = None
        self.waiting_read = False
        self.buffered = b""
        self.last_message = 0
        self.phase = "verify"
        self.origin = None
        self.error = None
        self.disconnect_reason = None

    async def exact(self, size):
        # Native packets are commonly tens of bytes. One bounded read can supply
        # prefix, header, body and adjacent packets. Large bodies use recv_into.
        data = self.buffered
        if len(data) < size and size <= 4096:
            received = await self.loop.sock_recv(self.sock, 4096)
            if not received:
                raise EOFError
            data += received
        if len(data) >= size:
            self.buffered = data[size:]
            return data[:size]
        self.buffered = b""
        buffer = bytearray(size)
        pos = len(data)
        buffer[:pos] = data
        view = memoryview(buffer)
        while pos < size:
            n = await self.loop.sock_recv_into(self.sock, view[pos:])
            if not n:
                raise EOFError
            pos += n
        return buffer

    def stop_read(self):
        # Never cancel an executor call which could still be modifying a save.
        if self.waiting_read and self.task is not None:
            self.task.cancel()

    @asynccontextmanager
    async def frame(self, seconds):
        self.waiting_read = True
        try:
            async with asyncio.timeout(seconds):
                size = int.from_bytes(await self.exact(2), "big")
                if not 1 <= size <= MAX_HEADER:
                    raise ValueError("Invalid frame header size")
                head = pb.PacketHead.FromString(await self.exact(size))
                if not head.msg_id or head.flag not in (0, 1) or head.body_len > MAX_BODY or head.total_pack_count > 1:
                    raise ValueError("Invalid native frame")
                self.last_message = head.msg_id
                cost = head.body_len + (MAX_BODY if head.flag else 0)
                if cost <= 512:
                    cost = 0  # one small outstanding frame per admitted connection
                budget = self.budget.reserve(cost)
                await budget.__aenter__()
                try:
                    raw = await self.exact(head.body_len)
                except BaseException:
                    await budget.__aexit__(None, None, None)
                    raise
        finally:
            self.waiting_read = False
        try:
            if self.host.stages.enabled:
                await self.job(self.host.stages.message, head.msg_id)
            yield head, raw
        finally:
            await budget.__aexit__(None, None, None)

    async def job(self, fn, *args, lane="work"):
        budget = self.budget
        budget.commands[lane] += 1
        executor = getattr(self.listener, lane)
        if budget.commands[lane] % 64 != 1:
            async with getattr(budget, lane):
                return await self.loop.run_in_executor(executor, fn, *args)

        # Sample from admission to the instant a worker starts, including both
        # shard admission and shared executor queues. Mutate counts on the I/O loop.
        queued = time.perf_counter_ns()
        started = None
        def measured():
            nonlocal started
            started = time.perf_counter_ns()
            return fn(*args)
        try:
            async with getattr(budget, lane):
                return await self.loop.run_in_executor(executor, measured)
        finally:
            if started is not None:
                budget.wait_samples[lane][bisect_left(_WAIT_NS, started - queued)] += 1

    def verify(self, head, raw):
        host = self.host
        req = pb.VerifyLoginTokenReq.FromString(decode_snappy(raw) if head.flag else raw)
        if req.login_token.startswith("ofh_") and host.native_accounts:
            if not SLOT.fullmatch(req.sdk_uid):
                raise ValueError("Invalid native slot")
            with host.identity._write() as authority:
                slot = realm_accounts.consume_first_launch(authority, req.login_token, int(host.identity._clock()), req.sdk_uid)
        elif req.login_token.startswith("oft_"):
            slot, self.digest = consume_game_ticket(host.identity, req.login_token)
            if req.sdk_uid and req.sdk_uid != slot:
                raise ValueError("Mismatched native slot")
        else:
            raise ValueError("A realm private ticket is required")
        self.session = host._open(self.sock, slot)
        disconnect = self.session.disconnect

        def observed_disconnect():
            if self.origin is None:
                # Record fixed server-side locations only. No payload, address,
                # ticket, player name, or arbitrary user-controlled exception text.
                caller = sys._getframe(1)
                self.origin = f"{caller.f_code.co_name}:{caller.f_lineno}"
                failure = sys.exception()
                if caller.f_code.co_name == "_complete":
                    task = caller.f_locals.get("task")
                    if task is not None and task.done() and not task.cancelled():
                        failure = task.exception()
                if failure is not None:
                    self.error = f"{_error_site(failure)} errno={getattr(failure, 'errno', None)}"
                if caller.f_code.co_name in ("publish", "_public_movement", "movement", "acknowledge"):
                    outbox = self.session.outbox
                    self.error = f"queue_frames={outbox.qsize()} outstanding_bytes={outbox.outstanding}"
                    self.disconnect_reason = "backpressure"
                elif caller.f_code.co_name in ("pump", "_complete"):
                    self.disconnect_reason = "send_failure"
                elif caller.f_code.co_name == "kick_slot":
                    self.disconnect_reason = "admin_kick"
            disconnect()

        self.session.disconnect = observed_disconnect
        from private_chat_text import ProtectedChat
        self.session.chat_guard = ProtectedChat(req.sdk_uid, req.login_token, slot)
        host.stages.verified(True)
        return pb.VerifyLoginTokenRsp(status=pb.StatusCode_OK, user_id=realm_uids.wire_uid(self.session.player_id),
                                      sdk_uid=slot, is_server_open=True)

    def login_archive(self, head, raw):
        host, session = self.host, self.session
        packet, body = head.packet_id, decode_snappy(raw) if head.flag else raw
        response = host._read_archive(session, body)
        with (host.scene_lock if response is not None else host.lock):
            if response is None:
                with db.conn:
                    host.handlers[MsgId.GetArchiveInfoReq].handle(session, body, packet)
            else:
                session.send(MsgId.GetArchiveInfoRsp, response, packet)
            frames, session.responses = session.responses, []
            host.pending_publish.discard(session)
        return frames

    def login_role(self, head, raw):
        from client_build_catalog import BUILD, PATCH, source_edition
        from hidden_characters import supports_roster
        from private_bottle_intro import PLAZA, SCENE
        from realm_steam_recruit import edition
        req = pb.PlayerLoginReq.FromString(decode_snappy(raw) if head.flag else raw)
        session = self.session
        build = source_edition(req.resource_version)
        session.restored_roster = supports_roster(req.resource_version)
        session.recruit_resource_build = build
        session.steam_recruit = edition(build, req.client_version)
        session.expanded_recruit = build not in (BUILD, PATCH)
        with self.host.storage_lock:
            info = db.get_players_info(session.player_id, "register_time,server_time_zone,last_login_time")
            reconnect = req.is_reconnect or realm_accounts.is_native_resume(db.conn, session.slot, self.digest)
            if not (reconnect or (session.scene_id == SCENE and (info[2] or 0) < info[0])):
                session.start_at_plaza = True
                session.scene_id, session.channel_id = PLAZA, session.realm_rules.public_min
        return pb.PlayerLoginRsp(status=pb.StatusCode_OK, server_time_ms=time.time_ns() // 1_000_000,
                                 region_name="private", player_name=session.player_name, register_time=info[0],
                                 server_time_zone=info[1], scene_id=session.scene_id,
                                 channel_id=realm_uids.wire_channel_id(session.channel_id))

    async def send(self, kind, packet, response):
        async with asyncio.timeout(8):
            await self.loop.sock_sendall(self.sock, encode(kind, response.SerializeToString(), packet))

    async def handshake(self):
        async with self.frame(8) as (head, raw):
            if head.msg_id != MsgId.VerifyLoginTokenReq:
                raise ValueError("Verify a private ticket first")
            try:
                verified = await self.job(self.verify, head, raw, lane="login")
            except ValueError:
                self.reason = "verify_rejected"
                self.host.stages.verified(False)
                await self.send(MsgId.VerifyLoginTokenRsp, head.packet_id, pb.VerifyLoginTokenRsp(status=pb.StatusCode_FAIL))
                return False
            await self.send(MsgId.VerifyLoginTokenRsp, head.packet_id, verified)
            del raw
        self.phase = "login"
        deadline = self.loop.time() + 8
        for index in range(33):
            async with self.frame(deadline - self.loop.time()) as (head, raw):
                if head.msg_id == MsgId.PlayerLoginReq:
                    reply = await self.job(self.login_role, head, raw, lane="login")
                    await self.send(MsgId.PlayerLoginRsp, head.packet_id, reply)
                    self.session.writer = _DuplexWriter(_OwnerLoop(self.shard), self.session)
                    self.session.outbox.attach(self.session.writer)
                    return True
                if head.msg_id != MsgId.GetArchiveInfoReq or index == 32:
                    raise ValueError("Invalid login sequence")
                frames = await self.job(self.login_archive, head, raw, lane="login")
                del raw
                async with asyncio.timeout(8):
                    for frame in frames:
                        await self.loop.sock_sendall(self.sock, frame)

    def gameplay(self, head, raw):
        self.host._handle(self.session, head.msg_id, head.packet_id, decode_snappy(raw) if head.flag else raw)
        if self.session.logout_requested:
            if self.digest is not None:
                realm_accounts.end_native_session(self.host.identity, self.session.slot, self.digest, logout=True)
            try:
                self.session.outbox.put(None, timeout=1)
                self.session.writer.finished.wait(timeout=1)
            except queue.Full:
                pass
            return False
        return True

    def close(self):
        try:
            if self.session is not None:
                session = self.session
                session.disconnect()
                self.host._leave(session)
                if self.digest is not None and not session.logout_requested and not getattr(session, "purged", False):
                    realm_accounts.end_native_session(self.host.identity, session.slot, self.digest, logout=False)
                if session.writer is not None:
                    session.writer.finished.wait()
        finally:
            self.host.stages.closed_because(self.reason)
            self.host.stages.connection(False)
            self.listener.record_close(self)
            if self.session is not None:
                vars(self.session).pop("disconnect", None)
            self.listener.shutdown_request(self.sock)
            self.host.release_connection(self.sock)

    async def run(self):
        self.task = asyncio.current_task()
        # All clients of a shard enter here on the same event loop.
        if self.shard not in self.listener.budgets:
            self.listener.budgets[self.shard] = _ShardBudget(self.listener.workers)
        self.budget = self.listener.budgets[self.shard]
        try:
            self.host.stages.connection(True)
            if self.host.closing.is_set() or not await self.handshake():
                return
            self.phase = "game"
            inline_count = inline_recipients = 0
            while self.session.running and not self.host.closing.is_set():
                async with self.frame(120) as (head, raw):
                    if head.msg_id not in self.host.handlers:
                        extension = getattr(self.host, "is_extension_packet", None)
                        if extension is not None and extension(head.msg_id):
                            if not head.flag and head.msg_id not in self.host.extension_packets:
                                del raw
                                inline_count += 1
                                if inline_count >= _INLINE_FRAMES:
                                    inline_count = inline_recipients = 0
                                    await asyncio.sleep(0)
                                continue
                        elif not self.session.logged_in or head.msg_id not in self.host.failure_replies:
                            self.reason = "unsupported_message"
                            return
                    lane = "realtime" if head.msg_id == MsgId.PlayerSceneRecordReq else "work"
                    if head.msg_id in self.listener.mod_packets:
                        lane = "mods"
                    if head.msg_id in _PREFERENCES and self.listener.has_pg_preferences:
                        lane = "preferences"
                    if lane == "realtime" and not head.flag:
                        move = getattr(self.host, "_rebuild_try_move", None)
                        recipients = move(self.session, raw, inline=True) if move is not None else None
                        if recipients is not None:
                            self.budget.movements["direct"] += 1
                            self.budget.direct_recipients += recipients
                            del raw
                            inline_count += 1
                            inline_recipients += recipients
                            if inline_count >= _INLINE_FRAMES or inline_recipients >= _INLINE_RECIPIENTS:
                                if inline_recipients >= _INLINE_RECIPIENTS:
                                    self.budget.recipient_yields += 1
                                inline_count = inline_recipients = 0
                                await asyncio.sleep(0)
                            continue
                    if lane == "realtime":
                        self.budget.movements["worker"] += 1
                    if head.msg_id == MsgId.PlayerPingReq:
                        lane = "ticks"
                        early_ack = getattr(self.host, "_rebuild_try_early_ping", None)
                        if early_ack is not None:
                            # Normal native pings are tiny. Large or compressed
                            # bodies are validated off the I/O loop, still ahead
                            # of the tick queue. Each socket awaits its own tick.
                            queued = self.budget.ticks.locked()
                            if not head.flag and len(raw) <= 64:
                                early_ack(self.session, head.packet_id, raw, queued)
                            else:
                                def check_ping():
                                    body = decode_snappy(raw) if head.flag else raw
                                    early_ack(self.session, head.packet_id, body, queued)
                                await self.job(check_ping, lane="realtime")
                            if not self.session.running:
                                return
                    if not await self.job(self.gameplay, head, raw, lane=lane):
                        self.reason = "logout"
                        return
                    # An awaited worker has already yielded this socket's turn.
                    inline_count = inline_recipients = 0
                    # Do not retain the previous large payload on an idle socket
                    # once its shard budget has been released.
                    del raw
        except TimeoutError:
            self.reason = "timeout"
        except EOFError:
            self.reason = "eof"
        except OSError as exc:
            self.reason = "transport"
            if self.error is None:
                self.error = str(exc.errno)
        except DecodeError:
            self.reason = "handler_decode" if self.session is not None and self.session.writer else "protocol"
        except (ValueError, KeyError, IndexError, TypeError) as exc:
            self.reason = "handler_data" if self.session is not None and self.session.writer else "protocol"
            self.error = _error_site(exc)
        except sqlite3.Error as exc:
            self.reason = "handler_storage"
            self.error = f"{getattr(exc, 'sqlite_errorname', 'SQLITE_ERROR')}@{_error_site(exc)}"
        except Exception:
            self.reason = "handler_error" if self.session is not None and self.session.writer else "server_error"
            raise
        finally:
            raw = None
            await self.loop.run_in_executor(self.listener.cleanup, self.close)


def install(game, workers=16):
    """Install before start. One supervisor owns one embedded gameplay runtime."""
    import local_game_service as legacy
    if not 1 <= workers <= 128:
        raise ValueError("shared input workers must be 1..128")
    if game.listener is not None or getattr(game, "_shared_input_installed", False):
        raise ValueError("Install shared input once before starting")
    if game.remote_password or game.remote_realm or game.online_identity:
        raise ValueError("Shared input requires a local private-ticket authority")
    start = game.start
    original = legacy._TCP

    class SharedListener(original):
        def __init__(self, *args):
            super().__init__(*args)
            self.workers = workers
            self.work = ThreadPoolExecutor(workers, "realm-game")
            # A legacy inventory transaction can tie up every general worker
            # waiting for SQLite. Independent PG receipts must still progress.
            self.has_pg_preferences = callable(getattr(game, "rebuild_archive_stats", None))
            self.preferences = ThreadPoolExecutor(workers, "realm-preferences")
            self.mod_packets = getattr(game, "extension_packets", {})
            self.mods = ThreadPoolExecutor(min(workers, 4), "realm-mod")
            self.realtime = ThreadPoolExecutor(min(workers, 8), "realm-realtime")
            self.ticks = ThreadPoolExecutor(min(workers, 4), "realm-tick")
            self.login = ThreadPoolExecutor(min(workers, 4), "realm-login")
            self.cleanup = ThreadPoolExecutor(min(workers, 4), "realm-leave")
            self.budgets = {}
            self.future_lock = Lock()
            self.clients = {}
            self.closes = Counter()
            self.round_robin = count()

        def record_close(self, client):
            # A bounded reason domain keeps arbitrary packet numbers out of metric
            # labels. Emit the current message ID as a sample only on counts 1,2,4...
            reason = client.disconnect_reason or client.reason
            with self.future_lock:
                self.closes[reason] += 1
                count = self.closes[reason]
            if count & (count - 1) == 0 and not self.owner.closing.is_set():
                _log.warning("Game close reason=%s count=%d phase=%s msg=%d origin=%s detail=%s",
                             reason, count, client.phase, client.last_message, client.origin, client.error)

        def input_stats(self):
            # Read-only, approximate counters; the admin thread never waits on a
            # player or posts a callback to a possibly congested event loop.
            budgets = list(self.budgets.copy().values())
            with self.future_lock:
                connections, closes = len(self.clients), dict(self.closes)
            return dict(connections=connections, closes=closes, io_shards=len(budgets),
                        frame_bytes_in_use=sum(16 * 1024 * 1024 - b.free_bytes for b in budgets),
                        movements={k: sum(b.movements[k] for b in budgets) for k in ("direct", "worker")},
                        inline_max_peers=getattr(game, "rebuild_inline_max_peers", 0),
                        inline_recipient_budget=_INLINE_RECIPIENTS, inline_frame_budget=_INLINE_FRAMES,
                        direct_recipients=sum(b.direct_recipients for b in budgets),
                        recipient_budget_yields=sum(b.recipient_yields for b in budgets),
                        queue_sample_every=64, queue_upper_ms=[*_WAIT_MS, None],
                        dispatched={lane: sum(b.commands[lane] for b in budgets) for lane in _LANES},
                        queue_counts={lane: [sum(row) for row in zip(*(b.wait_samples[lane] for b in budgets))]
                                      for lane in _LANES})

        def process_request(self, request, address):
            host = self.owner
            if host is not game:
                return super().process_request(request, address)
            with host.connections_lock:
                admitted = len(host.connections) < host.connection_limit
                if admitted:
                    host.connections.add(request)
            if not admitted:
                self.shutdown_request(request)
                return
            try:
                request.setblocking(False)
                request.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                shard = host.senders.shard_for(next(self.round_robin))
                client = _Client(self, request, shard)
                future = asyncio.run_coroutine_threadsafe(client.run(), shard.loop)
                with self.future_lock:
                    self.clients[future] = client
                future.add_done_callback(self._finished)
            except BaseException:
                host.release_connection(request)
                self.shutdown_request(request)
                raise

        def _finished(self, future):
            with self.future_lock:
                self.clients.pop(future, None)
            if not future.cancelled() and future.exception() is not None:
                legacy._log.error("Shared client cleanup/dispatch failure %s", _error_site(future.exception()))

        def server_close(self):
            super().server_close()
            with self.future_lock:
                clients = dict(self.clients)
            for client in clients.values():
                client.loop.call_soon_threadsafe(client.stop_read)
            wait(clients)
            for pool in (self.work, self.preferences, self.mods, self.realtime, self.ticks, self.login, self.cleanup):
                pool.shutdown()
            if self.closes:
                _log.info("Game input close totals %s", dict(self.closes))

    def start_shared():
        if os.environ.get("OF_GAME_SEND_MODE", "shared") != "shared":
            raise ValueError("Shared input requires shared output")
        # Upstream exposes the listener class as its construction seam. Scope
        # substitution to startup; the process already enforces one live realm.
        with _starting:
            legacy._TCP = SharedListener
            try:
                return start()
            finally:
                legacy._TCP = original

    game.start = start_shared
    game._shared_input_installed = True
