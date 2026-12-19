"""Exercise verified idle sessions, partial native frames, quotas and durable native resume tickets."""
import argparse
from contextlib import ExitStack
from pathlib import Path
import os
import socket
import sys
from tempfile import TemporaryDirectory
import threading
from time import perf_counter
from unittest.mock import patch


def main():
    cli = argparse.ArgumentParser()
    cli.add_argument("--server", type=Path, required=True)
    cli.add_argument("--library", type=Path, required=True)
    cli.add_argument("--sessions", type=int, default=64)
    args = cli.parse_args()
    server = args.server.resolve()
    platform = "win64" if os.name == "nt" else "linux-x86_64"
    sys.path[:0] = list(map(str, (Path(__file__).resolve().parent, Path(__file__).resolve().parents[3] / "compat",
                                   server / "app", server / "app/upstream", server / "tests",
                                   server / "vendor/common", server / "vendor" / platform)))
    from realm_hotpath import install as hotpath
    from shared_input import install
    from local_game_service import LocalGameService, MsgId, pb
    from local_game_wire import encode, receive
    from local_identity import LocalIdentity
    from realm_rules import configure
    from test_game_realm import login, join_after_intro, next_msg
    from test_native_movement_batch import movement
    import test_native_connection_limits
    import test_native_disconnect_writes
    from test_observed_initialization import call
    import duplex_writer

    class SharedRealm(LocalGameService):
        def __init__(self, *a, **kw):
            super().__init__(*a, **kw)
            hotpath(self, args.library)
            install(self, workers=4)

    with TemporaryDirectory() as tmp:
        root = Path(tmp)
        configure(root, {"game_connections": args.sessions + 24})
        identity = LocalIdentity(root / "identity.sqlite3")
        game = SharedRealm(identity, root, server / "resources", port=0)
        game.start()
        try:
            duplex_writer.verify(game, identity, identity.create_profile("DuplexCheck"))
            with ExitStack() as clients:
                seated = []
                for i in range(args.sessions):
                    account = identity.create_profile(f"Reader{i}")
                    parsed = login(game.port, identity.issue_ticket(*account))
                    sock, _, uid = parsed
                    clients.enter_context(sock)
                    join_after_intro(sock)
                    channel = i // 16 + 1
                    if channel != 1:
                        response = call(sock, "ChangeSceneChannel", scene_id=9999, channel_label=channel)
                        assert response.status == pb.StatusCode_OK and response.channel_id == channel
                        next_msg(sock, MsgId.SceneDataNotice, pb.SceneDataNotice)
                    seated.append((sock, uid, account))
                # Incomplete headers consume neither a dedicated thread nor a
                # worker reserved for the healthy socket.
                partial = []
                for _ in range(16):
                    slow = clients.enter_context(socket.create_connection(("127.0.0.1", game.port), timeout=3))
                    slow.sendall(b"\x00")
                    partial.append(slow)
                with game.connections_lock:
                    assert game.connections_lock.wait_for(lambda: len(game.connections) >= args.sessions + 16, 2)
                worker_count = sum(t.name.startswith("realm-") for t in threading.enumerate())
                assert worker_count <= 20 and not any("process_request_thread" in t.name for t in threading.enumerate())
                sock, uid, account = seated[0]
                repeated = identity.issue_ticket(*account)
                assert login(game.port, repeated) is None
                assert login(game.port, repeated) is None
                # One compressed ping in fragments, then a second frame. Replies
                # are ordered even with separate I/O and gameplay threads.
                data = pb.PlayerPingReq(client_time_ms=818).SerializeToString()
                raw = bytes([len(data), (len(data) - 1) << 2]) + data
                head = pb.PacketHead(packet_id=52, msg_id=MsgId.PlayerPingReq, body_len=len(raw), flag=1)
                header = head.SerializeToString()
                frame = len(header).to_bytes(2, "big") + header + raw
                sock.sendall(frame[:1])
                sock.sendall(frame[1:-1])
                sock.sendall(frame[-1:] + encode(MsgId.PlayerPingReq, data, 53))
                for packet in (52, 53):
                    while True:
                        head, body = receive(sock)
                        if head.msg_id == MsgId.PlayerPingRsp:
                            assert head.packet_id == packet and pb.PlayerPingRsp.FromString(body).client_time_ms == 818
                            break
                print(f"PASS {args.sessions} logged-in roles + {len(partial)} partial handshakes; "
                      f"{threading.active_count()} total Python threads ({worker_count} pool workers)")
                population = seated[1:33]
                if len(population) >= 24:
                    handler = game.handlers[MsgId.PlayerPingReq]
                    original = handler.handle
                    ticked = []
                    completed = threading.Event()
                    def count_tick(session, body, packet):
                        original(session, body, packet)
                        if 1000 <= packet < 1000 + len(population):
                            ticked.append(packet)
                            if len(ticked) == len(population):
                                completed.set()
                    def await_move(expected):
                        while True:
                            h, raw = receive(sock)
                            if h.msg_id == MsgId.PlayerSceneSyncDataNotice:
                                for actor in pb.PlayerSceneSyncDataNotice.FromString(raw).data:
                                    if actor.player_id == uid and actor.data[0].char_recorder_data_lst[0].pos.x == expected:
                                        return
                    movement(sock, pos=373)
                    await_move(373)
                    with patch.object(handler, "handle", new=count_tick):
                        with game.storage_lock:
                            start = perf_counter()
                            for i, (connection, _, _) in enumerate(population):
                                connection.sendall(encode(MsgId.PlayerPingReq, data, 1000+i))
                            movement(sock, pos=374)
                            for i, (connection, _, _) in enumerate(population):
                                connection.settimeout(3)
                                while True:
                                    head, raw = receive(connection)
                                    if head.msg_id == MsgId.PlayerPingRsp and head.packet_id == 1000+i:
                                        assert pb.PlayerPingRsp.FromString(raw).client_time_ms == 818
                                        break
                            await_move(374)
                            elapsed = 1000*(perf_counter()-start)
                            assert not ticked
                        assert completed.wait(5) and len(set(ticked)) == len(population)
                    print(f"PASS {len(population)} distinct heartbeat replies + one public movement before "
                          f"writer unlock in {elapsed:.2f} ms; {len(set(ticked))} independent ticks committed")
                sock.close()
                with game.slot_available:
                    assert game.slot_available.wait_for(lambda: account[0] not in game.active, 5)
                restored, _, restored_uid = login(game.port, identity.issue_ticket(*account), reconnect=True)
                clients.enter_context(restored)
                assert restored_uid == uid
                join_after_intro(restored)
                game.stop()
                assert not game.connections and not game.active
        finally:
            game.stop()

    for module, extra in ((test_native_connection_limits, ()), (test_native_disconnect_writes, (12,))):
        with TemporaryDirectory() as tmp, patch.object(module, "LocalGameService", new=SharedRealm):
            module.run(Path(tmp), server / "resources", *extra)


if __name__ == "__main__":
    main()
