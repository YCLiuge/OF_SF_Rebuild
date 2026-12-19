"""Force overlapped read and partial write on the same verified native socket."""
from contextlib import ExitStack
from threading import Event
import socket
from unittest.mock import patch


def verify(game, identity, account):
    from local_game_service import MsgId, pb
    from local_game_wire import encode, receive
    from test_game_realm import login, join_after_intro
    with ExitStack() as stack:
        conn, _, _ = login(game.port, identity.issue_ticket(*account))
        stack.enter_context(conn)
        join_after_intro(conn)
        session = game.active[account[0]]
        conn.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 16 * 1024)
        conn.settimeout(15)
        session.sock.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 4 * 1024)
        pending = Event()
        writer_class = type(session.writer)
        original = writer_class._send_rest
        writer = session.writer
        native_socket = writer.socket
        class FirstPartialWrite:
            def send(self, frame):
                # TCP may buffer the full transfer on fast loopback. Split just
                # the first send, then exercise the production async socket path.
                writer.socket = native_socket
                return native_socket.send(frame[:7])
        async def observe(writer, remaining):
            if writer is session.writer:
                pending.set()
            return await original(writer, remaining)
        with patch.object(writer_class, "_send_rest", observe):
            # Use a genuine bounded Protobuf response and verify it as a native
            # receiver. A small receive window reliably reaches the async writer.
            value = "a" * (1024 * 1024)
            msg = pb.SetArchiveInfoRsp(status=pb.StatusCode_OK, key="wire-test", value=value)
            with game.scene_lock:
                writer.socket = FirstPartialWrite()
                for packet in (801, 802):
                    session.send(MsgId.SetArchiveInfoRsp, msg, packet)
                session.publish()
            assert pending.wait(3), "partial socket write did not occur"
            ping = pb.PlayerPingReq(client_time_ms=706)
            conn.sendall(encode(MsgId.PlayerPingReq, ping.SerializeToString(), 803))
            expected = [801, 802, 803]
            while expected:
                head, raw = receive(conn)
                if head.packet_id not in (801, 802, 803):
                    continue
                assert head.packet_id == expected.pop(0)
                if head.packet_id != 803:
                    assert pb.SetArchiveInfoRsp.FromString(raw) == msg
                else:
                    assert pb.PlayerPingRsp.FromString(raw).client_time_ms == 706
        print("PASS concurrent native read and partial write; two 1MiB responses byte-checked before ping")
