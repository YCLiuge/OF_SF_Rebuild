"""Public TLS route across the rebuilt supervisor, shared input and PostgreSQL archive."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager, ExitStack
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryFile
from time import monotonic, sleep


def exercise(temp, certs, legacy_path, build, gateway):
    root = Path(__file__).resolve().parents[3]
    sys.path.insert(0, str(root))
    import of_rebuild
    import archive
    from local_game_service import MsgId, pb
    from local_game_wire import encode, receive
    from local_identity import LocalIdentity
    from player_tls_channels import PlayerTlsChannels
    from remote_password import RemotePassword
    from test_game_archive import get, put
    from test_game_realm import join
    from test_private_profiles import request
    from test_remote_realm import free_ports

    dsn = os.environ.get("OFSF_DATABASE_URL")
    if not dsn:
        raise RuntimeError("--rebuilt needs OFSF_DATABASE_URL pointing to a disposable PostgreSQL database")
    state = temp / "world"
    state.mkdir()
    http, game = free_ports()
    command = [sys.executable, "-B", str(root / "of_rebuild.py"), "--legacy", str(legacy_path),
               "--state", str(state), "--build-dir", str(build), "--input", "shared", "--workers", "4"]
    env = {k: v for k, v in os.environ.items() if not k.startswith("OF_")}
    env.update(OF_HTTP_PORT=str(http), OF_GAME_PORT=str(game), OF_GAME_HOST="127.0.0.1",
               OF_BIND="127.0.0.1")

    @contextmanager
    def supervisor():
        with TemporaryFile() as output:
            # This test process controls its own challenge generator. Verification,
            # HTTP signing, password hashing and ticket issuance run unmodified.
            launch = [sys.executable, "-B", str(Path(__file__).resolve()), *command[3:], "start"]
            with subprocess.Popen(launch, cwd=root, env=env, stdout=output,
                                  stderr=subprocess.STDOUT) as proc:
                try:
                    deadline = monotonic() + 30
                    while monotonic() < deadline:
                        if proc.poll() is not None:
                            raise RuntimeError("Rebuilt supervisor failed at startup")
                        try:
                            if request(http, "GET", "/healthz")[0] == 200:
                                break
                        except OSError:
                            pass
                        sleep(.05)
                    else:
                        raise TimeoutError("Rebuilt gameplay and HTTP are not ready")
                    yield
                finally:
                    if proc.poll() is None:
                        try:
                            subprocess.run(command + ["stop"], cwd=root, env=env, timeout=10, check=True,
                                           stdout=subprocess.DEVNULL)
                            proc.wait(timeout=20)
                        finally:
                            if proc.poll() is None:
                                proc.kill()
                                proc.wait(timeout=10)
                output.seek(0)
                boot = output.read()
                assert b"Game input=shared" in boot and b"client preferences=PostgreSQL" in boot

    key = "gateway.combined.volume"
    values = ["first player's setting", "second player's setting"]
    slots = []
    observed = []
    extension = b"\xa2\x06\x80\x20" + b"m" * 4096  # Unknown protobuf tag 100, length 4096.
    with supervisor(), gateway(http, game, certs, observed, state) as port:
        channels = PlayerTlsChannels(f"https://localhost:{port}", str(certs / "ca.pem"), account_port=http, game_port=game)
        from test_native_player_gateway import exercise_contracts
        exercise_contracts(port, channels.context, state)
        auth = RemotePassword(LocalIdentity(temp / "front.sqlite3"), channels, http, game)

        def public_post(action, value):
            with channels.open(http) as secure, closing(HTTPConnection("127.0.0.1", http, timeout=8)) as conn:
                conn.sock = secure
                conn.request("POST", "/local/v1/accounts/" + action, json.dumps(value).encode(),
                             {"Content-Type": "application/json"})
                response = conn.getresponse()
                return response.status, json.loads(response.read())

        @contextmanager
        def enter(ticket, reconnect=False):
            with channels.open(game) as stream:
                verify = pb.VerifyLoginTokenReq(login_token=ticket, sdk_uid="legacy-sdk-identity", device_uuid="unused-device")
                stream.sendall(encode(MsgId.VerifyLoginTokenReq, verify.SerializeToString() + extension, 1))
                head, data = receive(stream)
                rsp = pb.VerifyLoginTokenRsp.FromString(data)
                assert head.msg_id == MsgId.VerifyLoginTokenRsp and head.packet_id == 1 and rsp.status == pb.StatusCode_OK
                player = pb.PlayerLoginReq(is_reconnect=reconnect, client_version="community-build-v42",
                                           resource_version="modded-assets", device_model="custom-client")
                stream.sendall(encode(MsgId.PlayerLoginReq, player.SerializeToString() + extension, 2))
                head, data = receive(stream)
                assert head.msg_id == MsgId.PlayerLoginRsp and pb.PlayerLoginRsp.FromString(data).status == pb.StatusCode_OK
                profile, scene = join(stream)
                assert profile.player_id == rsp.user_id and profile.scene_id == scene.data.scene_id
                yield stream, rsp.user_id

        grants = []
        for i in range(2):
            credentials = {"username": f"combined-{i}", "password": "Temporary-regression-pass-42"}
            signup = dict(credentials, nickname=f"Smoke{i}", client_build="local-mod", extra={"map": 1})
            assert public_post("register", signup)[0] == 428
            status, challenge = public_post("challenge", dict(username=credentials["username"], purpose="register"))
            assert status == 200 and challenge["image_png"]
            code, created = public_post("register", dict(signup, challenge_id=challenge["challenge_id"], answer="22222"))
            assert code == 201
            code, signed = public_post("login", dict(credentials, mods=["community-ui"]))
            assert code == 200 and signed["slot"] == created["slot"]
            slots.append(signed["slot"])
            grants.append(auth.reserve(signed["slot"], signed["ticket"]))

        with ExitStack() as online:
            sessions = [online.enter_context(enter(g.ticket)) for g in grants]
            ids = [uid for _, uid in sessions]
            assert len(set(ids)) == 2

            def mutate(i):
                stream = sessions[i][0]
                assert get(stream, key).value == ""
                assert put(stream, key, values[i]).status == pb.StatusCode_OK
                assert get(stream, key).value == values[i]

            with ThreadPoolExecutor(2) as pool:
                list(pool.map(mutate, range(2)))
        for i, grant in enumerate(grants):
            revived = auth.resume(grant)
            with enter(revived.ticket, reconnect=True) as (stream, uid):
                assert ids[i] == uid and get(stream, key).value == values[i]
        assert extension in observed[0] and b"legacy-sdk-identity" not in observed[0]
        assert b"community-build-v42" in b"".join(observed)

    env["OF_ACCOUNT_REGISTRATION"] = "closed"
    with supervisor(), gateway(http, game, certs, [], state) as closed_port:
        channels = PlayerTlsChannels(f"https://localhost:{closed_port}", str(certs / "ca.pem"), account_port=http, game_port=game)
        assert public_post("register", {"username":"closed-test", "password":"temporary-test-pass", "nickname":"Closed"}) == (
            403, {"error":"registration_closed"})
    with closing(sqlite3.connect(state / "game.sqlite")) as sqlite:
        realm, ready = archive.binding(sqlite)
        assert ready
        if archive.table(sqlite, "private_archive"):
            assert not sqlite.execute("SELECT 1 FROM private_archive WHERE key=?", (key,)).fetchone()
    store = archive.Archive(of_rebuild.library(build, "rebuild_archive"), dsn, 2)
    with closing(store):
        store.realm = realm
        assert store.call("bind", create=False)
        assert [store.call("get", slot=slot, key=key) for slot in slots] == values
    print("PASS public TLS registration with the realm challenge, explicit registration closure, "
          "4-KiB mod handshake extension, distinct builds, game login/scene, concurrent Get/Set, "
          "resume from fresh tickets, independent PostgreSQL read and SQLite absence.")


if __name__ == "__main__":
    # Only this test executable uses a fixed visual challenge. Production
    # services and the original source tree have no test switches.
    import secrets
    from types import SimpleNamespace
    from unittest.mock import patch
    sys.path.insert(0, str(Path(__file__).resolve().parents[3]))
    import of_rebuild
    of_rebuild.load_legacy(Path(sys.argv[sys.argv.index("--legacy") + 1]))
    import player_captcha
    test_entropy = SimpleNamespace(choice=lambda alphabet: "2", token_urlsafe=secrets.token_urlsafe,
                                   SystemRandom=secrets.SystemRandom)
    with patch.object(player_captcha, "secrets", test_entropy):
        sys.exit(of_rebuild.main())
