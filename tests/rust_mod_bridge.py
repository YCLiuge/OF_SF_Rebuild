"""Exercise native and Launcher opt-in, the Windows pipe, player WebSocket and PostgreSQL."""
from argparse import ArgumentParser
from contextlib import ExitStack, closing
import csv
from hashlib import file_digest
from http.client import HTTPConnection
from itertools import count
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import socket
import ssl
import struct
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Event
from time import monotonic, sleep, time_ns
from urllib.parse import urlsplit, urlunsplit
from uuid import uuid4

from archive_retirement import ROOT, connection
from archive_roundtrip import of_rebuild, test_ports
from websockets.sync.client import ClientConnection, connect
import win32file
import win32pipe


class OrderedHandshake(ClientConnection):
    """Start reading after the HTTP upgrade request has left the TLS socket."""

    def __init__(self, *args, **kwargs):
        self.request_sent = Event()
        super().__init__(*args, **kwargs)

    def recv_events(self):
        # On Windows a background OpenSSL read of TLS 1.3 session tickets can
        # race the first write. Keep both gateways' real TLS settings intact.
        self.request_sent.wait(timeout=10)
        super().recv_events()

    def send_data(self):
        try:
            super().send_data()
        finally:
            self.request_sent.set()


def run(game_exe, mod_exe, legacy, protoc, tls=False, service_fixture_root=None, relay_ingress=None,
        android_relay=False, pc_relay=False):
    base = os.environ["OFSF_DATABASE_URL"]
    assert urlsplit(base).hostname == "127.0.0.1", "use an isolated local PostgreSQL database"
    sid = next(csv.reader([subprocess.check_output(
        ["whoami", "/user", "/fo", "csv", "/nh"], text=True
    ).strip()]))[1]
    fixture = "mod_bridge_" + uuid4().hex
    dsn = urlunsplit(urlsplit(base)._replace(path="/" + fixture))
    pipe = rf"\\.\pipe\{fixture}"
    (game, http, ws_port, public, realtime_port, content_port, restored_rt,
     restored_content, old_gateway, manager) = test_ports(10)
    sequence = count(10001)
    of_rebuild.load_legacy(legacy)
    sys.path.insert(0, str(legacy / "tests"))
    from test_game_realm import MsgId, encode, join_after_intro, login, pb, receive
    tls_context = None

    def open_tls(route, port=public):
        sock = socket.create_connection(("127.0.0.1", port), timeout=15)
        try:
            secure = tls_context.wrap_socket(sock, server_hostname="localhost")
            if route is not None:
                secure.sendall(f"OF-SF/1 {route}\n".encode("ascii"))
            return secure
        except BaseException:
            sock.close()
            raise

    def wait(proc, port, log):
        deadline = monotonic() + 60
        while True:
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=.2):
                    return
            except OSError:
                if proc.poll() is not None or monotonic() >= deadline:
                    raise RuntimeError(f"{log.stem} failed to start (exit={proc.poll()})")
                sleep(.05)

    def recv_native(stream, number, cls, packet=None):
        for _ in range(350):
            header, raw = receive(stream)
            if header.msg_id == number and (packet is None or header.packet_id == packet):
                return cls.FromString(raw)
        raise AssertionError(number)

    def game_call(stream, number, request, response_number, response):
        packet = next(sequence)
        stream.sendall(encode(number, request.SerializeToString(), packet))
        return recv_native(stream, response_number, response, packet)

    def post(action, expected=(200, 201), account_port=public, direct=False, **values):
        with closing(HTTPConnection("127.0.0.1", http, timeout=10)) as operator:
            if tls:
                operator.sock = open_tls(None if direct else "ACCOUNT", account_port)
            operator.request("POST", "/local/v1/accounts/" + action, json.dumps(values),
                             {"Content-Type": "application/json"})
            raw = operator.getresponse()
            assert raw.status in expected, (action, raw.status)
            body = raw.read()
            return json.loads(body) if body else None

    def key():
        raw = bytearray((time_ns() // 1_000_000).to_bytes(6, "big") + secrets.token_bytes(10))
        raw[6] = raw[6] & 0x0f | 0x70
        raw[8] = raw[8] & 0x3f | 0x80
        return bytes(raw)

    with ExitStack() as stack:
        files = Path(stack.enter_context(TemporaryDirectory(dir=service_fixture_root)))
        if android_relay:
            assert tls and relay_ingress and not service_fixture_root
            probe = ROOT / "tests/android_relay/AndroidRelay.csproj"
            lib = ROOT.parent / "OF_SF_Launcher/android/game_mod/lib"
            android = files / "probe"
            # Build before acquiring any one-use tickets or opening game sessions.
            build = dict(os.environ, DOTNET_CLI_HOME=str(files), APPDATA=str(files),
                         DOTNET_CLI_TELEMETRY_OPTOUT="1", DOTNET_ADD_GLOBAL_TOOLS_TO_PATH="0",
                         DOTNET_NOLOGO="1")
            build.pop("OFSF_DATABASE_URL", None)
            subprocess.run(["dotnet", "build", str(probe), "-c", "Release", "--source", str(lib),
                            "--artifacts-path", str(files / "artifacts"), "--output", str(android),
                            "-p:UseSharedCompilation=false", "--verbosity", "quiet"],
                           check=True, env=build, timeout=90)
            if pc_relay:
                from pc_relay_probe import build_pc_probe
                desktop = build_pc_probe(ROOT, files, build)
        proto = ROOT / "crates/mod-protocol/proto"
        subprocess.run([protoc, f"--proto_path={proto}", f"--python_out={files}",
                        "mod-extension-v1.proto", "mod-player-v1.proto"], check=True)
        sys.path.insert(0, str(files))
        stack.callback(sys.path.remove, str(files))
        import mod_extension_v1_pb2 as ipc
        import mod_player_v1_pb2 as player

        admin = stack.enter_context(connection(base))
        admin("CREATE DATABASE " + fixture)
        stack.callback(admin, "DROP DATABASE " + fixture + " WITH (FORCE)")
        query = stack.enter_context(connection(dsn))
        env = dict(os.environ, OFSF_DATABASE_URL=dsn, OF_ACCOUNT_REGISTRATION="open",
                   OFSF_MOD_PIPE=pipe, OFSF_MOD_REALM=fixture, OFSF_MOD_MODULE="test-module",
                   OFSF_MOD_SERVICE_SID=sid, OFSF_MOD_GAME_SID=sid,
                   OFSF_MOD_CAPABILITIES="chat.public.send,scene.members.watch,chat.public.watch")
        with open(game_exe, "rb") as binary:
            env.update(OFSF_MOD_GAME_EXE=game_exe, OFSF_MOD_GAME_SHA256=file_digest(binary, "sha256").hexdigest())
        game_args = [game_exe, "--resources", str(legacy / "resources"), "--pg-connections", "4",
                     "--game", f"127.0.0.1:{game}", "--http", f"127.0.0.1:{http}"]
        if tls:
            from test_native_player_gateway import certificates

            certs = certificates(files)
            assert certs, "OpenSSL is required for local TLS fixtures"
            tls_context = ssl.create_default_context(cafile=certs / "ca.pem")
            game_args.extend(["--tls-listen", f"127.0.0.1:{public}", "--cert", str(certs / "server.pem"),
                              "--key", str(certs / "server.key")])
            env.update(OFSF_MOD_PUBLIC_REALTIME_TARGET=f"127.0.0.1:{ws_port}",
                       OFSF_MOD_PUBLIC_CONTENT_TARGET="")

        def start(name, args, port, environment=env):
            path = files / (name + ".log")
            with path.open("wb") as log:
                proc = subprocess.Popen(args, env=environment, stdout=log, stderr=subprocess.STDOUT)

            def stop():
                if proc.poll() is None:
                    proc.terminate()
                    proc.wait(timeout=15)

            stack.callback(stop)
            wait(proc, port, path)
            return stop

        if service_fixture_root:
            transition = start_scoped_services(
                stack, files, env, game_args, mod_exe, public, ws_port,
                (realtime_port, content_port, restored_rt, restored_content),
            )
        else:
            game_env = env.copy()
            if relay_ingress:
                owner = secrets.token_urlsafe(32)
                game_env.update(OF_ADMIN_PORT=str(manager), OF_ADMIN_TOKEN=owner)
            start("game", game_args, public if tls else http, game_env)
            tcp_relay = restored_rt if relay_ingress else 0
            stop_mod = start("mod", [mod_exe, "realtime", "--listen", f"127.0.0.1:{tcp_relay}",
                                     "--ws-listen", f"127.0.0.1:{ws_port}"], ws_port)
        if tls and not service_fixture_root:
            # Assemble the legacy adapter in the disposable directory, never touch the source
            # or a deployed listener. This also installs the production mod-bind allow-list.
            adapter = ROOT / "compat/mod-ingress"
            sys.path.insert(0, str(adapter))
            stack.callback(sys.path.remove, str(adapter))
            from stage_player_gateway import stage
            (files / "player_gateway.py").write_bytes(stage((legacy / "app/player_gateway.py").read_bytes()))
            shutil.copyfile(adapter / "player_gateway_mod.py", files / "player_gateway_mod.py")
            ingress = ""
            if relay_ingress:
                ingress = f"127.0.0.1:{realtime_port}"
                start("mod-ingress", [str(relay_ingress), "--listen", ingress], realtime_port)
            legacy_key = query("SELECT encode(key,'hex') FROM of_native_gateway_key")[0]
            start("old-gateway", [sys.executable, "-B", "-c", """
import asyncio
import os
import sys
from pathlib import Path
sys.path[:0] = sys.argv[1:4]
import player_gateway

async def main():
    http, game, port = map(int, sys.argv[4:7])
    gate = player_gateway.Gate(http, game, 32, bytes.fromhex(os.environ["OFSF_TEST_GATEWAY_KEY"]))
    tls = player_gateway.tls(Path(sys.argv[7]), Path(sys.argv[8]))
    async with await player_gateway.listen(gate, "127.0.0.1", port, tls) as server:
        await server.serve_forever()

asyncio.run(main())
""", str(files), str(legacy / "app"), str(legacy / "app/upstream"),
                 str(http), str(game),
                 str(old_gateway), str(certs / "server.pem"), str(certs / "server.key")],
                  old_gateway, dict(env, OFSF_TEST_GATEWAY_KEY=legacy_key, OFSF_MOD_PUBLIC_INGRESS=ingress))

        def grant_for(name):
            profile = post("register", username="mod-" + name, nickname="模组" + name,
                           password=secrets.token_urlsafe(24))
            return post("launch", slot=profile["slot"], ticket=profile["ticket"])

        channels, nicknames = {}, {}

        def native(grant):
            if tls:
                stream = stack.enter_context(closing(open_tls("GAME")))
                verification = game_call(stream, 1001, pb.VerifyLoginTokenReq(login_token=grant["ticket"]),
                                         1002, pb.VerifyLoginTokenRsp)
                assert verification.status == 1 and verification.user_id
                logged = game_call(stream, 1003, pb.PlayerLoginReq(resource_version="5000-01-01-00-00-00"),
                                   1004, pb.PlayerLoginRsp)
                assert logged.status == 1
                uid = verification.user_id
            else:
                stream, _, uid = login(game, grant["ticket"])
                stack.enter_context(closing(stream))
            main, plaza = join_after_intro(stream)
            nicknames[uid] = main.player_name
            channels[uid] = (plaza.data.channel_id, plaza.data.channel_label)
            return stream, uid

        grant_a, grant_b = grant_for("Alice"), grant_for("Bob")
        control = {"slot": grant_a["slot"], "resume": grant_a["resume"], "module_id": "test-module"}
        assert post("mod-bind", expected=(409,), **control)["error"] == "game_session_inactive"
        a, author = native(grant_a)
        b, bob = native(grant_b)
        assert post("mod-bind", expected=(401,), **(control | {"slot": grant_b["slot"]}))["error"] == "invalid_credentials"
        assert post("mod-bind", expected=(401,), **(control | {"resume": grant_a["ticket"]}))["error"] == "invalid_credentials"
        assert post("mod-bind", expected=(403,), **(control | {"module_id": "other-module"}))["error"] == "mod_permission_denied"
        assert post("mod-bind", expected=(400,), **(control | {"role_uid": bob}))["error"] == "invalid_request"

        def ticket(stream=a, requested=(ipc.CAPABILITY_CHAT_PUBLIC_SEND,)):
            reply = game_call(stream, 61510, ipc.RequestRoleBindTicket(
                module_id="test-module", requested=requested
            ), 61511, ipc.RoleBindTicketReply)
            assert reply.HasField("ticket") and len(reply.ticket.ticket) == 32
            return reply.ticket.ticket

        def session(port=public):
            if tls:
                ordered = os.name == "nt" and os.environ.get("OFSF_TEST_PARALLEL_TLS_HANDSHAKE") != "1"
                return connect(f"wss://localhost:{port}/mod/v1/session", ssl=tls_context,
                               create_connection=OrderedHandshake if ordered else ClientConnection,
                               subprotocols=["ofsf.mod.player.v1"], compression=None, close_timeout=2)
            return connect(f"ws://127.0.0.1:{ws_port}/mod/v1/session",
                           subprotocols=["ofsf.mod.player.v1"], compression=None)

        def receive_player(ws):
            return player.ServerMessage.FromString(ws.recv(timeout=10))

        def bind(ws, secret):
            ws.send(player.ClientMessage(request_id=1, bind=player.Bind(ticket=secret)).SerializeToString())
            return receive_player(ws).reply

        def send(ws, request_id, scope, command_id):
            ws.send(player.ClientMessage(request_id=request_id, send_public_chat=player.SendPublicChat(
                expected_scope=scope, command_id=command_id, text="公聊管道核验"
            )).SerializeToString())

        if tls and not service_fixture_root:
            post("mod-bind", expected=(404,), account_port=old_gateway, direct=True, **control)
            post("mod-other", expected=(404,), account_port=old_gateway, **control)
        # The WebSocket listener starts independently of the game pipe. Wait for a
        # definitive IPC response without consuming or retrying a real one-use ticket.
        deadline = monotonic() + 10
        while True:
            with session() as probe:
                code = bind(probe, bytes(32)).failure.code
            if code != player.ERROR_CODE_UNAVAILABLE:
                assert code == player.ERROR_CODE_BIND_REQUIRED, code
                break
            assert monotonic() < deadline, "Mod game pipe not ready"
            sleep(.2)
        broker_port = old_gateway if tls and not service_fixture_root else public
        launcher_ticket = post("mod-bind", account_port=broker_port, **control)
        assert launcher_ticket["expires_in_ms"] == 30_000
        active_epoch = query(f"SELECT epoch FROM of_native_players WHERE uid={author}")[0]
        assert active_epoch.isdigit() and int(active_epoch) > 0
        assert launcher_ticket["session_generation"] == active_epoch
        assert re.fullmatch(r"[0-9a-f]{64}", launcher_ticket["ticket"])
        secret = bytes.fromhex(launcher_ticket["ticket"])
        with session() as ws:
            bound = bind(ws, secret)
            assert bound.HasField("bound"), bound
            original = next(s for s in bound.bound.scopes if s.kind == player.PUBLIC_CHAT_KIND_WORLD)
            with session() as replay:
                refused = bind(replay, secret)
                assert refused.failure.code == player.ERROR_CODE_BIND_REQUIRED
            command_id = key()
            send(ws, 2, original, command_id)
            notice = recv_native(b, 1936, pb.ChatMsgNotice)
            assert (notice.type, notice.msg.player_id, notice.msg.text) == (1, author, "公聊管道核验")
            # The player never applies the reply to this WebSocket request.

        response = game_call(a, 1930, pb.ChangeChatChannelReq(channel_id=2), 1931, pb.ChangeChatChannelRsp)
        assert response.status == 1
        with session() as ws:
            rebind = bind(ws, ticket())
            assert rebind.HasField("bound"), rebind
            world = next(s for s in rebind.bound.scopes if s.kind == player.PUBLIC_CHAT_KIND_WORLD)
            assert world.channel_id == 2 and world.access_generation != original.access_generation
            send(ws, 2, original, command_id)
            receipt = receive_player(ws).reply.chat_receipt
            assert receipt.command_id == command_id and receipt.message_id > 0
            send(ws, 3, original, key())
            assert receive_player(ws).reply.failure.code == player.ERROR_CODE_SCOPE_CHANGED
            assert post("mod-revoke", account_port=broker_port, **control) == {"revoked": True}
            assert receive_player(ws).binding_invalidated.reason.code == player.ERROR_CODE_BIND_REQUIRED
            assert query(f"SELECT seq FROM of_native_messages WHERE sender={author} AND origin_module='test-module'") == [str(receipt.message_id)]

        if relay_ingress:
            from rust_mod_relay import check_role_binding_compatibility, exercise
            check_role_binding_compatibility(ipc)

            def mute(active):
                body = {"account_ref": control["slot"]}
                if active:
                    body.update(reason="isolated relay fixture", duration_seconds=300)
                operation = "accounts.mute" if active else "accounts.unmute"
                with closing(HTTPConnection("127.0.0.1", manager, timeout=8)) as client:
                    client.request("POST", "/admin/v1/operations/" + operation, json.dumps(body),
                                   {"Content-Type": "application/json", "Authorization": "Bearer " + owner})
                    response = client.getresponse()
                    assert response.status == 200, (operation, response.status)
                    reply = json.loads(response.read())
                    assert reply["ok"] and reply["result"]["muted"] == active

            def move(label, scene=9999, stream=b):
                changed = game_call(stream, MsgId.ChangeSceneChannelReq,
                                    pb.ChangeSceneChannelReq(scene_id=scene, channel_label=label),
                                    MsgId.ChangeSceneChannelRsp, pb.ChangeSceneChannelRsp)
                assert changed.status == pb.StatusCode_OK
                current = recv_native(stream, MsgId.SceneDataNotice, pb.SceneDataNotice)
                assert current.data.scene_id == scene and current.data.channel_id == changed.channel_id
                return current.data.channel_id

            def social(action):
                # All player-driven relationship changes go through the native game socket.
                def rpc(stream, command, **values):
                    req, rsp = command + "Req", command + "Rsp"
                    result = game_call(stream, getattr(MsgId, req), getattr(pb, req)(**values),
                                       getattr(MsgId, rsp), getattr(pb, rsp))
                    assert result.status == pb.StatusCode_OK, (command, result.status)
                    return result

                if action in ("request", "befriend"):
                    rpc(a, "FriendAdd", player_id=bob)
                if action in ("accept", "befriend"):
                    rpc(b, "FriendHandle", player_id=author, is_agree=True)
                elif action == "delete":
                    rpc(a, "FriendDel", player_id=bob)
                elif action in ("block", "unblock"):
                    rpc(b, "FriendBlack", player_id=author, is_remove=action == "unblock")
                elif action in ("rename", "restore"):
                    name = "改名乙" if action == "rename" else nicknames[bob]
                    assert rpc(b, "ChangeNickName", nick_name=name).nick_name == name
                elif action in ("one_sided", "repair"):
                    # A legacy partial friendship cannot be created via the current native API.
                    status = 1 if action == "one_sided" else 2
                    query(f"UPDATE of_native_friends SET status={status} WHERE owner={bob} AND other_uid={author}")
                else:
                    assert action == "request"
                expected = {"request": ["1"], "one_sided": ["1", "2"], "block": ["3"],
                            "delete": [], "unblock": []}.get(action, ["2", "2"])
                assert query(f"SELECT status FROM of_native_friends WHERE (owner,other_uid) IN "
                             f"(({author},{bob}),({bob},{author})) ORDER BY status") == expected, action

            other = dict(slot=grant_b["slot"], resume=grant_b["resume"], module_id="test-module")
            names = nicknames[author], nicknames[bob]
            assert names == ("模组Alice", "模组Bob")
            assert channels[author][0] == channels[bob][0] > 0
            exercise(player, session, post, bind, public, old_gateway, control, other, channels[bob],
                     move, social, names, tcp_relay, (author, bob), mute)
            if android_relay:
                from hashlib import sha256
                cert = ssl.PEM_cert_to_DER_cert((certs / "server.pem").read_text(encoding="ascii"))
                probe_input = {"pin": sha256(cert).hexdigest(), "physical": channels[bob][0], "names": names,
                               "rust": dict(control, port=public), "compat": dict(other, port=old_gateway)}
                result = subprocess.run(["dotnet", str(android / "AndroidRelay.dll")],
                                        input=json.dumps(probe_input).encode(), capture_output=True,
                                        env=build, timeout=40)
                if result.returncode:
                    detail = result.stderr.decode("ascii", "replace").strip()
                    if not re.fullmatch(r"FAIL [a-zA-Z -]+ \([a-zA-Z0-9]+\)", detail):
                        detail = "Android relay probe failed"
                    raise RuntimeError(detail)
                assert result.stdout.strip() == b"PASS Android relay"
                print("PASS Android RealmRelayEndpoint + RealmRelayStream + Chat.Client on both TLS gateways, BOARD, emoji and channel denial")
                if pc_relay:
                    from pc_relay_probe import exercise as cross_relay
                    cross_relay(desktop, android / "AndroidRelay.dll", build, post, move,
                                lambda label, scene=9999: move(label, scene, a), social, names,
                                *channels[bob], probe_input["pin"], public, old_gateway, control, other)

        if service_fixture_root:
            try:
                handle = win32file.CreateFile(pipe, 0xC0000000, 0, None, win32file.OPEN_EXISTING,
                                              0x00110000, None)
            except win32file.error as error:
                assert error.winerror == 5, error
            else:
                win32file.CloseHandle(handle)
                raise AssertionError("a caller outside the dedicated SCM SID opened the pipe")
            transition()
            print("PASS verified WSS, native TLS, Launcher opt-in and revocation, dedicated Game task and SCM tokens, unrelated caller rejected, both legacy port cutovers and rollbacks")
            return

        # Exercise the IPC-only subscriptions directly as the registered host.
        # The public player WebSocket has no room or history read operation.
        stop_mod()

        def read_exact(n):
            deadline = monotonic() + 10
            result = bytearray()
            while len(result) < n:
                _, available, _ = win32pipe.PeekNamedPipe(handle, 0)
                if available == 0:
                    assert monotonic() < deadline, "timed out reading local IPC"
                    sleep(.01)
                    continue
                result.extend(win32file.ReadFile(handle, min(available, n - len(result)))[1])
            return result

        def receive_ipc():
            n, = struct.unpack(">I", read_exact(4))
            assert 1 <= n <= 256 * 1024
            return ipc.ServerFrame.FromString(bytes(read_exact(n)))

        def pipe_call(**body):
            id = next(ipc_ids)
            message = ipc.ClientFrame(request_id=id, **body).SerializeToString()
            win32file.WriteFile(handle, struct.pack(">I", len(message)) + message)
            result = receive_ipc().reply
            assert result.request_id == id
            return result

        # The old instance can still drain during the process handoff. Allow
        # one listener retry interval (10 s). Never replay tickets or commands.
        deadline = monotonic() + 15
        while True:
            try:
                win32pipe.WaitNamedPipe(pipe, max(1, int(1000 * (deadline - monotonic()))))
                handle = win32file.CreateFile(pipe, 0xC0000000, 0, None, win32file.OPEN_EXISTING,
                                              0x00110000, None)
            except win32file.error as error:
                if error.winerror not in (2, 231) or monotonic() >= deadline:
                    raise
                sleep(.05)
                continue
            ipc_ids = count(1)
            try:
                welcome = pipe_call(hello=ipc.Hello(major_version=1, expected_realm_id=fixture))
            except win32file.error as error:
                handle.Close()
                if error.winerror not in (109, 232, 233) or monotonic() >= deadline:
                    raise
                sleep(.05)
                continue
            except BaseException:
                handle.Close()
                raise
            stack.callback(handle.Close)
            assert welcome.HasField("welcome")
            break
        read_caps = (ipc.CAPABILITY_SCENE_MEMBERS_WATCH, ipc.CAPABILITY_CHAT_PUBLIC_WATCH)
        first = pipe_call(bind_role=ipc.BindRole(ticket=ticket(a, read_caps))).role_binding
        second = pipe_call(bind_role=ipc.BindRole(ticket=ticket(b, read_caps))).role_binding
        assert not first.public_chat_send_scopes and not second.public_chat_send_scopes
        assert (first.role_uid, second.role_uid) == (author, bob)
        check = ipc.CheckRelaySpeech(binding_id=first.binding_id, channel_id=channels[author][0],
                                     access_generation=1, fingerprint=bytes(32))
        assert pipe_call(check_relay_speech=check).failure.code == ipc.ERROR_CODE_PERMISSION_DENIED
        check.fingerprint = bytes(31)
        assert pipe_call(check_relay_speech=check).failure.code == ipc.ERROR_CODE_INVALID_ARGUMENT
        snapshot = pipe_call(watch_room=ipc.WatchRoom(binding_id=first.binding_id)).room_watch_started
        assert {m.role_uid for m in snapshot.snapshot.members} == {author, bob}
        shared = pipe_call(watch_room=ipc.WatchRoom(binding_id=second.binding_id)).room_watch_started
        assert shared.feed_id == snapshot.feed_id and not shared.HasField("snapshot")
        assert shared.watch_id != snapshot.watch_id and shared.access_generation != snapshot.access_generation
        transcript = pipe_call(watch_public_chat=ipc.WatchPublicChat(
            binding_id=second.binding_id, kind=ipc.PUBLIC_CHAT_KIND_WORLD
        )).chat_watch_started
        assert [m.origin_module_id for m in transcript.snapshot.messages] == ["test-module"]
        revoked = game_call(a, 61512, ipc.RevokeRoleBindConsent(module_id="test-module"),
                            61513, ipc.RoleBindConsentRevoked)
        assert revoked.HasField("revoked")
        assert receive_ipc().binding_scope_update.HasField("ended")
        ended = receive_ipc().event
        assert ended.watch_id == snapshot.watch_id and ended.HasField("ended")
        carol, new_member = native(grant_for("Carol"))
        joined = receive_ipc().event
        assert joined.feed_id == shared.feed_id and joined.member_changed.member.role_uid == new_member
        sender = pipe_call(bind_role=ipc.BindRole(ticket=ticket(carol))).role_binding
        nearby = next(s for s in sender.public_chat_send_scopes
                      if s.stream.kind == ipc.PUBLIC_CHAT_KIND_NEARBY)
        # Neither a different physical room nor a stale access generation may
        # spend the sender's quota. The matching grant must still work.
        for room, generation in ((0, nearby.access_generation), (nearby.stream.channel_id, 0),
                                 (nearby.stream.channel_id, nearby.access_generation)):
            check = ipc.CheckRelaySpeech(binding_id=sender.binding_id, channel_id=room,
                                         access_generation=generation, fingerprint=bytes(32))
            reply = pipe_call(check_relay_speech=check)
            if room and generation:
                assert reply.HasField("relay_speech_allowed")
            else:
                assert reply.failure.code == ipc.ERROR_CODE_SCOPE_CHANGED
        native_text = "原生公聊投影核验"
        assert game_call(b, 1933, pb.SendChatMsgReq(type=1, text=native_text),
                         1934, pb.SendChatMsgRsp).status == 1
        committed = receive_ipc().event
        assert committed.feed_id == transcript.feed_id and committed.public_chat_committed.text == native_text
        assert committed.public_chat_committed.origin_module_id == ""

        a.close()
        deadline = monotonic() + 8
        while True:
            try:
                resumed = post("launch", slot=control["slot"], resume=control["resume"])
                break
            except AssertionError as error:
                assert error.args == (("launch", 409),) and monotonic() < deadline, error
                sleep(.05)
        assert post("mod-bind", expected=(401,), **control)["error"] == "invalid_credentials"
        updated = control | {"resume": resumed["resume"]}
        assert post("mod-bind", expected=(409,), **updated)["error"] == "game_session_inactive"
        _, restored_author = native(resumed)
        assert restored_author == author
        assert post("mod-bind", **updated)["session_generation"] != launcher_ticket["session_generation"]

    transport = "verified WSS, native TLS and both ACCOUNT gateways" if tls else "loopback WebSocket and native TCP"
    print(f"PASS {transport}, Launcher and native consent, Windows IPC, shared room and chat feeds, retry, reconnect and revocation")


def start_scoped_services(stack, files, env, game_args, mod_exe, public, ws_port, ports):
    """Run the actual Task Scheduler and SCM workers with distinct test principals."""
    test_id = uuid4().hex[:12]
    game_task = "OFSFModGameTest" + test_id
    realtime = "OFSFModRealtimeTest" + test_id
    content = "OFSFModContentTest" + test_id
    pwsh = str(Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe")
    script = ROOT / "tools/windows/Manage-ModServices.ps1"
    sc = shutil.which("sc.exe")
    tasks = shutil.which("schtasks.exe")
    assert sc and tasks

    def invoke(args):
        result = subprocess.run(args, capture_output=True, text=True, encoding="utf-8",
                                errors="replace", timeout=60)
        if result.returncode:
            raise RuntimeError(result.stderr + result.stdout)
        return result.stdout

    def ps(commands):
        return invoke([pwsh, "-NoProfile", "-NonInteractive", "-Command",
                       "$ErrorActionPreference='Stop';" + commands])

    def dedicated(name, prefix, args):
        raw = invoke(args)
        match = re.search(rf"{prefix}(?:-[0-9]+){{5}}\b", raw)
        assert match is not None, (name, raw)
        return match.group()

    worker_sid = dedicated(realtime, "S-1-5-80", [sc, "showsid", realtime])
    public_names = ["OFSF_DATABASE_URL", "OF_ACCOUNT_REGISTRATION", "OFSF_MOD_PIPE", "OFSF_MOD_REALM",
                    "OFSF_MOD_MODULE", "OFSF_MOD_CAPABILITIES", "OFSF_MOD_PUBLIC_REALTIME_TARGET",
                    "OFSF_MOD_PUBLIC_CONTENT_TARGET"]
    parameters = {name: env[name] for name in public_names}
    parameters["OFSF_MOD_SERVICE_SID"] = worker_sid
    (files / "game.json").write_text(json.dumps({"args": game_args, "env": parameters}), encoding="utf-8")
    wrapper = files / "game.ps1"
    wrapper.write_text("""
$ErrorActionPreference = 'Stop'
$configuration = Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'game.json') | ConvertFrom-Json
foreach ($item in $configuration.env.PSObject.Properties) { [Environment]::SetEnvironmentVariable($item.Name,[string]$item.Value) }
$exe = $configuration.args[0]
$gameArgs = $configuration.args[1..($configuration.args.Count-1)]
& $exe @gameArgs *> (Join-Path $PSScriptRoot 'game.log')
exit $LASTEXITCODE
""", encoding="utf-8")
    assert "'" not in str(wrapper) and "'" not in pwsh
    ps(f"$p=New-ScheduledTaskPrincipal -UserId 'NT AUTHORITY\\LocalService' -LogonType ServiceAccount "
       f"-ProcessTokenSidType Unrestricted; $a=New-ScheduledTaskAction -Execute '{pwsh}' "
       f"""-Argument '-NoProfile -NonInteractive -File "{wrapper}"'; """
       f"Register-ScheduledTask -TaskName '{game_task}' -Action $a -Principal $p | Out-Null")

    def remove_game():
        ps(f"Stop-ScheduledTask -TaskName '{game_task}' -ErrorAction SilentlyContinue;"
           f"Unregister-ScheduledTask -TaskName '{game_task}' -Confirm:$false")

    stack.callback(remove_game)
    game_sid = dedicated(game_task, "S-1-5-87", [tasks, "/ShowSid", "/TN", "\\" + game_task])
    invoke(["icacls.exe", files, "/grant", f"*{game_sid}:(OI)(CI)(M)"])
    ps(f"Start-ScheduledTask -TaskName '{game_task}'")
    deadline = monotonic() + 45
    while True:
        try:
            with socket.create_connection(("127.0.0.1", public), timeout=.2):
                break
        except OSError:
            if monotonic() >= deadline:
                log = files / "game.log"
                detail = log.read_text(encoding="utf-16", errors="replace") if log.exists() else ps(
                    f"Get-ScheduledTaskInfo -TaskName '{game_task}' | Format-List LastTaskResult,LastRunTime"
                )
                raise RuntimeError(detail)
            sleep(.1)

    legacy = files / "test-legacy"
    legacy.mkdir()
    (legacy / "version.json").write_bytes(b'{"version":"isolated-scm-fixture"}')
    old_content = files / "old-content"
    shutil.copytree(legacy, old_content / "legacy")
    invoke([mod_exe, "index-legacy", "--release-root", old_content])
    old_tasks = {}
    old_wrappers = {}
    for role, port in zip(("realtime", "content"), ports[2:]):
        name = "OFSFModOld" + role + test_id
        old_tasks[role] = name
        entry = files / (role + "-old.ps1")
        old_wrappers[role] = entry
        command = f"& '{mod_exe}' {role} --listen '127.0.0.1:{port}'"
        if role == "content":
            command += f" --release-root '{old_content}'"
        command += f" *> (Join-Path $PSScriptRoot '{role}-old.log')"
        entry.write_text(command + "\nexit $LASTEXITCODE\n", encoding="utf-8")
        ps(f"$p=New-ScheduledTaskPrincipal -UserId 'NT AUTHORITY\\LocalService' -LogonType ServiceAccount "
           f"-ProcessTokenSidType Unrestricted; $a=New-ScheduledTaskAction -Execute '{pwsh}' "
           f"""-Argument '-NoProfile -NonInteractive -File "{entry}"'; """
           f"Register-ScheduledTask -TaskName '{name}' -Action $a -Principal $p | Out-Null")
        stack.callback(ps, f"Stop-ScheduledTask -TaskName '{name}' -ErrorAction SilentlyContinue;"
                           f"Unregister-ScheduledTask -TaskName '{name}' -Confirm:$false")
        old_sid = dedicated(name, "S-1-5-87", [tasks, "/ShowSid", "/TN", "\\" + name])
        invoke(["icacls.exe", files, "/grant", f"*{old_sid}:(OI)(CI)(M)"])

    config = files / "scm.json"
    with Path(mod_exe).open("rb") as binary:
        mod_hash = file_digest(binary, "sha256").hexdigest()
    config.write_text(json.dumps({
        "schema": 1, "installRoot": str(files / "workers"), "binary": mod_exe,
        "binarySha256": mod_hash,
        "legacySource": str(legacy), "contentService": content, "realtimeService": realtime,
        "realtimePreview": f"127.0.0.1:{ports[0]}", "contentPreview": f"127.0.0.1:{ports[1]}",
        "realtimePublic": f"127.0.0.1:{ports[2]}", "contentPublic": f"127.0.0.1:{ports[3]}",
        "realtimeWs": f"127.0.0.1:{ws_port}", "pipe": env["OFSF_MOD_PIPE"], "realm": env["OFSF_MOD_REALM"],
        "module": env["OFSF_MOD_MODULE"], "gameTaskSid": game_sid, "gameTask": "\\" + game_task,
        "gameExe": game_args[0], "gameExeSha256": env["OFSF_MOD_GAME_SHA256"],
        **{role + "LegacyTask": "\\" + name for role, name in old_tasks.items()},
        **{role + "LegacyAction": str(path) for role, path in old_wrappers.items()},
    }), encoding="utf-8")
    ops = [pwsh, "-NoProfile", "-NonInteractive", "-File", script, "-Config", config, "-Action"]
    invoke([*ops, "Plan"])
    invoke([*ops, "Prepare"])
    invoke([*ops, "Install"])
    for role, name in (("realtime", realtime), ("content", content)):
        stack.callback(ps, f"Stop-Service -Name '{name}' -ErrorAction SilentlyContinue;"
                           f"& sc.exe delete '{name}' | Out-Null; if($LASTEXITCODE){{exit $LASTEXITCODE}}")
        invoke([*ops, "Probe", "-Role", role])

    def transition():
        for role, port in zip(("realtime", "content"), ports[2:]):
            old = old_tasks[role]
            ps(f"Start-ScheduledTask -TaskName '{old}'")
            deadline = monotonic() + 15
            while True:
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=.2):
                        break
                except OSError:
                    if monotonic() >= deadline:
                        log = files / (role + "-old.log")
                        detail = log.read_text(encoding="utf-16", errors="replace") if log.exists() else ps(
                            f"Get-ScheduledTaskInfo -TaskName '{old}' | Format-List"
                        )
                        raise RuntimeError(f"{role} test legacy task did not start: {detail}")
                    sleep(.1)
            try:
                invoke([*ops, "Cutover", "-Role", role])
                assert ps(f"(Get-ScheduledTask -TaskName '{old}').Settings.Enabled").strip() == "False"
                invoke([*ops, "Probe", "-Role", role])
            finally:
                if (files / "workers" / (role + "-cutover.json")).exists():
                    invoke([*ops, "Rollback", "-Role", role])
            assert ps(f"(Get-ScheduledTask -TaskName '{old}').Settings.Enabled").strip() == "True"
            assert ps(f"(Get-ScheduledTask -TaskName '{old}').State").strip() == "Running"
            with socket.create_connection(("127.0.0.1", port), timeout=10):
                pass

    return transition


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--game-bin", type=Path, required=True)
    parser.add_argument("--mod-bin", type=Path, required=True)
    parser.add_argument("--legacy", type=Path, required=True)
    parser.add_argument("--protoc", default="protoc")
    parser.add_argument("--tls", action="store_true", help="use a trusted test certificate and embedded game gateway")
    parser.add_argument("--relay-ingress", type=Path,
                        help="add OpenRelay WSS tests on both gateways, using rebuild-mod-ingress.exe")
    parser.add_argument("--android-relay", action="store_true",
                        help="also run Android Mod C# transport through both isolated TLS gateways")
    parser.add_argument("--pc-relay", action="store_true",
                        help="pair the isolated PC .NET 6 candidate with the Android .NET 8 transport")
    parser.add_argument("--windows-services", type=Path,
                        help="run actual temporary local Task Scheduler and SCM identities in this test directory")
    args = parser.parse_args()
    if args.windows_services and not args.tls:
        parser.error("--windows-services requires --tls")
    if args.relay_ingress and (not args.tls or args.windows_services):
        parser.error("--relay-ingress requires --tls and the normal process fixture")
    if args.android_relay and not args.relay_ingress:
        parser.error("--android-relay requires --relay-ingress")
    if args.pc_relay and not args.android_relay:
        parser.error("--pc-relay requires --android-relay")
    run(str(args.game_bin.resolve()), str(args.mod_bin.resolve()), args.legacy.resolve(), args.protoc,
        args.tls, args.windows_services, args.relay_ingress.resolve(strict=True) if args.relay_ingress else None,
        args.android_relay, args.pc_relay)
