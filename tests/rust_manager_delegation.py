"""Verify delegated operator creation, independent game identities and per-grant revocation."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from hashlib import scrypt
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import secrets
from threading import Barrier

from rust_scene_federation import database, native_process, test_ports


CREATE, STATUS, TELEMETRY, SEARCH = "operators.create", "realm.status", "realm.telemetry", "accounts.find"


def exercise(binary, resources):
    http, game, manager = test_ports(3)
    names = ("root", "old-empty", "branch", "peer", "middle", "leaf", "plain", "great-grandchild")
    passwords = {name: secrets.token_urlsafe(24) for name in (*names, "direct-child")}

    def request(port, path, data=None, cookie=""):
        with closing(HTTPConnection("127.0.0.1", port, timeout=30)) as conn:
            conn.request("GET" if data is None else "POST", path,
                         json.dumps(data) if data is not None else None,
                         {"Content-Type": "application/json", "Cookie": cookie})
            res = conn.getresponse()
            return res.status, json.loads(res.read()), (res.getheader("Set-Cookie") or "").split(";")[0]

    def api(path, cookie="", data=None, expect=200):
        status, payload, session = request(manager, "/admin/v1/" + path, data, cookie)
        allowed = (expect,) if isinstance(expect, int) else expect
        assert status in allowed, (path, status, expect, payload.get("error"))
        return payload.get("result"), session

    def login(name):
        identity, cookie = api("auth/login", data={"username": name, "password": passwords[name]})
        assert cookie and identity["username"] == name
        return cookie

    def create(owner, name, grants, expect=200):
        row, _ = api("operators", owner, {"username": name, "password": passwords.get(name, secrets.token_urlsafe(24)),
                                         "operations": list(grants)}, expect)
        if row is not None:
            assert row["role"] == "operator" and set(row["operations"]) == set(grants)
        return row

    def edit(owner, name, grants, revision, expect=200):
        return api("operators/permissions", owner,
                   {"username": name, "operations": list(grants), "revision": revision}, expect)[0]

    def visible(cookie, children, grantable):
        directory, _ = api("operators", cookie)
        assert {row["username"] for row in directory["accounts"]} == set(children)
        assert set(directory["grantable_operations"]) == set(grantable)

    def operations(cookie):
        return set(api("auth/session", cookie)[0]["operations"])

    with ExitStack() as stack:
        realm, game_sql = stack.enter_context(database())
        identities, sql = stack.enter_context(database())
        # Old releases had neither creator metadata nor per-operation grant sources.
        sql("""CREATE TABLE of_manager_operators(username text PRIMARY KEY,
            is_root boolean NOT NULL DEFAULT false,salt bytea NOT NULL,verifier bytea NOT NULL,
            permissions text[] NOT NULL DEFAULT '{}',revision bigint NOT NULL DEFAULT 1)""")
        salt = secrets.token_bytes(16)
        verifier = scrypt(passwords["old-empty"].encode(), salt=salt, n=32768, r=8, p=1,
                          dklen=32, maxmem=64 * 1024 * 1024)
        sql(f"""INSERT INTO of_manager_operators(username,salt,verifier) VALUES
            ('old-empty',decode('{salt.hex()}','hex'),decode('{verifier.hex()}','hex'))""")
        env = dict(os.environ, OFSF_DATABASE_URL=realm, OFSF_OPERATOR_DATABASE_URL=identities,
                   OF_ADMIN_TOKEN=secrets.token_urlsafe(32), OF_ADMIN_PORT=str(manager),
                   OFSF_ADMIN_INITIAL_PASSWORD=passwords["root"], OF_ACCOUNT_REGISTRATION="open")
        stack.enter_context(native_process(binary.resolve(), resources.resolve(), env, http, game))
        root, legacy = login("root"), login("old-empty")
        assert not operations(legacy)
        api("operators", legacy, expect=403)
        create(legacy, "denied", [], 403)

        full = {CREATE, STATUS, TELEMETRY}
        branch_row = create(root, "branch", full)
        create(root, "peer", [STATUS])
        branch, peer = login("branch"), login("peer")
        visible(branch, [], full)
        middle_row = create(branch, "middle", full)
        middle = login("middle")
        create(branch, "overreach", [SEARCH], 403)
        leaf_row = create(middle, "leaf", full)
        create(middle, "plain", [STATUS])
        leaf, plain = login("leaf"), login("plain")
        create(leaf, "great-grandchild", [CREATE, STATUS])
        youngest = login("great-grandchild")
        visible(branch, ["middle"], full)
        visible(middle, ["leaf", "plain"], full)
        visible(leaf, ["great-grandchild"], full)
        for target in ("root", "branch", "peer", "middle"):
            edit(branch, target, [], 1, 403)
        for parameter in ("is_root", "role"):
            api("operators", branch, {"username": "forged", "password": passwords["leaf"],
                                      "operations": [], parameter: True if parameter == "is_root" else "root"}, 400)
        all_rows = api("operators", root)[0]["accounts"]
        assert {r["username"] for r in all_rows} == set(names)
        assert game_sql("SELECT count(*) FROM of_native_players WHERE username='leaf'") == ["0"]
        player_password = secrets.token_urlsafe(24)
        player = {"username": "leaf", "password": player_password}
        assert request(http, "/local/v1/accounts/register", dict(player, nickname="Independent"))[0] == 201
        api("auth/login", data=player, expect=401)
        assert request(http, "/local/v1/accounts/login", dict(player, password=passwords["leaf"]))[0] == 401

        edit(root, "leaf", full | {SEARCH}, leaf_row["revision"])
        api("auth/session", leaf, expect=401)
        leaf = login("leaf")
        visible(leaf, ["great-grandchild"], full | {SEARCH})
        create(leaf, "direct-child", [SEARCH])
        direct_child = login("direct-child")
        edits = edit(root, "branch", {CREATE, TELEMETRY}, branch_row["revision"])
        edit(root, "branch", [], branch_row["revision"], 409)
        for stale in (branch, middle, leaf, plain, youngest):
            api("auth/session", stale, expect=401)
        assert operations(peer) == {STATUS} and not operations(legacy)
        branch, middle, leaf, plain, youngest = map(login, ("branch", "middle", "leaf", "plain", "great-grandchild"))
        visible(branch, ["middle"], {CREATE, TELEMETRY})
        visible(middle, ["leaf", "plain"], {CREATE, TELEMETRY})
        visible(leaf, ["great-grandchild", "direct-child"], {CREATE, TELEMETRY, SEARCH})
        assert not operations(plain) and operations(youngest) == {CREATE}
        edit(root, "middle", [], middle_row["revision"], 409)
        create(middle, "overreach", [STATUS], 403)
        stripped = edit(root, "branch", [TELEMETRY], edits["revision"])
        for stale in (branch, middle, leaf, youngest):
            api("auth/session", stale, expect=401)
        assert not operations(plain)  # The second withdrawal never affected this session.
        leaf = login("leaf")
        assert operations(leaf) == {TELEMETRY, SEARCH}
        assert operations(direct_child) == {SEARCH}
        api("operators", leaf, expect=403)
        create(leaf, "denied", [], 403)
        direct_revision = api("auth/session", leaf)[0]["revision"]
        edit(root, "leaf", [TELEMETRY], direct_revision)
        api("auth/session", direct_child, expect=401)
        assert not operations(login("direct-child"))
        assert request(http, "/local/v1/accounts/login", player)[0] == 200
        assert sql("SELECT count(*) FROM of_manager_operators WHERE username IN ('forged','denied','overreach')") == ["0"]
        # Either ordering is valid. A stale authenticated creator must never
        # commit a grant after its parent lost that grant.
        restored = edit(root, "branch", full, stripped["revision"])
        branch = login("branch")
        start = Barrier(2, timeout=20)

        def racing_create():
            start.wait()
            return create(branch, "racing-child", [CREATE, STATUS], (200, 401, 403))

        with ThreadPoolExecutor(max_workers=1) as pool:
            attempt = pool.submit(racing_create)
            start.wait()
            edit(root, "branch", [TELEMETRY], restored["revision"])
            if attempt.result() is not None:
                assert sql("SELECT cardinality(permissions) FROM of_manager_operators WHERE username='racing-child'") == ["0"]
            else:
                assert sql("SELECT count(*) FROM of_manager_operators WHERE username='racing-child'") == ["0"]
    print("PASS migrated zero-grant operator, scoped directories, independent player login, four generations, "
          "root-only edits, per-operation cascading revocation, session invalidation and direct root grant")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--resources", required=True, type=Path)
    args = parser.parse_args()
    exercise(args.binary, args.resources)
