"""Run quota, cross-process ownership and failover checks against a real PostgreSQL 14+ DB."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing, contextmanager
import ctypes as c
from ctypes.util import find_library
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
from uuid import uuid4

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from of_rebuild import library
import archive


@contextmanager
def refused(code):
    try:
        yield
    except RuntimeError as error:
        assert str(error) == "PostgreSQL archive error " + code, str(error)
    else:
        raise AssertionError(f"Expected PostgreSQL archive error {code}")


def new_store(build, pool_size=1):
    return archive.Archive(library(build, "rebuild_archive"), os.environ["OFSF_DATABASE_URL"], pool_size)


def probe(build, state, operation):
    store = new_store(build)
    try:
        with refused("realm_in_use"):
            if operation == "export":
                archive.export_state(state, store)
            else:
                archive.connect_state(state, store)
    finally:
        store.close()


def other_process(build, state, operation):
    subprocess.run([sys.executable, "-B", __file__, "--build-dir", str(build),
                    "--state", str(state), "--probe", operation], check=True, timeout=20)


def sever_lease(pid):
    """Terminate only this test handle's own dedicated session, leaving its worker pool alive."""
    assert type(pid) is int and pid > 0
    bundled = ROOT / ".local" / "pg" / "bin" / "libpq.dll"
    location = os.getenv("OFSF_TEST_LIBPQ") or (str(bundled) if bundled.is_file() else find_library("pq"))
    if not location:
        raise RuntimeError("Set OFSF_TEST_LIBPQ to the libpq shared library to run the failover test")
    with ExitStack() as stack:
        if os.name == "nt" and Path(location).is_absolute():
            stack.enter_context(os.add_dll_directory(str(Path(location).parent)))
        pg = c.CDLL(location)
        for name, result, args in (
            ("PQconnectdb", c.c_void_p, [c.c_char_p]),
            ("PQstatus", c.c_int, [c.c_void_p]),
            ("PQexec", c.c_void_p, [c.c_void_p, c.c_char_p]),
            ("PQresultStatus", c.c_int, [c.c_void_p]),
            ("PQgetvalue", c.c_char_p, [c.c_void_p, c.c_int, c.c_int]),
            ("PQclear", None, [c.c_void_p]),
            ("PQfinish", None, [c.c_void_p]),
        ):
            func = getattr(pg, name)
            func.restype, func.argtypes = result, args
        conn = pg.PQconnectdb(os.environ["OFSF_DATABASE_URL"].encode())
        assert conn
        stack.callback(pg.PQfinish, conn)
        assert pg.PQstatus(conn) == 0, "Test control connection to PostgreSQL failed"
        res = pg.PQexec(conn, f"SELECT pg_terminate_backend({pid}, 5000)".encode("ascii"))
        assert res
        stack.callback(pg.PQclear, res)
        assert pg.PQresultStatus(res) == 2 and pg.PQgetvalue(res, 0, 0) == b"t"


def run(build, check_renewal):
    with TemporaryDirectory() as temp, ExitStack() as stack:
        state, copy = (Path(temp) / name for name in ("authority", "backup"))
        state.mkdir()
        copy.mkdir()
        path = state / "game.sqlite"
        with closing(sqlite3.connect(path)) as db, db:
            db.executescript("""
                CREATE TABLE private_slots(player_id INTEGER PRIMARY KEY,slot TEXT UNIQUE);
                INSERT INTO private_slots VALUES(7,'quota');
                CREATE TABLE private_archive(player_id INTEGER,key TEXT,value TEXT,PRIMARY KEY(player_id,key));
            """)
            db.executemany("INSERT INTO private_archive VALUES(7,?,'a')", ((str(i),) for i in range(1023)))

        def open_store(pool_size=1):
            store = new_store(build, pool_size)
            stack.callback(store.close)
            return store

        first = open_store(8)
        archive.connect_state(state, first)
        with closing(sqlite3.connect(path)) as db, closing(sqlite3.connect(copy / "game.sqlite")) as backup:
            db.backup(backup)
        with ThreadPoolExecutor(16) as pool:
            accepted = list(pool.map(lambda i: first.call("put", slot="quota", key=f"new{i}", value="b"), range(24)))
        assert accepted.count(True) == 1
        assert first.call("put", slot="quota", key="0", value="updated")
        other_process(build, copy, "bind")
        other_process(build, copy, "export")
        with closing(sqlite3.connect(copy / "game.sqlite")) as db:
            assert archive.binding(db) == (first.realm, 1)
        replacement = open_store()
        with refused("realm_in_use"):
            archive.connect_state(state, replacement)
        other = open_store()
        other.realm = uuid4().hex
        with refused("55000"):
            other.call("bind", create=False)
        assert other.call("bind", create=True) is False
        other.call("ready")
        with refused("handle_already_bound"):
            other.call("bind", create=False)
        other.realm = first.realm
        with refused("wrong_realm"):
            other.call("get", slot="quota", key="0")
        other.close()
        if check_renewal:
            # Cross the dedicated backend's 30-second idle deadline without
            # issuing any RPCs. Only the keeper can preserve the original lease.
            time.sleep(32)
            other_process(build, copy, "bind")
        assert first.call("get", slot="quota", key="0") == "updated"

        sever_lease(first.call("stats")["lease_backend_pid"])
        with refused("55000"):
            first.call("put", slot="quota", key="0", value="orphan")
        with refused("55000"):
            first.call("get", slot="quota", key="0")
        with refused("55000"):
            first.call("remove_slot", slot="quota")
        with refused("55000"):
            first.call("export", slot="quota", after=None)
        with refused("55000"):
            first.call("ready")
        with refused("55000"):
            first.call("import", rows=[])
        archive.connect_state(state, replacement)
        assert replacement.call("get", slot="quota", key="0") == "updated"
        with refused("55000"):
            first.call("put", slot="quota", key="0", value="stale")
        assert first.call("stats")["errors"] == 3
        assert replacement.call("put", slot="quota", key="0", value="new owner")
        assert replacement.call("stats")["pool_connections"] == 1
        with closing(sqlite3.connect(path)) as db, db:
            db.execute("DELETE FROM private_slots WHERE slot='quota'")
        archive.purge_deleted(state, replacement)
        assert replacement.call("get", slot="quota", key="0") is None
        replacement.close()

        exporter = open_store()
        archive.export_state(copy, exporter)
        other_process(build, state, "export")
        with closing(sqlite3.connect(copy / "game.sqlite")) as db:
            assert archive.binding(db) is None
        exporter.close()
        restarted = open_store()
        archive.connect_state(state, restarted)
        assert restarted.call("get", slot="quota", key="0") is None
        print("PASS quota race, duplicate startup and export across copied directories/processes, "
              "failed-bind release, dedicated-session loss, stale owner fencing, graceful takeover, "
              "single-connection pool and slot erasure.")


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--build-dir", type=Path, default=ROOT / "target" / "release")
    cli.add_argument("--check-renewal", action="store_true", help="Verify renewals across the 30s idle deadline")
    cli.add_argument("--probe", choices=("bind", "export"), help=argparse.SUPPRESS)
    cli.add_argument("--state", type=Path, help=argparse.SUPPRESS)
    args = cli.parse_args()
    if args.probe:
        probe(args.build_dir.resolve(), args.state, args.probe)
    else:
        run(args.build_dir.resolve(), args.check_renewal)
