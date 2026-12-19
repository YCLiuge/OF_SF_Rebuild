"""Compare offline operations with an original installation and a disposable realm."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import socket
import struct
import subprocess
import sys
from tempfile import TemporaryDirectory
from urllib.parse import unquote, urlsplit, urlunsplit
from urllib.request import Request, urlopen
from uuid import uuid4

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tests"))
from archive_retirement import connection
from archive_roundtrip import serving, test_ports


def profile_login(profile, http, game, *, reconnect=False):
    from test_game_realm import login
    keys = json.loads(profile.read_bytes())
    body = json.dumps({key: keys[key] for key in ("slot", "profile_key")}).encode()
    request = Request(f"http://127.0.0.1:{http}/local/v1/sessions", data=body,
                      headers={"Content-Type":"application/json"})
    with urlopen(request, timeout=10) as response:
        ticket = json.load(response)["ticket"]
    return login(game, ticket, reconnect=reconnect)


def close_abruptly(stream):
    stream.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER,
                      struct.pack("hh" if os.name == "nt" else "ii",1,0))
    stream.close()


def check_saved_room(profile, http, game):
    from test_game_realm import MsgId, pb, encode, join, next_msg
    stream, _, _ = profile_login(profile, http, game)
    with stream:
        join(stream)
        switch = pb.ChangeSceneChannelReq(scene_id=1, channel_label=7)
        stream.sendall(encode(MsgId.ChangeSceneChannelReq, switch.SerializeToString(), 9))
        assert next_msg(stream, MsgId.ChangeSceneChannelRsp, pb.ChangeSceneChannelRsp).status == pb.StatusCode_OK
        moved = next_msg(stream, MsgId.SceneDataNotice, pb.SceneDataNotice).data
        assert (moved.scene_id, moved.channel_id) == (1, 7)
        close_abruptly(stream)
    rooms = []
    for reconnect in (True, False):
        stream, info, _ = profile_login(profile, http, game, reconnect=reconnect)
        with stream:
            _, snapshot = join(stream)
            room = (snapshot.data.scene_id, snapshot.data.channel_id)
            assert room == (info.scene_id, info.channel_id)
            rooms.append(room)
    assert rooms == [(1, 7), (9999, 1)]
    return rooms


def run(args):
    original = args.legacy.resolve(strict=True)
    from of_rebuild import load_legacy
    load_legacy(original)
    sys.path.insert(0, str(original / "tests"))
    bundled = original / "runtime-win64" / "python.exe"
    python = bundled if sys.platform == "win32" and bundled.exists() else sys.executable
    direct = [str(python), "-B", str(original / "of.py")]
    wrapper = [sys.executable, "-B", str(ROOT / "tools/legacy_operations.py"), "--legacy", str(original)]
    result = {}
    with TemporaryDirectory(prefix="of-legacy-operations-") as tmp:
        root = Path(tmp)
        def invoke(command, *params, env=None):
            return subprocess.run([*command, *map(str, params)], cwd=root, capture_output=True,
                                  env=env, check=True, timeout=600).stdout

        if args.client:
            options = ["--client-root", args.client.resolve(), "--release", args.release]
            direct_json = json.loads(invoke(direct, "resource-check", *options))
            assert json.loads(invoke(wrapper, "resource-check", *options)) == direct_json
            result["resource_check"] = direct_json
            archives = []
            for i, program in enumerate((direct, wrapper)):
                output = root / f"release-{i}.zip"
                invoke(program, "resource-pack", *options, "--out", output)
                archives.append(hashlib.sha256(output.read_bytes()).hexdigest())
            assert archives[0] == archives[1]
            result["resource_pack_sha256"] = archives[0]

        state = root / "realm"
        profile = root / "synthetic.json"
        state_cmd = [*direct, "--state", str(state)]
        invoke(state_cmd, "create-player", "--nickname", "TestPlayer", "--out", profile)
        game, http = test_ports()
        env = dict(os.environ, OF_BIND="127.0.0.1", OF_GAME_HOST="127.0.0.1",
                   OF_GAME_PORT=str(game), OF_HTTP_PORT=str(http))
        with serving(state_cmd, env, root / ".realm.active"):
            options = ["--url", f"http://127.0.0.1:{http}", "--profile", profile]
            # A socket lost after PlayerLoginRsp but before requesting its first
            # snapshot has not yet played the tutorial.
            stream, location, _ = profile_login(profile,http,game)
            assert location.scene_id == 100
            close_abruptly(stream)
            # First login initializes the stock character. Compare an existing
            # player's next session at both entry points.
            first = invoke(direct, "check-player", *options)
            output = invoke(direct, "check-player", *options)
            wrapped = invoke(wrapper, "check-player", *options)
            assert output == wrapped, (output, wrapped)
            assert b"Login confirmed" in output
            result["check_player"] = output.decode("ascii").strip()
            result["check_player_first"] = first.decode("ascii").strip()
            result["saved_rooms"] = check_saved_room(profile,http,game)

        if args.binary:
            from rust_native_tls import serving as native_serving
            from test_native_player_gateway import certificates
            dsn = os.environ["OFSF_DATABASE_URL"]
            name = "offline_player_" + uuid4().hex
            native_dsn = urlunsplit(urlsplit(dsn)._replace(path="/" + name))
            native_profile = root / "native-player.json"
            ports = test_ports(4)
            args.binary = args.binary.resolve(strict=True)
            args.legacy = original
            with connection(dsn) as admin:
                admin("CREATE DATABASE " + name)
                try:
                    invoke([args.binary], "create-player", "--nickname", "NativeQA", "--out", native_profile,
                           "--resources", original / "resources", env=dict(os.environ, OFSF_DATABASE_URL=native_dsn))
                    with native_serving(args, native_dsn, certificates(root), ports, False, "unused"):
                        cli = ["check-player","--url",f"http://127.0.0.1:{ports[1]}","--profile",native_profile]
                        stream, location, _ = profile_login(native_profile,ports[1],ports[0])
                        assert location.scene_id == 100
                        close_abruptly(stream)
                        reply = invoke(wrapper,*cli)
                        assert b"Login confirmed" in reply
                        result["rust_check_player"] = reply.decode("ascii").strip()
                        resumed = invoke(wrapper,*cli)
                        result["rust_check_player_resumed"] = resumed.decode("ascii").strip()
                        assert reply == first, (reply, first)
                        assert resumed == output, (resumed, output)
                        with connection(native_dsn) as inspect:
                            assert inspect("SELECT count(*) FROM of_native_players WHERE last_join>=registered_at AND profile_played") == ["1"]
                        result["rust_saved_rooms"] = check_saved_room(native_profile,ports[1],ports[0])
                        result["executable_sha256"] = hashlib.sha256(args.binary.read_bytes()).hexdigest()
                finally:
                    admin("DROP DATABASE " + name)

        if args.psql:
            archive = root / "synthetic-backup.zip"
            invoke(state_cmd, "backup", archive)
            dsn = os.environ["OFSF_DATABASE_URL"]
            pg = urlsplit(dsn)
            name = "offline_report_" + uuid4().hex
            with connection(dsn) as admin:
                admin("CREATE DATABASE " + name)
                try:
                    pg_env = dict(os.environ, PGHOST=pg.hostname, PGPORT=str(pg.port or 5432),
                                  PGUSER=unquote(pg.username or ""), PGPASSWORD=unquote(pg.password or ""),
                                  PGDATABASE=name)
                    for operation in ("refresh", "verify"):
                        cmd = ["postgres-report", operation, archive, "--psql", args.psql.resolve()]
                        report = json.loads(invoke(direct, *cmd, env=pg_env))
                        assert report == json.loads(invoke(wrapper, *cmd, env=pg_env))
                        assert report["players"] == 1 and report["profiles"] == 1
                        result["postgres_report_" + operation] = report
                finally:
                    admin("DROP DATABASE " + name)
    print(json.dumps(result, indent=2))
    if args.report:
        args.report.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--legacy", required=True, type=Path)
    parser.add_argument("--client", type=Path)
    parser.add_argument("--release", default="2026-11-25-19-54-41")
    parser.add_argument("--psql", type=Path, help="Enable report comparisons using a disposable PostgreSQL database")
    parser.add_argument("--report", type=Path, help="Write the compared outputs and ZIP digest")
    parser.add_argument("--binary", type=Path, help="Exercise check-player against an independently started Rust candidate too")
    parser.set_defaults(manager=False, package=None, workers=2)
    run(parser.parse_args())
