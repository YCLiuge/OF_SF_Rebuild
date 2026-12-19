"""Native TCP integration with the unmodified OF_SF account, gameplay and snapshot code."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from pathlib import Path
import socket
import sys
from tempfile import TemporaryDirectory
from threading import Event
from time import perf_counter
from unittest.mock import patch


def main():
    cli = argparse.ArgumentParser()
    cli.add_argument("--server", type=Path, required=True)
    cli.add_argument("--library", type=Path, required=True)
    cli.add_argument("--shared-input", action="store_true")
    args = cli.parse_args()
    server = args.server.resolve()
    rebuild = Path(__file__).resolve().parents[3]
    platform = "win64" if sys.platform == "win32" else "linux-x86_64"
    sys.path[:0] = list(map(str, (rebuild / "compat", server / "app", server / "app/upstream",
                                   server / "vendor/common", server / "vendor" / platform, server / "tests")))
    import realm_hotpath
    from local_game_service import LocalGameService, MsgId, pb
    from local_game_wire import encode, receive
    from local_identity import LocalIdentity
    from test_game_realm import login, join_after_intro, next_msg
    from test_native_movement_batch import movement
    import test_native_movement_batch
    import test_native_ping_snapshot
    from test_observed_initialization import call

    class NativeRealm(LocalGameService):
        def __init__(self, *a, **kw):
            super().__init__(*a, **kw)
            realm_hotpath.install(self, args.library)
            if args.shared_input:
                from shared_input import install
                install(self, workers=4)

    def read_until(sock, kind, packet=None):
        seen = []
        while True:
            h, raw = receive(sock)
            if h.msg_id == kind and (packet is None or h.packet_id == packet):
                return h, raw, seen
            seen.append(h)

    def move_notice(sock, uid, x):
        h, data, _ = read_until(sock, MsgId.PlayerSceneSyncDataNotice)
        request = pb.PlayerSceneRecordReq()
        request.data.char_recorder_data_lst.add(char_id=101001).pos.x = x
        expected = pb.PlayerSceneSyncDataNotice(status=pb.StatusCode_OK)
        expected.data.add(player_id=uid).data.add().CopyFrom(request.data)
        assert data == expected.SerializeToString() and h.seq_id != 0
        return h.seq_id

    with TemporaryDirectory() as tmp, ExitStack() as cleanup:
        root = Path(tmp)
        identity = LocalIdentity(root / "identity.sqlite3")
        game = NativeRealm(identity, root, server / "resources", port=0)
        game.start()
        cleanup.callback(game.stop)
        players = []
        for name in ("RustMoveOne", "RustMoveTwo"):
            slot, secret = identity.create_profile(name)
            sock, _, uid = login(game.port, identity.issue_ticket(slot, secret))
            cleanup.enter_context(sock)
            join_after_intro(sock)
            sock.settimeout(3)
            players.append((sock, uid, slot))
        probe, uid, slot = players[0]
        peer = players[1][0]

        # First move reconciles entry snapshots, second uses the stable-room path.
        movement(probe, pos=61)
        seq1 = move_notice(probe, uid, 61)
        seq2 = move_notice(peer, uid, 61)
        with patch.object(game, "_public_movement", side_effect=AssertionError("unexpected slow path")):
            movement(probe, pos=62)
            assert move_notice(probe, uid, 62) == seq1 + 1
            assert move_notice(peer, uid, 62) == seq2 + 1
        with game.scene_lock:
            s = game.active[slot]
            assert s.pose_checkpoint.position.x == 62

        # Keep the writer occupied until the wire reply arrives. The legacy tick
        # cannot execute until after the lock holder releases it.
        handler = game.handlers[MsgId.PlayerPingReq]
        tick = Event()
        original = handler.handle
        def handle(session, body, packet):
            original(session, body, packet)
            if packet == 919 and session.player_id == s.player_id:
                tick.set()
        with patch.object(handler, "handle", new=handle):
            with game.storage_lock:
                start = perf_counter()
                req = pb.PlayerPingReq(client_time_ms=-1)
                probe.sendall(encode(MsgId.PlayerPingReq, req.SerializeToString(), 919))
                head, raw, _ = read_until(probe, MsgId.PlayerPingRsp, 919)
                latency = (perf_counter() - start) * 1000
                reply = pb.PlayerPingRsp.FromString(raw)
                assert head.seq_id == 0 and reply.client_time_ms == -1 and reply.status == pb.StatusCode_OK
                assert reply.server_time_ms > 0 and not tick.is_set()
            assert tick.wait(3)
        probe.sendall(encode(MsgId.PlayerPingReq, b"", 920))
        _, _, intervening = read_until(probe, MsgId.PlayerPingRsp, 920)
        assert all(h.msg_id != MsgId.PlayerPingRsp for h in intervening)

        with socket.create_connection(("127.0.0.1", game.port), timeout=2) as anonymous:
            anonymous.sendall(encode(MsgId.PlayerPingReq, b"", 1))
            try:
                assert not anonymous.recv(2)
            except ConnectionResetError:
                pass
        print(f"PASS real login, exact movement bytes, ordered broadcast and checkpoint; "
              f"ping {latency:.2f} ms while storage locked, one tick, no duplicate, pre-auth rejected")

        # A deliberately stalled stable-room recorder must leave unrelated rooms
        # runnable. A crossing transfer and a concurrent admin kick wait for the
        # recorder's snapshot before removing a member. No dual room contact.
        other_slot, secret = identity.create_profile("RustSeparate")
        other, _, other_uid = login(game.port, identity.issue_ticket(other_slot, secret))
        cleanup.enter_context(other)
        join_after_intro(other)
        assert call(other, "ChangeSceneChannel", scene_id=9999, channel_label=2).status == pb.StatusCode_OK
        next_msg(other, MsgId.SceneDataNotice, pb.SceneDataNotice)
        other.settimeout(3)
        movement(other, pos=100)
        move_notice(other, other_uid, 100)
        entered, resume, switching = Event(), Event(), Event()
        update_pose = game._movement
        legacy_gameplay = game._dispatch_gameplay

        def pause_pose(session, record):
            if record.pos.x in (701, 703):
                entered.set()
                assert resume.wait(3), "test failed to release the paused room"
            update_pose(session, record)

        def trace_switch(session, message_id, packet, body):
            if packet == 923 and message_id == MsgId.ChangeSceneChannelReq:
                switching.set()
            return legacy_gameplay(session, message_id, packet, body)

        with patch.object(game, "_movement", new=pause_pose), patch.object(game, "_dispatch_gameplay", new=trace_switch):
            movement(probe, pos=701)
            try:
                assert entered.wait(2)
                movement(other, pos=702)
                move_notice(other, other_uid, 702)
                change = pb.ChangeSceneChannelReq(scene_id=9999, channel_label=2)
                peer.sendall(encode(MsgId.ChangeSceneChannelReq, change.SerializeToString(), 923))
                assert switching.wait(2)
                assert not game.scene_lock.acquire(False)
            finally:
                resume.set()
            move_notice(probe, uid, 701)
            move_notice(peer, uid, 701)
            _, raw, _ = read_until(peer, MsgId.ChangeSceneChannelRsp, 923)
            assert pb.ChangeSceneChannelRsp.FromString(raw).channel_id == 2
            next_msg(peer, MsgId.SceneDataNotice, pb.SceneDataNotice)
            movement(peer, pos=123)
            for sock in (peer, other):
                move_notice(sock, players[1][1], 123)
            entered.clear()
            resume.clear()
            with ThreadPoolExecutor(max_workers=1) as worker:
                movement(peer, pos=703)
                try:
                    assert entered.wait(2)
                    kicked = worker.submit(game.kick_slot, other_slot)
                    assert not game.scene_lock.acquire(False)
                finally:
                    resume.set()
                move_notice(peer, players[1][1], 703)
                assert kicked.result(timeout=5)
            with game.scene_lock:
                assert other_slot not in game.active
            movement(probe, pos=704)
            move_notice(probe, uid, 704)
            peer.sendall(encode(MsgId.PlayerPingReq, b"", 924))
            _, _, headers = read_until(peer, MsgId.PlayerPingRsp, 924)
            assert all(h.msg_id != MsgId.PlayerSceneSyncDataNotice for h in headers)
        print("PASS stalled room isolation, transfer fence and admin kick during in-flight movement")
        assert call(peer, "ChangeSceneChannel", scene_id=9999, channel_label=1).status == pb.StatusCode_OK
        next_msg(peer, MsgId.SceneDataNotice, pb.SceneDataNotice)
        peer_slot = players[1][2]
        with game.scene_lock:
            slow = game.active[peer_slot]
            game.active[slot].sequence = 0xffffffff
        with patch.object(slow.outbox, "offer", return_value=False):
            movement(probe, pos=705)
            assert move_notice(probe, uid, 705) == 0xffffffff
            with game.slot_available:
                assert game.slot_available.wait_for(lambda: peer_slot not in game.active, timeout=3)
        # The departures use the same sequence space as room movement.
        h, _, _ = read_until(probe, MsgId.ServerSceneSyncDataNotice)
        assert h.seq_id == 1
        movement(probe, pos=706)
        assert move_notice(probe, uid, 706) == 2
        print("PASS backpressured receiver removed, other player keeps ordered notices across sequence wrap")

    # Existing retail fixtures include actual mail delivery and an activity flip
    # during a heartbeat, with ordered notices. Exercise the idle writer path.
    with TemporaryDirectory() as tmp, patch.object(test_native_ping_snapshot, "LocalGameService", new=NativeRealm):
        test_native_ping_snapshot.run(Path(tmp), server / "resources")
    with patch.object(test_native_movement_batch, "LocalGameService", new=NativeRealm):
        for suite in (test_native_movement_batch.run, test_native_movement_batch.late_join,
                      test_native_movement_batch.loading_presence):
            with TemporaryDirectory() as tmp:
                suite(Path(tmp), server / "resources")


if __name__ == "__main__":
    main()
