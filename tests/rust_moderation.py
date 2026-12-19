"""Synthetic operator decisions, normal game traffic and timed restrictions on loopback."""
from argparse import ArgumentParser
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
from http.client import HTTPConnection
from itertools import count
import json
import os
from pathlib import Path
import secrets
import sys
from time import monotonic, sleep, time
from urllib.parse import urlsplit

from rust_scene_federation import ROOT, database, native_process, of_rebuild, test_ports


def run(binary, legacy):
    assert urlsplit(os.environ["OFSF_DATABASE_URL"]).hostname == "127.0.0.1"
    of_rebuild.load_legacy(legacy)
    sys.path.insert(0, str(legacy / "tests"))
    from test_game_realm import encode, join_after_intro, login, MsgId, pb, receive
    http, game, manager = test_ports(3)
    packets = count(21000)
    owner = secrets.token_urlsafe(32)

    def call(port, path, data=None, *, expected=(200,), cookie=None, with_status=False):
        assert port in (http, manager)
        with closing(HTTPConnection("127.0.0.1", port, timeout=15)) as conn:
            headers = {"Content-Type": "application/json"}
            if cookie:
                headers["Cookie"] = cookie
            elif port == manager:
                headers["Authorization"] = "Bearer " + owner
            conn.request("GET" if data is None else "POST", path,
                         json.dumps(data) if data is not None else None, headers)
            r = conn.getresponse()
            body = json.load(r)
            assert r.status in expected, (path.split("?")[0], r.status, body.get("error"))
            if path.endswith("auth/login"):
                return r.getheader("Set-Cookie").split(";", 1)[0]
            result = body.get("result", body)
            return (r.status, result) if with_status else result

    def account(op, data, *status):
        return call(http, "/local/v1/accounts/" + op, data, expected=status or (200, 201))

    def op(name, data=None, expected=200, cookie=None):
        return call(manager, "/admin/v1/operations/" + name, data, expected=(expected,), cookie=cookie)

    def operator(username, permissions):
        pw = secrets.token_urlsafe(28)
        fields = dict(username=username, password=pw)
        call(manager, "/admin/v1/operators", dict(**fields, operations=permissions), expected=(200, 201))
        return call(manager, "/admin/v1/auth/login", fields)

    def player(name):
        credentials = dict(username="duty-" + name, password=secrets.token_urlsafe(24))
        result = account("register", dict(**credentials, nickname=name))
        return credentials, result["slot"]

    @contextmanager
    def connect(who):
        credentials, slot = who
        session = account("login", credentials)
        ticket = account("launch", dict(slot=slot, ticket=session["ticket"]))
        sock, _, uid = login(game, ticket["ticket"])
        with sock:
            sock.settimeout(8)
            join_after_intro(sock)
            yield sock, uid

    def rpc(sock, method, **data):
        packet = next(packets)
        body = getattr(pb, method + "Req")(**data).SerializeToString()
        sock.sendall(encode(getattr(MsgId, method + "Req"), body, packet))
        for _ in range(350):
            h, b = receive(sock)
            if h.msg_id == getattr(MsgId, method + "Rsp") and h.packet_id == packet:
                return getattr(pb, method + "Rsp").FromString(b)
        raise AssertionError(method)

    def chat(sock, text, kind=1, target=0):
        return rpc(sock, "SendChatMsg", type=kind, text=text, player_id=target).status

    def wait_for(wanted, who):
        until = monotonic() + 6
        while True:
            result = op("incidents.list?state=open&limit=100")
            found = {r["category"]: r for r in result["incidents"] if r["uid"] == who}
            assert result["dropped"] == 0
            if set(wanted) <= set(found):
                return found
            assert monotonic() < until, (wanted, sorted(found))
            sleep(.08)

    with database() as (dsn, sql), database() as (operators, _):
        env = dict(os.environ, OFSF_DATABASE_URL=dsn, OFSF_OPERATOR_DATABASE_URL=operators,
                   OF_ACCOUNT_REGISTRATION="open", OFSF_REQUIRE_ACCOUNT_CHALLENGE="0",
                   OF_ADMIN_PORT=str(manager), OF_ADMIN_TOKEN=owner)
        def running():
            return native_process(binary, legacy / "resources", env, http, game)

        with running():
            for permission in ("safety.set", "incidents.review"):
                call(manager, "/admin/v1/operators",
                     dict(username="incomplete", password=secrets.token_urlsafe(28), operations=[permission]),
                     expected=(400,))
            observer = operator("reviewer", ["incidents.list", "incidents.review", "safety.get"])
            limited = operator("moderator", ["accounts.mute", "accounts.unmute", "accounts.mutes"])
            op("accounts.mute", {}, 403, observer)
            op("accounts.ban", {}, 403, limited)
            op("incidents.list", None, 403, limited)
            op("safety.set", {}, 403, observer)
            cfg = op("safety.get", cookie=observer)
            assert not cfg["revision"] and len(cfg["rules"]) == 10
            rules = [{k: r[k] for k in ("category", "warn", "kick")} for r in cfg["rules"]]
            change = dict(revision=0, rules=rules, chat=dict(cfg["chat"], world_ms=150))
            for r in rules:
                # Listen at low thresholds without sending heavy traffic.
                r.update(warn=1, kick=0)
            op("safety.set", dict(change, rules=rules[:-1]), 400)
            op("safety.set", dict(change, chat=dict(change["chat"], repeat_seconds=0)), 400)
            op("safety.set", dict(change, rules=[dict(rules[0], kick=2), *rules[1:]]), 400)
            updated = op("safety.set", change)
            assert updated["revision"] == 1 and updated["chat"]["world_ms"] == 150
            op("safety.set", change, 409)
            a, b = player("Alice"), player("Bob")
            ref = dict(account_ref=a[1])
            mute = dict(ref, reason="值班记录")
            op("accounts.mute", dict(mute, reason=" "), 400)
            op("accounts.ban", dict(mute, expires_at=1), 400)
            op("accounts.ban", dict(mute, duration_seconds=0), 400)
            op("accounts.mute", dict(mute, duration_seconds=10, expires_at=int(time()) + 80), 400)
            with connect(a) as (sock, uid), connect(b) as (other, bob):
                assert chat(sock, "在这里\n我要加几个字") == 1
                assert chat(sock, "太快") == 240
                sleep(.18)
                assert chat(sock, "ＭOD 世 界") == 1
                sleep(.18)
                assert chat(sock, "mod世界") == 1
                sleep(.18)
                assert chat(sock, "MoD世界") == 240
                assert chat(sock, "换一句") == 1
                assert chat(other, "mod世界") == 1
                active = op("accounts.mute", dict(mute, duration_seconds=180), cookie=limited)
                assert active["muted"] and active["expires_at"] > time() + 165
                assert chat(sock, "禁言期间") == 210
                assert chat(sock, "附近也不能发", 0) == 210
                assert chat(sock, "不能私聊", 2, bob) == 210
                assert chat(other, "可以收到", 2, uid) == 1
                summary = op("accounts.find?field=uid&value=" + str(uid))["accounts"][0]
                assert summary["muted"] and not summary["banned"]
                assert active["revision"] == summary["mute_revision"]
                op("accounts.mute", dict(mute, duration_seconds=1), 409, limited)
                op("accounts.unmute", dict(ref, revision=active["revision"] + 1), 409, limited)
                assert op("accounts.unmute", dict(ref, revision=active["revision"]), cookie=limited)["changed"]
                assert chat(sock, "恢复发言", 0) == 1
                # Only player input is counted, not another player's packets or server deliveries.
                rpc(sock, "SendAction", action_id=1190)
                rpc(sock, "SendAction", action_id=0)
                msg = pb.PlayerSceneRecordReq()
                follower = msg.data.char_recorder_data_lst.add(char_id=202003)
                follower.data_lst.add(sync_type=2, framestamp=2, command_type=1)
                actor = msg.data.char_recorder_data_lst.add(char_id=101001)
                actor.data_lst.add(sync_type=2, framestamp=6, command_type=2)
                actor.data_lst.add(sync_type=2, framestamp=7, command_type=1)
                actor.data_lst.add(sync_type=2, framestamp=7, command_type=1)
                actor.data_lst.add(sync_type=2, framestamp=8, command_type=3)
                sock.sendall(encode(MsgId.PlayerSceneRecordReq, msg.SerializeToString(), next(packets)))
                sleep(.18)
                assert chat(sock, "检查回执") == 1
                findings = wait_for(["actions","fireworks","skills","chat_speed","movement","login","chat_repeat"], uid)
                assert findings["skills"]["peak"] == 1
                assert not any(r["kicked"] for r in findings.values())
                assert "禁言期间" not in json.dumps(findings, ensure_ascii=False)
                case = findings["fireworks"]
                review = dict(id=case["id"], revision=case["revision"], state="dismissed", note="正常动作")
                op("incidents.review", dict(review, revision=case["revision"] + 1), 409, observer)
                # Two independent reviewers acting on the same displayed revision.
                from threading import Barrier
                barrier = Barrier(2)

                def verdict(cookie):
                    barrier.wait(timeout=10)
                    status, response = call(manager,"/admin/v1/operations/incidents.review",
                                            review, expected=(200,409), cookie=cookie, with_status=True)
                    if status == 200:
                        assert response["state"] == "dismissed"
                    return status

                with ThreadPoolExecutor(2) as pool:
                    assert sorted(pool.map(verdict, [observer, None])) == [200,409]
                op("incidents.review", review, 409, observer)
                reviewed = op("incidents.list?state=dismissed")["incidents"]
                assert reviewed[0]["note"] == "正常动作" and reviewed[0]["reviewer"]
                first = op("incidents.list?limit=1")
                assert first["next_before"] and first["open_count"] > 1
                older = op("incidents.list?limit=1&before=" + str(first["next_before"]))
                assert older["incidents"][0]["id"] != first["incidents"][0]["id"]
                op("accounts.mute", mute)
                op("accounts.mute", dict(mute, account_ref=b[1], duration_seconds=1))
                page = op("accounts.mutes?limit=1", cookie=limited)
                assert page["mutes"][0]["uid"] == bob and page["mutes"][0]["actor"]
                older = op("accounts.mutes?before=" + str(page["next_before"]))
                assert older["mutes"][0]["uid"] == uid and older["mutes"][0]["expires_at"] is None
                sleep(1.1)
                assert chat(other, "自动恢复") == 1
                assert len(op("accounts.mutes")["mutes"]) == 1
                ban = op("accounts.ban", dict(mute, duration_seconds=120, account_ref=b[1]))
                assert ban["kicked"] and ban["banned"] and 110 < ban["expires_at"] - time() < 123
                account("login", b[0], 403)
                op("accounts.unban", dict(account_ref=b[1], revision=ban["revision"]+1), 409)
                assert op("accounts.bans")["bans"][0]["uid"] == bob
                # Move the deadline only after proving SQL denied login. A debug
                # password check can itself take more than two seconds.
                sql(f"UPDATE of_native_bans SET expires=now()+interval '500 milliseconds' WHERE uid={bob}")
                rpc(sock, "PlayerOffline")
                wait_for(["logout"], uid)
            assert not sql("SELECT seq FROM of_native_messages WHERE content='禁言期间'")
            assert op("realm.stop", {})["requested"]
        with running():
            assert op("safety.get") == updated
            assert op("incidents.list?state=dismissed")["incidents"][0]["note"] == "正常动作"
            with connect(a) as (sock, _):
                assert chat(sock, "依然禁言") == 210
                op("accounts.unmute", ref)
                assert chat(sock, "已解除") == 1
            sleep(.55)
            assert not op("accounts.bans")["bans"]
            with connect(b) as (other, _):
                assert chat(other, "已解封") == 1
            commands = {row["command"] for row in op("audit.list")["records"]}
            assert {"accounts.mute","accounts.unmute","accounts.ban","incidents.review","safety.set"} <= commands
    print("PASS moderation: live settings, actor permissions, normalized consecutive chat, timed restrictions, login, gestures, skills, evidence, review, restart")


if __name__ == "__main__":
    p = ArgumentParser()
    p.add_argument("--binary", type=Path, default=ROOT / "target/debug/of-game-server.exe")
    p.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    args = p.parse_args()
    run(args.binary.resolve(), args.legacy.resolve())
