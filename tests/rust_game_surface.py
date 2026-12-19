"""Check every 1.1.12 request envelope on a new local PG realm.

Default protobuf values deliberately exercise normal validation replies. This
is not evidence of a successful purchase, quest, or other business transition.
"""
import argparse
from collections import Counter
from contextlib import ExitStack, closing
import hashlib
from itertools import count
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
from tempfile import TemporaryDirectory

from rust_manager_mod_browser import isolated_postgres, request as admin_request
from rust_native_load import fixture
from rust_scene_federation import ROOT, of_rebuild, database, native_process, test_ports


# Five disabled upstream services and two unimplemented requests. A FAIL
# response is expected here. A missing business route elsewhere is a regression.
FALLBACK = {2201, 2203, 2263, 2521, 2571, 2573}


def run(args):
    of_rebuild.load_legacy(args.legacy)
    sys.path.insert(0, str(args.legacy / "tests"))
    from test_game_realm import MsgId, pb, encode, receive

    commands = {n: name for name, n in vars(MsgId).items() if name.endswith("Req")}
    routes = json.loads(subprocess.check_output([args.binary, "--list-routes"], timeout=20))["game"]
    route = {r["id"]: r for r in routes}
    assert len(route) == len(routes)
    assert commands.keys() - route.keys() == FALLBACK and not route.keys() - commands.keys()
    for n, row in route.items():
        assert row["name"] == commands[n]
        assert row["response"] == getattr(MsgId, commands[n][:-3] + "Rsp"), row

    results = {}
    with ExitStack() as stack:
        stack.enter_context(isolated_postgres(args.pg_bin))
        realm, query = stack.enter_context(database())
        http, game, admin = test_ports(3)
        token = secrets.token_urlsafe(32)
        env = dict(os.environ, OFSF_DATABASE_URL=realm, OF_ADMIN_PORT=str(admin),
                   OF_ADMIN_TOKEN=token, OFSF_ADMIN_INITIAL_PASSWORD=secrets.token_urlsafe(24))
        stack.enter_context(native_process(args.binary, args.legacy / "resources", env, http, game))
        temp = Path(stack.enter_context(TemporaryDirectory()))
        tokens = temp / "fixture"
        fixture(query, tokens, 32, 32)
        grants = iter(tokens.read_text(encoding="ascii").splitlines())
        seq = count(30001)

        def exchange(stream, n, **fields):
            request = commands[n]
            reply = request[:-3] + "Rsp"
            expected_id = getattr(MsgId, reply)
            packet = next(seq)
            data = getattr(pb, request)(**fields)
            stream.sendall(encode(n, data.SerializeToString(), packet))
            for _ in range(512):
                head, data = receive(stream)
                if n == 1203 and head.msg_id == MsgId.PlayerSceneSyncDataNotice:
                    msg = pb.PlayerSceneSyncDataNotice.FromString(data)
                    assert head.packet_id == 0 and msg.data
                    return "movement", msg.status
                if head.packet_id == packet and head.msg_id == expected_id:
                    msg = getattr(pb, reply).FromString(data)
                    return "reply", msg.status
            raise AssertionError(f"missing {reply}")

        def login():
            stream = stack.enter_context(closing(socket.create_connection(("127.0.0.1", game), 8)))
            stream.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            for n, fields in ((1001, dict(login_token=next(grants))),
                              (1003, dict(os_name="Android", is_reconnect=True)),
                              (1005, {})):
                results[n] = exchange(stream, n, **fields)
                assert results[n] == ("reply", pb.StatusCode_OK), (n, results[n])
            return stream

        stream = login()
        # A reward pool identifier alone is not a usable inventory item.
        assert exchange(stream, 1959, item_id=650, num=1) == ("reply", pb.StatusCode_BAD_REQ)
        for n in sorted(set(commands) - {1001, 1003, 1005, 1009}) + [1009]:
            fields = {}
            if n == 1201:
                fields = dict(scene_id=9999, channel_label=1)
            if n == 1203:
                fields = dict(data=pb.PlayerRecorderData(char_recorder_data_lst=[
                    pb.CharacterRecorderData(char_id=101001, pos=pb.Vector3(x=812))]))
            try:
                results[n] = exchange(stream, n, **fields)
            except (OSError, EOFError, AssertionError) as error:
                print(f"{n} {commands[n]}: {type(error).__name__}", flush=True)
                results[n] = ("error", None)
                stream.close()
                stream = login()
        status, reply = admin_request(admin, "GET", "/admin/v1/operations/realm.telemetry", token)
        assert status == 200
        runtime = reply["result"]["runtime"]
        missing = sorted(r["id"] for r in runtime["frequent_missing_requests"])
    def row(n, name):
        result, status = results[n]
        reply = "PlayerSceneSyncDataNotice" if n == 1203 else name[:-3] + "Rsp"
        return dict(id=n, name=name, domain=route.get(n, {}).get("domain", "fallback"),
                    result=result, expected_id=getattr(MsgId, reply), response=reply,
                    status=status, status_name=pb.StatusCode.Name(status) if status is not None else None)

    rows = [row(n, name) for n, name in sorted(commands.items())]
    summary = dict(requests=len(rows), routes=len(route), observed_fallbacks=missing,
                   routes_by_domain=dict(sorted(Counter(r["domain"] for r in routes).items())),
                   replies=dict(Counter(r["result"] for r in rows)),
                   statuses=dict(Counter(str(r["status"]) for r in rows)))
    print(json.dumps(summary))
    if args.output:
        report = dict(scope="Envelope and protobuf response checks with mostly default fields. "
                            "A non-success status is often the expected validation reply.",
                      binary_sha256=hashlib.sha256(args.binary.read_bytes()).hexdigest(),
                      summary=summary, requests=rows)
        args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    assert all(results[n] == ("reply", pb.StatusCode_FAIL) for n in FALLBACK)
    assert results[2305] == ("reply", pb.StatusCode_BAD_REQ)
    assert results[1451] == ("reply", pb.StatusCode_CFG_NOT_FOUND)
    assert results[1959] == ("reply", pb.StatusCode_BAD_REQ)
    assert missing == sorted(FALLBACK) and runtime["unimplemented_requests"] == len(FALLBACK)
    assert all(kind != "error" and status is not None for kind, status in results.values())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/of-game-server.exe")
    parser.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    parser.add_argument("--pg-bin", type=Path, default=ROOT / ".local/pg/bin")
    parser.add_argument("--output", type=Path)
    options = parser.parse_args()
    for key in ("binary", "legacy", "pg_bin"):
        setattr(options, key, getattr(options, key).resolve(strict=True))
    run(options)
