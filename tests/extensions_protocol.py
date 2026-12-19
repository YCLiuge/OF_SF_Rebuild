"""Run native TCP Mod dispatch and compatibility regressions in both input modes."""
import argparse
import os
from pathlib import Path
import socket
import struct
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import monotonic, sleep
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).resolve().parent))
from archive_roundtrip import ROOT, of_rebuild, serving, test_ports

ECHO, ECHO_RSP, PREFIX, PREFIX_RSP, UNKNOWN = range(0x7e000001, 0x7e000006)


def run(build, source):
    original = of_rebuild.load_legacy(source)
    sys.path.insert(0, str(source / "tests"))
    from local_game_service import MsgId, pb
    from local_game_wire import encode, receive
    from local_identity import LocalIdentity
    from test_game_realm import login, join_after_intro, next_msg
    from test_native_gacha import call
    import extensions

    def ping(number):
        return encode(MsgId.PlayerPingReq, pb.PlayerPingReq(client_time_ms=number).SerializeToString(), number)

    def expect(sock, msg, packet):
        for _ in range(256):
            header, body = receive(sock)
            if header.packet_id:
                assert (header.msg_id, header.packet_id) == (msg, packet), (header, msg, packet)
                return body
        raise AssertionError((msg, packet))

    with TemporaryDirectory(prefix="of-mods-") as tmp:
        tmp = Path(tmp)
        echo = tmp / "echo.py"
        echo.write_text(f"""import os
import struct
from pathlib import Path
from time import monotonic, sleep
def echo(peer, data):
    assert type(data) is bytes
    if data == b'block':
        state = Path(os.environ['OFSF_TEST_MOD_DIR'])
        (state / str(peer.uid)).touch()
        deadline = monotonic() + 15
        while not (state / 'release').exists():
            if monotonic() > deadline:
                raise RuntimeError('Test did not release callback')
            sleep(0.01)
        return b'completed'
    if data == b'large':
        return b'x' * (2 * 1024 * 1024 + 1)
    if data == b'bad':
        raise ValueError()
    return struct.pack('!IIII', peer.uid, peer.scene_id, peer.channel_id, peer.packet_id) + data
def register(registry):
    registry.packet({ECHO}, echo, reply_id={ECHO_RSP})
""", encoding="utf-8")
        prefix = tmp / "prefix.py"
        prefix.write_text(f"def register(r):\n    r.packet({PREFIX}, lambda peer, data: b'M' + data, reply_id={PREFIX_RSP})\n",
                          encoding="utf-8")
        collision = tmp / "conflict.py"
        for reserved in (MsgId.PlayerPingReq, MsgId.PlayerPingRsp, MsgId.GetExpressAddressReq, ECHO, ECHO_RSP):
            collision.write_text(f"def register(r):\n    r.packet({reserved}, bytes)\n", encoding="utf-8")
            try:
                extensions.install(SimpleNamespace(handlers={}, failure_replies={}, _handle=None), [echo, collision])
            except ValueError as error:
                assert "reserved packet ID" in str(error)
            else:
                raise AssertionError("Accepted conflicting Mod")

        # A native handler can acquire its ID in its constructor during start(),
        # after all Mod plugins have already registered. Use a fresh supervisor
        # process so the fixture cannot change another realm's native handlers.
        dynamic = tmp / "future_native.py"
        for late_id in (ECHO, ECHO_RSP):
            dynamic.write_text(f"""def register(registry):
    import handlers.PlayerPing as native
    class Future(native.Handler):
        def __init__(self):
            super().__init__()
            self.msg_id = {late_id}
    native.Handler = Future
""", encoding="utf-8")
            state = tmp / f"late-{late_id}"
            state.mkdir()
            game_port, http_port = test_ports()
            env = dict(os.environ, OF_GAME_PORT=str(game_port), OF_HTTP_PORT=str(http_port),
                       OF_BIND="127.0.0.1", OF_GAME_HOST="127.0.0.1")
            env.pop("OFSF_DATABASE_URL", None)
            conflict = subprocess.run([sys.executable, "-B", str(ROOT / "of_rebuild.py"), "start",
                                       "--state", str(state), "--legacy", str(source), "--build-dir", str(build),
                                       "--mod", str(echo), "--mod", str(dynamic)], env=env,
                                      capture_output=True, timeout=30)
            assert conflict.returncode and b"conflicts with a loaded native handler" in conflict.stderr, conflict.stderr[-1000:]
            assert not original.control_files(state).exists()

        for mode in ("shared", "legacy"):
            for enabled in (False, True):
                state = tmp / f"{mode}-{enabled}"
                state.mkdir()
                identity = LocalIdentity(state / "identity.sqlite3")
                role = identity.create_profile("模组玩家")
                port, http = test_ports()
                env = dict(os.environ, OF_GAME_PORT=str(port), OF_HTTP_PORT=str(http), OF_BIND="127.0.0.1",
                           OFSF_TEST_MOD_DIR=str(state),
                           OF_GAME_HOST="127.0.0.1", OF_GAME_SEND_MODE="shared")
                env.pop("OFSF_DATABASE_URL", None)
                cmd = [sys.executable, "-B", str(ROOT / "of_rebuild.py"), "--state", str(state),
                       "--legacy", str(source), "--build-dir", str(build), "--input", mode, "--workers", "1"]
                if enabled:
                    cmd += ["--mod", str(echo), "--mod", str(prefix)]
                with serving(cmd, env, original.control_files(state)):
                    with socket.create_connection(("127.0.0.1", port), timeout=5) as anonymous:
                        anonymous.sendall(encode(UNKNOWN, b"hello", 10))
                        assert anonymous.recv(1) == b""
                    client, _, uid = login(port, identity.issue_ticket(*role))
                    with client:
                        client.sendall(encode(UNKNOWN, b"", 11))
                        _, scene = join_after_intro(client)
                        assert scene.data.scene_id == 9999
                        client.sendall(encode(UNKNOWN, b"hello", 12) + ping(13))
                        assert pb.PlayerPingRsp.FromString(expect(client, MsgId.PlayerPingRsp, 13)).client_time_ms == 13
                        assert call(client, "GetExpressAddress", 14).status == pb.StatusCode_FAIL
                        change = call(client, "ChangeSceneChannel", 15, scene_id=2)
                        assert change.status == pb.StatusCode_OK and change.scene_id == 2
                        assert next_msg(client, MsgId.SceneDataNotice, pb.SceneDataNotice).data.scene_id == 2
                        payload = b"native" * 1024
                        client.sendall(encode(ECHO, b"bad", 16) + encode(ECHO, b"large", 17)
                                       + encode(ECHO, payload, 18) + encode(PREFIX, b"B", 19) + ping(20))
                        if enabled:
                            assert expect(client, ECHO_RSP, 18) == struct.pack("!IIII", uid, 2, change.channel_id, 18) + payload
                            assert expect(client, PREFIX_RSP, 19) == b"MB"
                        assert pb.PlayerPingRsp.FromString(expect(client, MsgId.PlayerPingRsp, 20)).client_time_ms == 20
                        put = call(client, "SetArchiveInfo", 21, key="mod.native", value="ok")
                        assert put.status == pb.StatusCode_OK
                        assert call(client, "GetArchiveInfo", 22, key="mod.native").value == "ok"
                        if enabled:
                            waiter, _, second = login(port, identity.issue_ticket(*identity.create_profile("模组等待")))
                            healthy, _, _ = login(port, identity.issue_ticket(*identity.create_profile("原生玩家")))
                            with waiter, healthy:
                                join_after_intro(waiter)
                                join_after_intro(healthy)
                                healthy.settimeout(3)
                                client.sendall(encode(ECHO, b"block", 31))
                                try:
                                    deadline = monotonic() + 3
                                    while not (state / str(uid)).is_file():
                                        assert monotonic() < deadline, "Callback never entered"
                                        sleep(0.01)
                                    waiter.sendall(encode(ECHO, b"block", 32))
                                    assert call(healthy, "SetArchiveInfo", 33, key="during.mod", value="ok").status == pb.StatusCode_OK
                                    assert call(healthy, "GetArchiveInfo", 34, key="during.mod").value == "ok"
                                    assert call(healthy, "PlayerPing", 35, client_time_ms=350).client_time_ms == 350
                                    assert not (state / str(second)).is_file(), "Second callback ran over its concurrency limit"
                                finally:
                                    (state / "release").touch()
                                assert expect(client, ECHO_RSP, 31) == b"completed"
                                assert expect(waiter, ECHO_RSP, 32) == b"completed"
                                assert (state / str(second)).is_file()
                print(f"PASS {mode} installed={enabled}: native authentication, unknown IDs, fail status, scene switch, FIFO and preferences",
                      flush=True)


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--build-dir", type=Path, default=ROOT / "target" / "release")
    cli.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    args = cli.parse_args()
    run(args.build_dir.resolve(), args.legacy.resolve())
