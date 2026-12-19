"""Test the Rust Sakura operator API with two local realms and synthetic mailboxes.

No provider client, agent, credentials, existing control files or live endpoints
are used. The two realms deliberately have the same line and audit identifiers.
"""
from argparse import ArgumentParser
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from hashlib import sha256
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import secrets
from tempfile import TemporaryDirectory
from threading import Barrier
from time import monotonic, sleep, time

from rust_manager_mod_browser import isolated_postgres
from rust_scene_federation import ROOT, database, native_process, test_ports


VIEW, MANAGE = "sakura.lines", "sakura.manage"
READ, EDIT = "operations/" + VIEW, "operations/" + MANAGE
BASE = ["realm.status", "operators.create", "operators.delete"]
SPECIAL = [VIEW, MANAGE]
TERMINAL = ("unavailable", "invalid", "expired", "unknown")


def encoded(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode()


def replace(path, value):
    staging = path.with_suffix(".new")
    staging.write_bytes(encoded(value))
    staging.replace(path)


def line(number, public_port):
    # Same display name and node. Only the ID, port and revision identify the route.
    now = int(time())
    value = dict(id=number, name="游戏入口", label="测试节点", node=7, port=public_port,
                 online=True, restricted=False, note="", maintenance=False,
                 traffic_at=now, traffic=[[now - 7200, 0], [now, 12345]])
    fields = [number, value["name"], value["node"], public_port, 15001, "", False]
    value["revision"] = sha256(encoded(fields)).hexdigest()
    return value


def note(route, text="测试备注，仅写入信箱"):
    return dict(id=route["id"], expected_revision=route["revision"], action="note", note=text)


def maintenance(route, enabled=True):
    return dict(id=route["id"], expected_revision=route["revision"],
                action="maintenance", maintenance=enabled)


def change(body):
    return dict(id=body["id"], expected_revision=body["expected_revision"],
                edit={k: v for k, v in body.items() if k not in ("id", "expected_revision")})


def receipt(number, outcome):
    return dict(request=number, at=int(time()), outcome=outcome)


class Realm:
    def __init__(self, stack, args, directory, offset):
        http, game, self.port = test_ports(3)
        realm, self.query = stack.enter_context(database())
        operators, self.identity = stack.enter_context(database())
        self.command = directory / "inbox/command.json"
        self.status = directory / "runtime/status.json"
        self.command.parent.mkdir(parents=True)
        self.status.parent.mkdir()
        self.first, self.second = line(71, offset + 1), line(72, offset + 2)
        self.publish()
        self.password = secrets.token_urlsafe(24)
        env = dict(os.environ, OFSF_DATABASE_URL=realm, OFSF_OPERATOR_DATABASE_URL=operators,
                   OF_ADMIN_PORT=str(self.port), OF_ADMIN_TOKEN=secrets.token_urlsafe(32),
                   OFSF_ADMIN_INITIAL_PASSWORD=self.password, OFSF_SAKURA_CONTROL=str(directory))
        stack.enter_context(native_process(args.binary, args.resources, env, http, game))
        self.root = self.login("root")

    def publish(self, **overrides):
        now = int(time())
        account = dict(sampled_at=now, used_today=987654, remaining=1234567,
                       history_at=now, daily=[["2026-12-16", 987654]])
        report = dict(sampled_at=now, attempted_at=now, provider_error=False, excluded=1,
                      lines=[self.second, self.first], account=account, receipt=None)
        report.update(overrides)
        replace(self.status, report)

    def call(self, session, path, data=None, expect=200, error=None):
        with closing(HTTPConnection("127.0.0.1", self.port, timeout=40)) as conn:
            conn.request("GET" if data is None else "POST", "/admin/v1/" + path,
                         None if data is None else encoded(data),
                         {"Content-Type": "application/json", "Cookie": session})
            response = conn.getresponse()
            payload = json.loads(response.read())
            code = payload.get("error", {}).get("code")
            assert response.status in ((expect,) if isinstance(expect, int) else expect), (
                path, response.status, code, expect)
            if error:
                assert code == error, (code, error)
            if path == "auth/login":
                cookie = (response.getheader("Set-Cookie") or "").split(";")[0]
                assert cookie and payload["result"]["username"] == data["username"]
                return cookie
            if response.status != 200:
                assert "result" not in payload
                return code
            return payload["result"]

    def login(self, name):
        return self.call("", "auth/login", dict(username=name, password=self.password))

    def create(self, session, name, grants, expect=200, error=None):
        request = dict(username=name, password=self.password, operations=grants)
        return self.call(session, "operators", request, expect, error)

    def grant(self, session, account, grants, expect=200, error=None):
        request = dict(username=account["username"], revision=account["revision"], operations=grants)
        return self.call(session, "operators/permissions", request, expect, error)

    def submit(self, session, body):
        reply = self.call(session, EDIT, body)
        number = reply["request"]
        assert reply == dict(request=number, queued=True) and number > 0
        wire = json.loads(self.command.read_bytes())
        assert wire == dict(request=number, issued_at=wire["issued_at"], change=change(body))
        assert abs(time() - wire["issued_at"]) < 10
        assert self.call(self.root, READ)["pending"] == number
        return number

    def audit(self, number, actor, detail, outcome):
        end = monotonic() + 10
        while True:
            row, = self.query(f"""SELECT json_build_array(actor,operation,detail::json,outcome)::text
                                  FROM of_native_management_audit WHERE seq={int(number)}""")
            values = json.loads(row)
            assert values[:3] == [actor, MANAGE, detail], "unexpected audit scope or detail"
            if values[3] == outcome:
                return
            assert values[3] == "prepared" and monotonic() < end, (number, outcome, values[3])
            sleep(.08)


def permissions(a):
    root = a.root
    assert set(SPECIAL) <= set(a.call(root, "operators")["grantable_operations"])
    a.create(root, "missing-view", [MANAGE], 400, "sakura_view_required")
    owner = a.create(root, "branch", BASE + SPECIAL)
    peer = a.create(root, "opsrunner", BASE + ["maintenance.list", "delivery.manage"])
    assert not set(SPECIAL).intersection(peer["operations"])
    branch, ordinary = a.login("branch"), a.login("opsrunner")
    a.call(ordinary, READ, expect=403)
    a.call(ordinary, EDIT, note(a.first), 403)
    directory = a.call(branch, "operators")
    assert not set(SPECIAL).intersection(directory["grantable_operations"])
    for grants in ([VIEW], SPECIAL):
        a.create(branch, "indirect", grants, 403)
    child = a.create(branch, "editor", ["realm.status"])
    a.grant(branch, child, SPECIAL, 403)
    a.grant(root, child, [MANAGE], 400, "sakura_view_required")
    child = a.grant(root, child, SPECIAL)
    assert set(child["direct_permissions"]) == set(SPECIAL)
    assert not a.call(branch, "operators")["accounts"][0]["can_delete"]
    a.call(branch, "operators/delete", dict(username="editor", revision=child["revision"]), 403)
    a.grant(root, owner, BASE)
    a.call(branch, READ, expect=401)
    editor = a.login("editor")
    current = a.call(editor, READ)
    assert current["fresh"] and current["enabled"] and current["pending"] is None
    assert current["report"]["lines"] == [a.second, a.first]
    assert current["report"]["account"]["used_today"] == 987654
    assert current["report"]["recent"] == []  # Report predating the receipt history field.
    assert not a.command.exists()
    return child, editor


def validation(a, editor):
    request = note(a.first)
    invalid = [dict(request, **{key: 1}) for key in
               ("port", "node", "local_port", "url", "target", "maintenance", "request", "revision")]
    invalid += [dict(request, id=0), dict(request, id=2**32), dict(request, action="delete"),
                dict(request, note="注" * 65), dict(request, note="a\nb"),
                dict(request, expected_revision="x" * 64), maintenance(a.first, 1)]
    for payload in invalid:
        a.call(editor, EDIT, payload, 400)
    a.call(editor, EDIT, dict(request, expected_revision=a.second["revision"]), 409, "sakura_changed")
    a.call(editor, EDIT, dict(request, id=9999), 409, "sakura_changed")
    for status in [dict(provider_error=True), dict(sampled_at=int(time()) - 151),
                   dict(sampled_at=int(time()) + 500)]:
        a.publish(**status)
        assert not a.call(editor, READ)["fresh"]
        a.call(editor, EDIT, request, 503, "sakura_unavailable")
    a.publish(unexpected=True)
    a.call(editor, READ, expect=503, error="sakura_unavailable")
    a.publish()
    assert not a.command.exists()
    return len(invalid)


def queue(a, editor):
    before = a.status.read_bytes()
    for issued in (int(time()) - 61, int(time()) + 60):
        replace(a.command, dict(request=99999, issued_at=issued, change=change(note(a.second))))
        assert a.call(editor, READ)["pending"] is None
    gate = Barrier(2)
    def compete(body):
        gate.wait(8)
        return a.call(editor, EDIT, body, (200, 409))
    edits = [note(a.first, "注" * 64), maintenance(a.second)]
    with ThreadPoolExecutor(2) as pool:
        replies = list(pool.map(compete, edits))
    assert replies.count("sakura_busy") == 1
    winner = 1 - replies.index("sakura_busy")
    number = replies[winner]["request"]
    original = a.command.read_bytes()
    assert json.loads(original)["change"] == change(edits[winner])
    assert a.status.read_bytes() == before
    unrelated = receipt(number + 500, "stored")
    sending = receipt(number, "sending")
    waiting = [(unrelated, []), (sending, []), (None, [sending]), (None, [unrelated])]
    for signal, recent in waiting:
        a.publish(receipt=signal, recent=recent)
        assert a.call(editor, READ)["pending"] == number
        a.call(editor, EDIT, edits[1-winner], 409, "sakura_busy")
        assert a.command.read_bytes() == original
    first = receipt(number, "stored")
    # The most recent status is now empty but history retains a completion.
    # Both the view and the next queued edit must agree that this slot is free.
    a.publish(receipt=None, recent=[first])
    assert a.call(editor, READ)["pending"] is None
    repeat = a.submit(editor, edits[1-winner])
    second = receipt(repeat, "unchanged")
    a.publish(receipt=second, recent=[second, first])
    details = [dict(route=71, action="note"), dict(route=72, action="maintenance", enabled=True)]
    a.audit(number, "editor", details[winner], "stored")
    a.audit(repeat, "editor", details[1-winner], "unchanged")
    assert a.query("SELECT count(*) FROM of_native_management_audit WHERE operation='sakura.manage' "
                   "AND outcome='rejected'") == [str(2 + 3 + 1 + len(waiting))]
    # Complete several requests before the one-second reconciler next wakes.
    # Only the most recent completion can be the current receipt.
    history = [second, first]
    for outcome in TERMINAL:
        request = a.submit(editor, note(a.second, ""))
        latest = receipt(request, outcome)
        history.insert(0, latest)
        a.publish(receipt=latest, recent=history)
    for entry in history[:len(TERMINAL)]:
        a.audit(entry["request"], "editor", dict(route=72, action="note"), entry["outcome"])


def isolation(a, b, child, editor):
    assert not b.command.exists()
    old = a.command.read_bytes()
    b.call(b.root, EDIT, note(a.first), 409, "sakura_changed")
    assert not b.command.exists()
    # Match the next audit sequence without modifying a database sequence or
    # fabricating a command. Rejected stale edits consume their own audit IDs.
    def latest(realm):
        return int(realm.query("SELECT max(seq) FROM of_native_management_audit")[0])
    gap = latest(a) - latest(b)
    assert 0 <= gap < 32
    for _ in range(gap):
        b.call(b.root, EDIT, note(a.first), 409, "sakura_changed")
    beta = b.submit(b.root, maintenance(b.first))
    assert a.command.read_bytes() == old
    beta_wire = b.command.read_bytes()
    alpha = a.submit(editor, note(a.first))
    assert alpha == beta
    assert b.command.read_bytes() == beta_wire
    a.audit(alpha, "editor", dict(action="note", route=71), "prepared")
    child = a.grant(a.root, child, [VIEW])
    for path, body in [(READ, None), (EDIT, maintenance(a.first))]:
        a.call(editor, path, body, 401)
    viewer = a.login("editor")
    assert a.call(viewer, READ)["pending"] == alpha
    a.call(viewer, EDIT, note(a.second), 403)
    assert json.loads(a.command.read_bytes())["request"] == alpha
    a.publish(receipt=receipt(alpha + 500, "stored"), recent=[receipt(alpha, "conflict")])
    assert a.call(viewer, READ)["pending"] is None
    a.audit(alpha, "editor", dict(action="note", route=71), "conflict")
    assert b.call(b.root, READ)["pending"] == beta
    b.publish(receipt=receipt(beta, "stored"))
    b.audit(beta, "root", dict(action="maintenance", route=71, enabled=True), "stored")
    a.audit(alpha, "editor", dict(action="note", route=71), "conflict")
    assert b.command.read_bytes() == beta_wire
    a.grant(a.root, child, [])
    a.call(viewer, READ, expect=401)
    a.call(a.login("editor"), READ, expect=403)
    assert a.identity("SELECT count(*) FROM of_manager_identity_audit WHERE target='editor' "
                      "AND actor='root' AND action='operators.permissions'") == ["3"]


def exercise(args):
    with ExitStack() as stack:
        stack.enter_context(isolated_postgres(args.pg_bin.resolve(strict=True)))
        temp = Path(stack.enter_context(TemporaryDirectory(prefix="sakura-test-", dir=ROOT / "target/tmp")))
        a = Realm(stack, args, temp / "first", 20000)
        child, editor = permissions(a)
        print("PASS direct grants, dependency, non-delegation and unrelated operators", flush=True)
        invalid_count = validation(a, editor)
        print("PASS strict edit fields, stale provider state and mismatched revisions", flush=True)
        queue(a, editor)
        print("PASS concurrent writers, expired commands, sending and recent audit receipts", flush=True)
        b = Realm(stack, args, temp / "second", 21000)
        isolation(a, b, child, editor)
        print("PASS isolated line mailboxes, view-only downgrade, session revocation and auditing")
        return dict(binary_sha256=sha256(args.binary.read_bytes()).hexdigest(),
                    isolated_realms=2, synthetic_reports=True, provider_calls=0,
                    invalid_edits_rejected=invalid_count, concurrent_writers=2, queued_winners=1,
                    verified_outcomes=["rejected", "prepared", "stored", "unchanged", "conflict", *TERMINAL],
                    recent_only_completion=True, direct_grants=True, view_dependency=True, view_only=True,
                    revoked_sessions=True,
                    cross_line_conflict=True, same_request_id_isolation=True, independent_control_directories=True)


if __name__ == "__main__":
    cli = ArgumentParser(description=__doc__)
    cli.add_argument("--binary", type=Path, default=ROOT / "target/debug/of-game-server.exe")
    cli.add_argument("--pg-bin", type=Path, default=ROOT / ".local/pg/bin")
    cli.add_argument("--resources", type=Path, default=ROOT.parent / "OverField-Server/resources")
    cli.add_argument("--output", type=Path)
    args = cli.parse_args()
    args.binary, args.resources = args.binary.resolve(strict=True), args.resources.resolve(strict=True)
    result = exercise(args)
    if args.output:
        args.output.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
