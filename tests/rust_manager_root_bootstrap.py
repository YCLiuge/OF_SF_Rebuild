"""Exercise reserved operator names across bearer-only startup and later bootstrap."""
import argparse
from contextlib import ExitStack
import os
from pathlib import Path
import secrets
import subprocess

from rust_manager_browser import request
from rust_scene_federation import database, native_process, test_ports


def exercise(binary, resources):
    binary, resources = binary.resolve(), resources.resolve()
    http, game, manager = test_ports(3)
    token, password = secrets.token_urlsafe(32), secrets.token_urlsafe(24)
    with ExitStack() as stack:
        realm, _ = stack.enter_context(database())
        operators, sql = stack.enter_context(database())
        env = dict(os.environ, OFSF_DATABASE_URL=realm, OFSF_OPERATOR_DATABASE_URL=operators,
                   OF_ADMIN_TOKEN=token, OF_ADMIN_PORT=str(manager))
        env.pop("OFSF_ADMIN_INITIAL_PASSWORD", None)
        with native_process(binary, resources, env, http, game):
            for name in ("root", "Root", "ＲＯＯＴ"):
                status, reply = request(manager, "POST", "/admin/v1/operators", token, {
                    "username": name, "password": password, "operations": []})
                assert status == 409 and reply.get("error", {}).get("code") == "already_exists", (name, status)
            assert sql("SELECT count(*) FROM of_manager_operators") == ["0"]
            assert sql("SELECT count(*) FROM of_manager_identity_audit") == ["0"]

        env["OFSF_ADMIN_INITIAL_PASSWORD"] = password
        with native_process(binary, resources, env, http, game):
            status, reply = request(manager, "POST", "/admin/v1/auth/login", data={
                "username": "ＲＯＯＴ", "password": password})
            assert status == 200 and reply["result"]["role"] == "root"
            assert sql("SELECT count(*) FROM of_manager_operators WHERE is_root") == ["1"]

        # Simulate a pre-fix store. Additional legacy core accounts remain valid.
        sql("""INSERT INTO of_manager_operators(username,is_root,salt,verifier)
            SELECT 'legacy-core',true,salt,verifier FROM of_manager_operators WHERE username='root'""")
        sql("UPDATE of_manager_operators SET is_root=false,revision=7 WHERE username='root'")
        fingerprint = """SELECT md5(is_root::text || encode(salt,'hex') || encode(verifier,'hex')
            || permissions::text || revision::text) FROM of_manager_operators WHERE username='root'"""
        before = sql(fingerprint)
        env["OFSF_ADMIN_INITIAL_PASSWORD"] = secrets.token_urlsafe(24)
        result = subprocess.run([str(binary), "--workers", "2", "--resources", str(resources),
                                 "--http", f"127.0.0.1:{http}", "--game", f"127.0.0.1:{game}"],
                                env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=60)
        assert result.returncode != 0 and b"operator bootstrap conflict" in result.stderr
        assert sql(fingerprint) == before
        assert sql("SELECT username FROM of_manager_operators WHERE is_root") == ["legacy-core"]
    print("PASS reserved root spellings, deferred bootstrap, conflict diagnostics and preserved legacy roles")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--resources", type=Path, required=True)
    args = parser.parse_args()
    exercise(args.binary, args.resources)
