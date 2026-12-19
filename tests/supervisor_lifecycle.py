"""Exercise the real original and rebuilt supervisors on disposable state and PostgreSQL."""
import argparse
from contextlib import closing
import os
from pathlib import Path
import secrets
import socket
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import monotonic, sleep
from uuid import uuid4

sys.path.insert(0, str(Path(__file__).resolve().parent))
from archive_roundtrip import ROOT, of_rebuild, serving, test_ports


def run(build, original):
    legacy = of_rebuild.load_legacy(original)
    import archive
    sys.path.insert(0, str(original / "tests"))
    from test_realm_admin_http import request, api

    def invoke(command, env, expected=None):
        result = subprocess.run(command, env=env, timeout=75, capture_output=True, text=True)
        if expected is None:
            assert result.returncode == 0, result.stderr
        else:
            assert result.returncode and expected in result.stderr, (expected, result.stderr)

    def binding(state):
        path = state / "game.sqlite"
        if path.is_file():
            with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
                return archive.binding(db)

    with TemporaryDirectory(prefix="ofsf-lifecycle-") as temp:
        state = Path(temp) / "realm"
        marker = legacy.control_files(state)
        details = of_rebuild.endpoint_file(marker)
        cmd = [sys.executable, "-B", str(ROOT / "of_rebuild.py"), "--legacy", str(original),
               "--build-dir", str(build), "--state", str(state)]
        old_cmd = [sys.executable, "-B", str(original / "of.py"), "--state", str(state)]
        game, http, owner = test_ports(3)
        pg_env = dict(os.environ, OF_BIND="127.0.0.1", OF_GAME_HOST="127.0.0.1", OF_ADMIN_PORT="0",
                      OF_GAME_PORT=str(game), OF_HTTP_PORT=str(http), OF_REGISTRATION="closed")
        if not pg_env.get("OFSF_DATABASE_URL"):
            raise ValueError("Set OFSF_DATABASE_URL to a disposable test database.")
        other_env = dict(pg_env, OFSF_DATABASE_URL="invalid-dsn", OF_HTTP_PORT="1", OF_GAME_PORT="2")
        sqlite_env = pg_env.copy()
        del sqlite_env["OFSF_DATABASE_URL"]

        with serving(old_cmd, sqlite_env, marker) as old:
            invoke(cmd + ["start"], other_env, "Server state is in use")
            invoke(cmd + ["export-archive"], other_env, "Server state is in use")
            assert binding(state) is None and old.poll() is None
        print("PASS original live realm excludes rebuilt start and export before connecting to PostgreSQL.")

        invoke(cmd + ["start", "--storage", "postgresql"], sqlite_env, "requires OFSF_DATABASE_URL")
        token = secrets.token_urlsafe(32)
        panel_env = dict(pg_env, OF_ADMIN_TOKEN=token, OF_ADMIN_PORT=str(owner), OFSF_DATABASE_URL="invalid-dsn")
        def admin(method, operation, data=None):
            status, body = request(owner, method, api.OPERATIONS + operation, token, data)
            assert status == 200, (status, body)
            return body["result"]
        with serving(cmd + ["--storage", "sqlite", "--connections", "12000"], panel_env, marker):
            deadline = monotonic() + 5
            while not details.exists() and monotonic() < deadline:
                sleep(0.02)
            assert binding(state) is None
            assert admin("GET", "capacity.get")["limit"] == 12000
            assert admin("POST", "rules.schedule", {"monster_gift_percent": 24})["monster_gift_percent"] == 24
            assert admin("GET", "capacity.get")["limit"] == 12000
            saved = admin("POST", "capacity.set", {"limit": 240})
            assert saved["next_start_limit"] == 240 and saved["limit"] == 12000
            assert admin("GET", "capacity.get")["limit"] == 12000

        with serving(cmd + ["--storage", "sqlite"], panel_env, marker):
            deadline = monotonic() + 5
            while not details.exists() and monotonic() < deadline:
                sleep(0.02)
            assert admin("GET", "capacity.get")["limit"] == 240
            assert admin("POST", "capacity.set", {"limit": 288})["limit"] == 288
        print("PASS Manager rules/capacity writes preserve --connections 12000; saved default applies next start.")

        with socket.socket() as occupied:
            if os.name == "nt":
                occupied.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
            occupied.bind(("127.0.0.1", game))
            occupied.listen()
            failed = subprocess.run(cmd + ["start"], env=pg_env, timeout=30, capture_output=True)
            assert failed.returncode and not marker.exists() and binding(state) is None
        invoke(cmd + ["start"], dict(pg_env, OF_REGISTRATION="bad"), "OF_REGISTRATION")
        assert binding(state) is None
        print("PASS occupied game port and invalid registration keep an existing SQLite realm unbound.")

        with serving(cmd, pg_env, marker) as current:
            deadline = monotonic() + 5
            while not details.exists() and monotonic() < deadline:
                sleep(0.02)
            invoke(cmd + ["health"], other_env)
            invoke(cmd + ["--state", str(Path(temp) / "other"), "health"], pg_env, "No active server")
            assert not (Path(temp) / ".other.server.lock").exists()
            invoke(cmd + ["start"], other_env, "Server state is in use")
            invoke(cmd + ["export-archive"], sqlite_env, "Server state is in use")
            bound = binding(state)
            assert bound and bound[1] == 1
            # A copied state owns a different OS lock, but identifies the same
            # PG realm. Neither cold start nor offline export may evict the owner.
            copy = Path(temp) / "backup-copy"
            copy.mkdir()
            with closing(sqlite3.connect(state / "game.sqlite")) as source:
                with closing(sqlite3.connect(copy / "game.sqlite")) as target:
                    source.backup(target)
            for operation in ("start", "export-archive"):
                invoke(cmd + ["--state", str(copy), operation], pg_env, "realm_in_use")
            assert binding(copy) == bound and binding(state) == bound
            invoke(cmd + ["health"], other_env)

            # With a foreign realm id, even an offline copy cannot export or
            # release its binding against a database which never owned that id.
            with closing(sqlite3.connect(copy / "game.sqlite")) as db, db:
                wrong = uuid4().hex
                db.execute("UPDATE rebuild_archive SET realm=? WHERE id=1", (wrong,))
            invoke(cmd + ["--state", str(copy), "export-archive"], pg_env, "PostgreSQL archive error")
            assert binding(copy) == (wrong, 1)
            invoke(cmd + ["stop"], other_env)
            current.wait(timeout=5)
            assert not marker.exists() and not details.exists() and not of_rebuild.state_busy(state)
            invoke(cmd + ["start", "--storage", "sqlite"], pg_env, "requires OFSF_DATABASE_URL")
            invoke(cmd + ["export-archive", "--storage", "sqlite"], pg_env)
            assert binding(state) is None
        print("PASS health follows selected state; online copies cannot steal the PG lease; foreign archive rejected.")
        print("PASS stop waits for unlock and permits immediate offline export.")
        print("PASS required PG rejects missing DSN; explicit SQLite ignores DSN and respects the migration guard.")

        old_id = uuid4().hex
        marker.write_text(old_id, encoding="ascii")
        invoke(cmd + ["stop"], pg_env, "No active server")
        invoke(cmd + ["health"], pg_env, "No active server")
        old_stop = marker.with_name(marker.name + "." + old_id + ".stop")
        assert not old_stop.exists()
        old_stop.touch()
        details.write_text("{}", encoding="utf-8")
        invoke(cmd + ["start", "--storage", "postgresql"], sqlite_env, "requires OFSF_DATABASE_URL")
        assert not any(path.exists() for path in (marker, old_stop, details))
        print("PASS stale run marker cannot report live health or create a successful stop command.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--build-dir", type=Path, default=ROOT / "target" / "release")
    parser.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    args = parser.parse_args()
    run(args.build_dir.resolve(), args.legacy.resolve())
