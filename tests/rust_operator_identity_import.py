"""Exercise legacy Manager credentials and ACLs through the Rust HTTP Manager after offline import."""
import argparse
from contextlib import closing, ExitStack
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import patch
from urllib.parse import urlsplit, urlunsplit
from uuid import uuid4

sys.path.insert(0, str(Path(__file__).resolve().parent))
from archive_retirement import ROOT, connection
from archive_roundtrip import of_rebuild, test_ports
from rust_native_tls import serving


def run(binary, legacy, script):
    of_rebuild.load_legacy(legacy)
    sys.path.insert(0, str(legacy / "tests"))
    from realm_admin import OPERATIONS
    from realm_admin_accounts import Operators
    from test_native_player_gateway import certificates
    base = os.environ["OFSF_DATABASE_URL"]
    with ExitStack() as cleanup:
        admin = cleanup.enter_context(connection(base))
        def database():
            name = "manager_" + uuid4().hex
            admin("CREATE DATABASE " + name)
            cleanup.callback(admin, "DROP DATABASE " + name + " WITH (FORCE)")
            return urlunsplit(urlsplit(base)._replace(path="/" + name))
        operator_db, realm_db = database(), database()
        with connection(operator_db) as target:
            target("CREATE SCHEMA AUTHORIZATION CURRENT_USER")
        temp = Path(cleanup.enter_context(TemporaryDirectory(prefix="operator-import-")))
        operators = Operators(temp / "realm", OPERATIONS)
        user, core = "普通运营员", "维护Ａ员"
        old_pwd, core_pwd = secrets.token_urlsafe(20) + "\t特", secrets.token_urlsafe(20)
        operators.create(user, old_pwd, "operator", ["realm.status"])
        operators.create(core, core_pwd, "root", [])
        old_token, _ = operators.login(user, old_pwd)
        cmd = [sys.executable, "-B", str(script), "--source", str(operators.path)]
        def migration(target):
            return subprocess.run(cmd, env=dict(os.environ, OFSF_OPERATOR_DATABASE_URL=target),
                                  capture_output=True, timeout=25)
        def status(target):
            attempt = migration(target)
            assert not attempt.returncode, attempt.stderr.decode(errors="replace")[-650:]
            return json.loads(attempt.stdout)["status"]
        assert status(operator_db) == "imported"
        assert status(operator_db) == "already_imported"
        ports = test_ports(4)
        manager = ports[3]
        def request(path, body=None, cookie=None):
            headers = {"Content-Type": "application/json"}
            if cookie:
                headers["Cookie"] = cookie
            with closing(HTTPConnection("127.0.0.1", manager, timeout=10)) as c:
                c.request("POST" if body is not None else "GET", "/admin/v1/" + path,
                          json.dumps(body) if body is not None else None, headers)
                res = c.getresponse()
                return res.status, (res.getheader("Set-Cookie") or "").split(";")[0]
        args = SimpleNamespace(binary=binary, package=None, workers=2, legacy=legacy, manager=True)
        with patch.dict(os.environ, {"OFSF_OPERATOR_DATABASE_URL": operator_db}):
            os.environ.pop("OFSF_ADMIN_INITIAL_PASSWORD", None)
            with serving(args, realm_db, certificates(temp), ports, False, secrets.token_urlsafe(32)):
                assert request("auth/session", cookie=f"of_admin_{manager}={old_token}")[0] == 401
                wrong, _ = request("auth/login", {"username":user, "password":"wrong-password"})
                assert wrong == 401, ("login with an incorrect password", wrong)
                code, worker = request("auth/login", {"username":user, "password":old_pwd})
                assert code == 200 and worker, ("ordinary login", code)
                assert request("operations/realm.status", cookie=worker)[0] == 200
                assert request("operators", cookie=worker)[0] == 403
                assert request("operations/update-warning", {"operation_id":uuid4().hex}, worker)[0] == 403
                code, owner = request("auth/login", {"username":core, "password":core_pwd})
                assert code == 200 and owner, ("core login", code)
                assert request("operators", cookie=owner)[0] == 200
        assert status(operator_db) == "already_imported"
        assert migration(realm_db).returncode != 0
        operators.permissions(user, ["realm.status", "capacity.get"])
        assert migration(operator_db).returncode != 0
        with connection(operator_db) as query:
            assert query("SELECT array_to_string(permissions,',') FROM of_manager_operators WHERE NOT is_root") == ["realm.status"]
            assert query("SELECT count(*) FROM of_manager_operators") == ["3"]
    print("PASS old passwords, Chinese usernames, delegated ACLs, root role, old session expiry, exact replay, changed ACL refusal, wrong-target refusal")


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--binary", type=Path, required=True)
    cli.add_argument("--legacy", type=Path, default=ROOT.parent/"OverField-Server")
    cli.add_argument("--tool", type=Path, default=ROOT/"tools/import_operator_accounts.py")
    args = cli.parse_args()
    run(args.binary.resolve(strict=True), args.legacy.resolve(strict=True), args.tool.resolve(strict=True))
