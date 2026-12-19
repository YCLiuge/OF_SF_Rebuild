"""Install the in-process Rust scene gate on an existing authenticated OF_SF realm.

Call install before LocalGameService.start. The original reader remains the sole
dispatcher for its authenticated session. Its FIFO, sequence counter, checkpoint,
and commit rules are shared with all legacy handlers.
"""
from contextlib import contextmanager
import ctypes as c
from functools import wraps
import os
from pathlib import Path
from threading import local
from time import time_ns
from weakref import finalize


def _load(path):
    path = str(Path(path).resolve(strict=True))
    lib = c.CDLL(path)
    brief = c.PyDLL(path)

    def declare(name, result, *args, wait=False):
        # Only a potentially blocking acquisition needs to give up the GIL.
        # Frequent uncontested gates and tiny header encoders need no reschedule.
        fn = getattr(lib if wait else brief, name)
        fn.argtypes, fn.restype = list(args), result
        setattr(lib, name, fn)

    declare("of_realm_abi", c.c_uint32)
    if lib.of_realm_abi() != 1:
        raise ValueError("Unsupported rebuild_realm ABI")
    declare("of_scene_new", c.c_void_p)
    declare("of_scene_free", None, c.c_void_p)
    declare("of_scene_write", c.c_bool, c.c_void_p, c.c_bool, wait=True)
    lib.try_write = brief.of_scene_write
    lib.try_write.argtypes, lib.try_write.restype = [c.c_void_p, c.c_bool], c.c_bool
    declare("of_scene_end_write", None, c.c_void_p)
    declare("of_scene_enter", None, c.c_void_p, c.c_uint64, wait=True)
    declare("of_scene_try_enter", c.c_bool, c.c_void_p, c.c_uint64)
    declare("of_scene_leave", None, c.c_void_p, c.c_uint64)
    declare("of_ping_frame", c.c_size_t, c.c_uint32, c.c_int64, c.c_int64, c.c_void_p, c.c_size_t)
    declare("of_move_prefix", c.c_size_t, c.c_uint32, c.c_size_t, c.c_void_p, c.c_size_t)
    return lib


class _SceneGate:
    """The legacy interface is an RLock. New movements acquire one room only."""
    def __init__(self, lib):
        self.lib = lib
        self.handle = lib.of_scene_new()
        self.worker = local()
        # A global interpreter shutdown may still have daemon I/O threads.
        # Free on normal object collection; the OS reclaims a live gate at exit.
        finalize(self, lib.of_scene_free, self.handle).atexit = False

    def acquire(self, blocking=True):
        if getattr(self.worker, "room_key", None) is not None:
            if not blocking:
                return False
            raise RuntimeError("Release the room gate before acquiring the exclusive scene lock")
        depth = getattr(self.worker, "depth", 0)
        if depth == 0 and not self.lib.try_write(self.handle, False):
            if not blocking:
                return False
            self.lib.of_scene_write(self.handle, True)
        self.worker.depth = depth + 1
        return True

    def release(self):
        depth = getattr(self.worker, "depth", 0)
        if depth == 0:
            raise RuntimeError("Scene lock is not owned by this thread")
        self.worker.depth = depth - 1
        if depth == 1:
            self.lib.of_scene_end_write(self.handle)

    __enter__ = acquire

    def __exit__(self, *_):
        self.release()

    @contextmanager
    def room(self, membership, blocking=True):
        scene, channel = membership
        key = scene << 32 | channel
        owned = getattr(self.worker, "room_key", None)
        if owned == key or getattr(self.worker, "depth", 0):
            # The outer context remains the sole owner of the native admission.
            yield True
            return
        if owned is not None:
            if not blocking:
                yield False
                return
            raise RuntimeError("Release the current room gate before entering another room")
        if not self.lib.of_scene_try_enter(self.handle, key):
            if not blocking:
                yield False
                return
            self.lib.of_scene_enter(self.handle, key)
        try:
            self.worker.room_key = key
            yield True
        finally:
            self.worker.room_key = None
            self.lib.of_scene_leave(self.handle, key)

    def scratch(self):
        buf = getattr(self.worker, "buffer", None)
        if buf is None:
            self.worker.buffer = buf = c.create_string_buffer(64)
        return buf


