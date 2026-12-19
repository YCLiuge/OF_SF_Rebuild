"""Run the original player client against one Rust executable offering native TLS and PostgreSQL."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from base64 import b64decode
from contextlib import ExitStack, closing, contextmanager
from http.client import HTTPConnection
from hashlib import sha256
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
from tempfile import TemporaryDirectory, TemporaryFile
from time import monotonic, sleep
from urllib.parse import urlsplit, urlunsplit
from uuid import uuid4

sys.path.insert(0, str(Path(__file__).resolve().parent))
from archive_retirement import ROOT, connection
from archive_roundtrip import of_rebuild, test_ports


def http_json(sock, method, path, data=None, *, raw=False):
    with closing(HTTPConnection("localhost", timeout=12)) as conn:
        conn.sock = sock
        payload = None if data is None else json.dumps(data).encode()
        conn.request(method, path, payload, {"Content-Type": "application/json", "Connection": "close"})
        response = conn.getresponse()
        entity = response.read()
        return response.status, entity if raw else json.loads(entity)


@contextmanager
def serving(args, dsn, certs, ports, challenge, admin_token):
    import socket
    game, http, public, manager = ports
    env = dict(os.environ, OFSF_DATABASE_URL=dsn, OF_ACCOUNT_REGISTRATION="open",
               OFSF_REQUIRE_ACCOUNT_CHALLENGE=str(int(challenge)),
               OF_ADMIN_PORT=str(manager) if args.manager else "0", OF_ADMIN_TOKEN=admin_token)
    if args.package:
        for name in ("PYTHONHOME","PYTHONPATH","OFSF_MODS","OFSF_RESOURCES","OFSF_CONTENT_CATALOG"):
            env.pop(name,None)
        if os.name=="nt":
            system_root=os.environ["SystemRoot"]
            env["PATH"]=os.pathsep.join([str(args.package),str(Path(system_root)/"System32"),system_root])
    with TemporaryFile() as output:
        proc = subprocess.Popen([str(args.binary), "--game", f"127.0.0.1:{game}", "--http", f"127.0.0.1:{http}",
                                 "--tls-listen", f"127.0.0.1:{public}", "--cert", str(certs/"server.pem"),
                                 "--key", str(certs/"server.key"), "--resources", "resources" if args.package else str(args.legacy/"resources"),
                                 *(["--workers",str(args.workers)] if getattr(args,"workers",None) else [])],
                                cwd=args.package or ROOT, env=env, stdout=output, stderr=subprocess.STDOUT)
        try:
            deadline = monotonic() + 50
            while True:
                try:
                    with socket.create_connection(("127.0.0.1", http), timeout=.5) as sock:
                        if http_json(sock, "GET", "/healthz")[0] == 200:
                            break
                except OSError:
                    pass
                if proc.poll() is not None or monotonic() >= deadline:
                    output.seek(0)
                    raise RuntimeError(f"Native TLS service unavailable (exit={proc.poll()}): " + output.read().decode(errors="replace")[-1400:])
                sleep(.08)
            yield proc
        finally:
            if proc.poll() is None:
                proc.terminate()
            proc.wait(timeout=15)


def exercise(args, state, dsn, query):
    of_rebuild.load_legacy(args.legacy)
    sys.path.insert(0, str(args.legacy/"tests"))
    from local_game_service import MsgId, pb
    from local_game_wire import encode, receive
    from local_identity import LocalIdentity
    from of_contracts import validate
    from player_tls_channels import PlayerTlsChannels
    from remote_password import RemotePassword
    from test_game_archive import put, get
    from test_game_realm import join
    from test_native_player_gateway import certificates
    certs = certificates(state)
    assert certs, "OpenSSL is required to verify real TLS"
    ports = test_ports(4)
    game, http, public, manager = ports
    admin_token = secrets.token_urlsafe(32)
    tls = PlayerTlsChannels(f"https://localhost:{public}", str(certs/"ca.pem"), account_port=http, game_port=game)
    original = RemotePassword(LocalIdentity(state/"launcher.sqlite"), tls, http, game)
    user = "tls-player"
    first, second = secrets.token_urlsafe(18), secrets.token_urlsafe(18)

    def account(action, data):
        with tls.open(http) as channel:
            return http_json(channel, "POST", "/local/v1/accounts/"+action, {"username": user, **data})

    def login(stream, continued):
        request = pb.PlayerLoginReq(client_version="community.client.42", resource_version="mods.resources.7",
                                    is_reconnect=continued)
        metadata = b"\xa2\x06\x80\x20" + b"M"*4096
        stream.sendall(encode(MsgId.PlayerLoginReq, request.SerializeToString()+metadata, 2))
        h, b = receive(stream)
        assert (h.msg_id, h.packet_id) == (MsgId.PlayerLoginRsp, 2)
        result = pb.PlayerLoginRsp.FromString(b)
        assert result.status == pb.StatusCode_OK and result.region_name == "private"
        return join(stream)[1].data.scene_id

    def denied(candidate):
        with tls.open(game) as other:
            proof=pb.VerifyLoginTokenReq(login_token=candidate.ticket).SerializeToString()
            clock=monotonic()
            other.sendall(encode(MsgId.VerifyLoginTokenReq,proof,1))
            h,b=receive(other)
            assert h.msg_id==MsgId.VerifyLoginTokenRsp and pb.VerifyLoginTokenRsp.FromString(b).status==pb.StatusCode_FAIL
            return monotonic()-clock

    def ping_and_write(stream,value):
        stream.sendall(encode(MsgId.PlayerPingReq,pb.PlayerPingReq().SerializeToString(),147))
        h,b=receive(stream)
        assert h.msg_id==MsgId.PlayerPingRsp and h.packet_id==147 and pb.PlayerPingRsp.FromString(b).status==pb.StatusCode_OK
        assert put(stream,"community-setting",value).status==pb.StatusCode_OK
        assert get(stream,"community-setting").value==value

    def logout(stream, ticket):
        read=pb.GetArchiveInfoReq(key="community-setting").SerializeToString()
        stream.sendall(encode(MsgId.GetArchiveInfoReq,read,151)+
                       encode(MsgId.PlayerOfflineReq,pb.PlayerOfflineReq().SerializeToString(),152))
        h,b=receive(stream)
        assert (h.msg_id,h.packet_id)==(MsgId.GetArchiveInfoRsp,151)
        h,b=receive(stream)
        assert (h.msg_id,h.packet_id)==(MsgId.PlayerOfflineRsp,152)
        assert pb.PlayerOfflineRsp.FromString(b).status==pb.StatusCode_OK
        stream.settimeout(4)
        assert not stream.recv(1)
        assert account("launch",{"slot":ticket.slot,"resume":ticket.resume_token})[0]==401

    def operator(path, token=None, method="GET"):
        with closing(HTTPConnection("127.0.0.1", manager, timeout=4)) as conn:
            headers = {"Authorization":"Bearer "+token} if token else {}
            if method == "POST":
                headers["Content-Type"] = "application/json"
            conn.request(method,"/admin/v1/"+path, body=b"{}" if method == "POST" else None, headers=headers)
            response=conn.getresponse()
            return response.status,json.loads(response.read())

    with serving(args, dsn, certs, ports, False, admin_token):
        challenge_code, image = account("challenge", {"purpose": "register"})
        assert challenge_code == 200 and b64decode(image["image_png"]).startswith(b"\x89PNG")
        with tls.verified_socket() as channel:
            code, manifest = http_json(channel, "GET", "/of-contracts/v1/realm")
            assert code == 200 and manifest["contract_id"] == "ofsf.extensions.v1"
        with tls.verified_socket() as channel:
            code, catalog = http_json(channel, "GET", "/of-contracts/v1/content", raw=True)
            assert code == 200 and sha256(catalog).hexdigest() == manifest["content_manifest"]
            validate(json.loads(catalog))
        code, result = account("register", {"password": first, "nickname": "TlsPlayer", "client_mods": ["community"]})
        assert code == 201, (code, result.get("error"))
        slot = result["slot"]
        assert account("login", {"password": second})[0] == 401
        ready = original.prepare(slot, result["ticket"])
        assert ready.pending
        grant = original.activate(ready)
        assert grant.resume_token
        # Epoch zero has not reached game verification. Absence from the
        # online list must not make a not-yet-used grant resumable.
        assert account("launch", {"slot": slot, "resume": grant.resume_token})[0] == 409
        with tls.open(game) as channel:
            proof = pb.VerifyLoginTokenReq(login_token=grant.ticket).SerializeToString()
            channel.sendall(encode(MsgId.VerifyLoginTokenReq, proof + b"\xa2\x06\x80\x20"+b"x"*4096, 1))
            h, b = receive(channel)
            assert (h.msg_id, h.packet_id) == (MsgId.VerifyLoginTokenRsp, 1)
            verified = pb.VerifyLoginTokenRsp.FromString(b)
            assert verified.status == pb.StatusCode_OK and verified.sdk_uid == slot and verified.user_id > 0
            assert login(channel, False) == 100
            assert put(channel, "community-setting", "enabled").status == pb.StatusCode_OK
            assert get(channel, "community-setting").value == "enabled"
            if args.manager:
                assert operator("schema")[0] == 401
                code, catalog = operator("schema", admin_token)
                assert code == 200 and catalog["apiVersion"] == "overfield.admin/v1" and "accounts.list" in catalog["result"]["operations"]
                assert operator("openapi.json", admin_token)[1]["openapi"].startswith("3.")
                assert operator("operations/unknown-operation", admin_token, "POST")[0] in (404, 405)
                assert operator("operations/capacity.get", admin_token)[1]["result"]["used"] == 1
                # Each connection opened the public TLS GAME route, then paused
                # before the verify packet. These do not own a player slot.
                with ExitStack() as waiting:
                    for _ in range(8):
                        waiting.enter_context(tls.open(game))
                    assert operator("operations/capacity.get", admin_token)[1]["result"]["used"] == 1
                    assert get(channel, "community-setting").value == "enabled"
                    code, spare=account("register",{"username":"admission-guest","password":secrets.token_urlsafe(22),"nickname":"AdmissionGuest"})
                    assert code==201
                    guest=original.activate(original.prepare(spare["slot"],spare["ticket"]))
                    with original.connect(guest) as entered:
                        assert entered.player_id!=verified.user_id
                        assert login(entered.stream, False)==100
                        assert operator("operations/capacity.get",admin_token)[1]["result"]["used"]==2
                assert operator("operations/accounts.list?limit=0", admin_token)[0] == 400
                directory=operator("operations/accounts.list?limit=1&query=tls",admin_token)[1]["result"]
                assert directory["total"] == 1 and directory["accounts"][0]["is_online"]
                assert directory["accounts"][0]["account_ref"] == slot
                live=operator("operations/realm.online",admin_token)[1]["result"]
                assert live["players"][0]["uid"] == verified.user_id and live["players"][0]["scene"] == 100
                stats=operator("operations/realm.telemetry",admin_token)[1]["result"]
                assert stats["database"]["backend"]=="postgresql" and stats["persistence"]["admin_pool_limit"]==2
                assert stats["runtime"]["worker_threads"]>0 and stats["runtime"]["logical_cpus"]>0
                if args.workers:
                    assert stats["runtime"]["worker_threads"]==args.workers,stats["runtime"]
                with tls.verified_socket() as public_channel:
                    assert http_json(public_channel, "GET", "/admin/v1/schema", raw=True)[0] in (403,404)
            assert account("launch", {"slot": slot, "resume": grant.resume_token})[0] == 409
            # Both the insert/quota path and the batch UPDATE commit while the
            # client deliberately leaves their acknowledgements unread.
            assert put(channel,"unread-existing","before").status==1
            replay=b"".join(encode(MsgId.SetArchiveInfoReq,pb.SetArchiveInfoReq(key=k,value="committed").SerializeToString(),p)
                            for p,k in ((155,"unread-existing"),(156,"unread-new")))
            channel.sendall(replay)
            deadline=monotonic()+7
            while query("SELECT count(*) FROM of_native_archive WHERE key IN(convert_to('unread-existing','UTF8'),convert_to('unread-new','UTF8')) AND value=convert_to('committed','UTF8')")!=["2"]:
                assert monotonic()<deadline,"settings did not commit before disconnect"
                sleep(.02)
            if args.handoff:
                # Simulate the cleanup statement failing after a real TLS
                # disconnect. The service and the other account SQL stay up.
                query("""CREATE FUNCTION test_fail_release() RETURNS trigger LANGUAGE plpgsql AS $$
                         BEGIN RAISE EXCEPTION 'fixture interrupted resume cleanup'; END $$""")
                query("""CREATE TRIGGER test_fail_release BEFORE UPDATE OF epoch ON of_native_tickets
                         FOR EACH ROW WHEN (OLD.kind='resume' AND OLD.epoch>0 AND NEW.epoch IS NULL)
                         EXECUTE FUNCTION test_fail_release()""")
            if args.idle:
                # Leave a partial header with no EOF. Account traffic is on
                # separate TLS streams and must not extend the game's timer.
                started = monotonic()
                channel.sendall(b"\x00")
                sleep(145)
                assert account("launch", {"slot": slot, "resume": grant.resume_token})[0] == 409
                channel.settimeout(12)
                while channel.recv(65536):
                    assert monotonic() - started < 157
                elapsed = monotonic() - started
                assert 148 < elapsed < 157, elapsed
                print(f"PASS half-open TLS closed after {elapsed:.3f}s", flush=True)
        try:
            renewed = original.resume(grant)
            assert account("launch", {"slot": slot, "resume": grant.resume_token})[0] == 401
        finally:
            if args.handoff:
                query("DROP TRIGGER test_fail_release ON of_native_tickets")
        with original.connect(renewed) as player:
            assert player.player_id == verified.user_id and login(player.stream, True) == 100
            assert get(player.stream, "community-setting").value == "enabled"
            assert get(player.stream,"unread-existing").value=="committed"
            assert get(player.stream,"unread-new").value=="committed"
            assert account("launch", {"slot": slot, "resume": renewed.resume_token})[0] == 409
            player.stream.sendall(replay)
            for pid in (155,156):
                head,raw=receive(player.stream)
                assert (head.msg_id,head.packet_id,pb.SetArchiveInfoRsp.FromString(raw).status)==(1212,pid,1)
            assert query("SELECT count(*) FROM of_native_archive WHERE key IN(convert_to('unread-existing','UTF8'),convert_to('unread-new','UTF8'))")==["2"]
            if args.handoff:
                code, fresh = account("login", {"password": first})
                assert code == 200
                contender = original.reserve(slot, fresh["ticket"])
                owner=f"uid={int(verified.user_id)}"
                previous = query(f"SELECT epoch::text FROM of_native_players WHERE {owner}")[0]
                with connection(dsn) as locker:
                    locker("BEGIN")
                    try:
                        locker("LOCK TABLE of_native_archive IN ACCESS EXCLUSIVE MODE")
                        body = pb.SetArchiveInfoReq(key="community-setting", value="locked-write").SerializeToString()
                        player.stream.sendall(encode(MsgId.SetArchiveInfoReq, body, 144))
                        deadline=monotonic()+2
                        while query("SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() "
                                    "AND wait_event_type='Lock' AND (query LIKE '%of_native_set_preference%' "
                                    "OR query LIKE 'WITH owned AS MATERIALIZED%UPDATE of_native_archive%')") == ["0"]:
                            assert monotonic()<deadline, "Old native request did not reach the SQL lock"
                            sleep(.01)
                        takeover_seconds=denied(contender)
                        assert 1.5<takeover_seconds<3.5
                        assert query(f"SELECT epoch::text FROM of_native_players WHERE {owner} AND reservation_epoch>epoch") == [previous]
                    finally:
                        locker("ROLLBACK")
                deadline=monotonic()+4
                while query("SELECT convert_from(value,'UTF8') FROM of_native_archive WHERE key=convert_to('community-setting','UTF8')")!=["locked-write"]:
                    assert monotonic()<deadline,"Timed-out takeover lost old player's committed operation"
                    sleep(.02)
                h,b=receive(player.stream)
                assert h.msg_id==MsgId.SetArchiveInfoRsp and h.packet_id==144 and pb.SetArchiveInfoRsp.FromString(b).value=="locked-write"
                ping_and_write(player.stream,"after-timeout")
                # This test-only database trigger aborts just the activation
                # statement, after the game ticket has successfully reserved a new epoch.
                rejected=original.resume(contender)
                query("""CREATE FUNCTION test_deny_activation() RETURNS trigger LANGUAGE plpgsql AS $$
                         BEGIN RAISE EXCEPTION 'fixture denied promotion'; END $$""")
                query("""CREATE TRIGGER test_deny_activation BEFORE UPDATE OF epoch ON of_native_players
                         FOR EACH ROW WHEN (NEW.epoch <> OLD.epoch) EXECUTE FUNCTION test_deny_activation()""")
                try:
                    denied(rejected)
                    assert query(f"SELECT epoch::text FROM of_native_players WHERE {owner}") == [previous]
                    ping_and_write(player.stream,"after-activation-failure")
                finally:
                    query("DROP TRIGGER test_deny_activation ON of_native_players")
                delayed=original.resume(rejected)
                # Lose the hello deadline inside COMMIT of the ticket
                # reservation, before any promotion of the candidate.
                query("""CREATE FUNCTION test_delay_reservation() RETURNS trigger LANGUAGE plpgsql AS $$
                         BEGIN PERFORM pg_sleep(8.25); RETURN NULL; END $$""")
                query("""CREATE CONSTRAINT TRIGGER test_delay_reservation AFTER UPDATE ON of_native_tickets
                         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
                         WHEN (OLD.kind='resume' AND OLD.epoch=0 AND NEW.epoch>0)
                         EXECUTE FUNCTION test_delay_reservation()""")
                try:
                    reservation_seconds=denied(delayed)
                    assert reservation_seconds >= 8
                    assert query(f"SELECT epoch::text FROM of_native_players WHERE {owner}") == [previous]
                    ping_and_write(player.stream,"after-activation-failure")
                finally:
                    query("DROP TRIGGER test_delay_reservation ON of_native_tickets")
                replacement=original.resume(delayed)
                # Cross the 8s socket hello deadline inside a real successful SQL
                # promotion. Discarding the SQL future here would fence the wrong owner.
                query("""CREATE FUNCTION test_delay_activation() RETURNS trigger LANGUAGE plpgsql AS $$
                         BEGIN PERFORM pg_sleep(8.25); RETURN NEW; END $$""")
                query("""CREATE TRIGGER test_delay_activation BEFORE UPDATE OF epoch ON of_native_players
                         FOR EACH ROW WHEN (NEW.epoch <> OLD.epoch) EXECUTE FUNCTION test_delay_activation()""")
                try:
                    def ping_during_handoff():
                        with connection(dsn) as observer:
                            end=monotonic()+7
                            while observer("""SELECT EXISTS(SELECT FROM pg_stat_activity WHERE datname=current_database()
                                          AND wait_event='PgSleep' AND query LIKE '%UPDATE of_native_players SET epoch=%')""")!=["t"]:
                                assert monotonic()<end,"did not see PG activation waiting"
                                sleep(.025)
                        start=monotonic()
                        player.stream.sendall(encode(MsgId.PlayerPingReq,pb.PlayerPingReq(client_time_ms=171).SerializeToString(),149))
                        h,b=receive(player.stream)
                        assert (h.msg_id,h.packet_id,pb.PlayerPingRsp.FromString(b).client_time_ms)==(1008,149,171)
                        return monotonic()-start
                    started=monotonic()
                    with ExitStack() as takeover:
                        worker=takeover.enter_context(ThreadPoolExecutor(1))
                        heartbeat=worker.submit(ping_during_handoff)
                        next_player=takeover.enter_context(original.connect(replacement))
                        heartbeat_seconds=heartbeat.result()
                        activation_seconds=monotonic()-started
                        assert activation_seconds>=8
                        assert heartbeat_seconds<2,heartbeat_seconds
                        assert login(next_player.stream,True)==100
                        assert get(next_player.stream,"community-setting").value=="after-activation-failure"
                        player.stream.settimeout(3)
                        assert not player.stream.recv(1), "Previous game stream still active after successful takeover"
                        logout(next_player.stream,replacement)
                    print(f"PASS contention: old stream survived {takeover_seconds:.3f}s timeout, SQL failure "
                          f"and {reservation_seconds:.3f}s late reservation; "
                          f"late commit verified after {activation_seconds:.3f}s, old heartbeat {heartbeat_seconds:.3f}s; FIFO 1010 flushed and resume invalidated")
                finally:
                    query("DROP TRIGGER test_delay_activation ON of_native_players")
            else:
                logout(player.stream,renewed)
        assert account("change-password", {"password": first, "new_password": second})[0] == 200
        assert account("login", {"password": first})[0] == 401
        assert account("login", {"password": second})[0] == 200
        assert query("SELECT convert_from(value,'UTF8') FROM of_native_archive WHERE key=convert_to('community-setting','UTF8')") == ["after-activation-failure" if args.handoff else "enabled"]
        from rust_open_clients import verify_open_clients
        verify_open_clients(account, original, tls, game)

    # Restart the same Rust authority in mandatory public-challenge mode.
    with serving(args, dsn, certs, ports, True, admin_token):
        code, problem = account("register", {"password": first})
        assert code == 428 and problem["error"] == "captcha_required", (code, problem)
        code, image = account("challenge", {"purpose": "register"})
        assert code == 200 and image["challenge_id"] and b64decode(image["image_png"]).startswith(b"\x89PNG")
        assert account("login", {"password": second})[0] == 200


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT/"target"/"release"/("of-game-server.exe" if os.name=="nt" else "of-game-server"))
    parser.add_argument("--legacy", type=Path, default=ROOT.parent/"OverField-Server")
    parser.add_argument("--package",type=Path,help="Use the extracted executable, data and working directory, with an isolated server PATH")
    parser.add_argument("--manager", action="store_true", help="Check the isolated native loopback Manager and public route boundaries")
    parser.add_argument("--workers",type=int,help="Verify the configured Tokio worker count on the running authority")
    parser.add_argument("--handoff", action="store_true", help="Hold a test PG lock across reconnect and verify the previous active epoch and commit")
    parser.add_argument("--idle", action="store_true", help="Wait out the real 150s idle deadline on a partial TLS game frame")
    args = parser.parse_args()
    if args.package:
        args.package=args.package.resolve(strict=True)
        args.binary=args.package/"of-game-server.exe"
    args.binary, args.legacy = args.binary.resolve(strict=True), args.legacy.resolve(strict=True)
    base = os.environ["OFSF_DATABASE_URL"]
    name = "ofnative_tls_" + uuid4().hex
    dsn = urlunsplit(urlsplit(base)._replace(path="/"+name))
    with ExitStack() as lifetime:
        admin = lifetime.enter_context(connection(base))
        admin("CREATE DATABASE "+name)
        lifetime.callback(admin, "DROP DATABASE "+name+" WITH (FORCE)")
        query = lifetime.enter_context(connection(dsn))
        temp = Path(lifetime.enter_context(TemporaryDirectory(prefix="native-tls-")))
        exercise(args, temp, dsn, query)
    checks="contracts, open signup, challenge policy, password rotation, mod metadata, scene, SQL settings and resume"
    if args.manager: checks+=", isolated Manager"
    if args.handoff: checks+=", locked SQL handoff"
    print("PASS native Rust TLS: "+checks)


if __name__ == "__main__":
    main()