def install(game, library_path):
    """Enable hot paths for this game instance, before it starts accepting sockets."""
    from hidden_characters import REQUIRES_RESOURCES
    from local_game_service import MsgId, pb, realm_uids, scene_data, _transaction_output, _flush_wakes
    from local_game_wire import broadcast_frames

    if getattr(game, "listener", None) is not None or isinstance(game.scene_lock, _SceneGate):
        raise RuntimeError("Install realm hot paths once, before starting the realm")

    inline_max = int(os.environ.get("OF_SCENE_INLINE_MAX_PEERS", "32"))
    if not 0 <= inline_max <= 64:
        raise ValueError("OF_SCENE_INLINE_MAX_PEERS must be 0..64")
    lib = _load(library_path)
    gate = _SceneGate(lib)
    dispatch = game._dispatch
    native_pose = game._movement
    game.scene_lock = game.lock.scene = gate

    @contextmanager
    def session_gate(session):
        """Protect one session's state and output, releasing before DB work or callbacks."""
        # A caller already holding the exclusive scene lock covers this enqueue.
        if getattr(gate.worker, "depth", 0):
            yield
            return
        membership = session.scene_membership
        if membership is not None and game.realm_rules.public_min <= membership[1] <= game.realm_rules.public_max:
            with gate.room(membership):
                # The player could have transferred while this thread was waiting.
                # Every move/leave/admission changes these fields under the writer.
                if (session.running and session.logged_in and game.active.get(session.slot) is session
                        and session.scene_membership == membership
                        and (session.scene_id, session.channel_id) == membership
                        and session in game.scene_members.get(membership, ())):
                    yield
                    return
        with gate:
            yield

    def movement(session, body, membership, inline):
        # None means retry through normal dispatch. Any integer means consumed,
        # and counts the room members visited for the I/O shard's work budget.
        # Admission, membership migrations, maintenance snapshots, legacy mutations
        # and cross-player events take the exclusive side of the same gate.
        with gate.room(membership, blocking=not inline) as admitted:
            if not admitted:
                return None
            if game.active.get(session.slot) is not session or getattr(session, "purged", False):
                return 0
            if (session.scene_membership != membership or not session.running or not session.logged_in
                    or session.dungeon[0] or getattr(session, "action_challenge", False)
                    or session.scene_presence_snapshot is not None or game.world is not None
                    or scene_data._rec_list or scene_data._scene_action):
                return None
            peers = game.scene_members.get(membership)
            if inline and peers and len(peers) > inline_max:
                return None
            if not peers or session not in peers or any(peer.responses for peer in peers):
                return None
            request = pb.PlayerSceneRecordReq.FromString(realm_uids.incoming(MsgId.PlayerSceneRecordReq, body))
            record = request.data
            if any(c.char_id in REQUIRES_RESOURCES for c in record.char_recorder_data_lst):
                # The full handler projects models differently per client build.
                return None
            raw = record.SerializeToString()
            uid = realm_uids.wire_uid(session.player_id)
            cached = getattr(session, "_rebuild_move_prefix", None)
            if cached is None or cached[0] != uid or cached[1] != len(raw):
                buf = gate.scratch()
                size = lib.of_move_prefix(uid, len(raw), buf, len(buf))
                if not size:
                    raise ValueError("Invalid scene notice")
                cached = session._rebuild_move_prefix = uid, len(raw), buf[:size]
            frame_for = broadcast_frames(MsgId.PlayerSceneSyncDataNotice, cached[2] + raw)
            # Admission remains held throughout pose update and enqueue. No room
            # transition or sender in this room can interleave the sequence change.
            lead = session.scene_player.team.char1.char_id
            pose = next((c for c in record.char_recorder_data_lst if c.char_id == lead), None)
            if pose is not None:
                game._movement(session, pose)
            for peer in peers:
                if peer.running:
                    seq = peer.sequence
                    if not peer.outbox.offer(frame_for(seq)):
                        peer.disconnect()
                    elif seq:
                        peer.sequence = 1 if seq == 0xffffffff else seq + 1
            return len(peers)

    def acknowledge(session, packet, body):
        request = pb.PlayerPingReq.FromString(body)
        buf = gate.scratch()
        size = lib.of_ping_frame(packet, request.client_time_ms, time_ns() // 1_000_000, buf, len(buf))
        if size and session.outbox.offer(buf[:size]):
            return True
        session.disconnect()
        return False

    def try_early_ping(session, packet, body, queued):
        if not session.logged_in or not session.running or session.writer is None:
            return
        if not queued and game.storage_lock.acquire(False):
            game.storage_lock.release()
            return
        if acknowledge(session, packet, body):
            session._rebuild_acknowledged_ping = packet

    def ping(session, packet, body):
        acknowledged = getattr(session, "_rebuild_acknowledged_ping", None) == packet
        if acknowledged:
            del session._rebuild_acknowledged_ping
        # On an idle writer the retail tick can complete normally. Keeping the
        # lock through dispatch also closes the race with a writer arriving
        # between this test and the legacy handler's reentrant acquisition.
        if not acknowledged and game.storage_lock.acquire(False):
            try:
                return dispatch(session, MsgId.PlayerPingReq, packet, body)
            finally:
                game.storage_lock.release()
        # Packet 1008 is explicitly unsequenced by the retail protocol. It can be
        # offered to the same thread-safe FIFO before acquiring the storage lock.
        # Completes only after all earlier commands on this reader have returned.
        if not acknowledged and not acknowledge(session, packet, body):
            return
        # Only this reader dispatches pings for the session. Suppress the duplicate
        # in the existing handler. Other notices and after-commit callbacks retain
        # the original order, and the next inbound command still waits for the tick.
        original = session.send
        had_override = "send" in vars(session)

        def send(message_id, message, packet_id, *args, **kwargs):
            if message_id != MsgId.PlayerPingRsp or packet_id != packet:
                return original(message_id, message, packet_id, *args, **kwargs)

        session.send = send
        try:
            return dispatch(session, MsgId.PlayerPingReq, packet, body)
        finally:
            if had_override:
                session.send = original
            else:
                del session.send

    @wraps(dispatch)
    def dispatch_with_rooms(session, message_id, packet, body):
        # _open owns UID assignment and game handlers publish membership. Calls
        # before role initialization and every remote/federated route stay native.
        if session.logged_in and session.running and session.writer is not None:
            if message_id == MsgId.PlayerPingReq:
                return ping(session, packet, body)
            if message_id == MsgId.PlayerSceneRecordReq:
                if try_move(session, body) is not None:
                    return
        return dispatch(session, message_id, packet, body)

    def try_move(session, body, inline=False):
        membership = session.scene_membership
        if membership is None or not game.realm_rules.public_min <= membership[1] <= game.realm_rules.public_max:
            return None
        if inline and (len(body) > 2048 or game._movement != native_pose
                       or game.performance is not None or game.stages.enabled):
            return None
        senders = game.senders
        wakes = None
        if senders is not None and _transaction_output.writer_wakes is None:
            wakes = _transaction_output.writer_wakes = {}
        try:
            return movement(session, body, membership, inline)
        finally:
            if wakes is not None:
                _transaction_output.writer_wakes = None
                _flush_wakes(senders, wakes)

    game._dispatch = dispatch_with_rooms
    game.rebuild_session_gate = session_gate
    game.rebuild_inline_max_peers = inline_max
    game._rebuild_try_early_ping = try_early_ping
    game._rebuild_try_move = try_move
