"""Upgrade a pre-retirement database and exercise ordered slot deletion on a real PG server."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, ExitStack
import ctypes as c
from ctypes.util import find_library
import os
from pathlib import Path
import secrets
import sys
import time
from urllib.parse import urlsplit, urlunsplit
from uuid import uuid4

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from of_rebuild import library
import archive
import decor


@contextmanager
def connection(dsn):
    bundled = ROOT / ".local" / "pg" / "bin" / "libpq.dll"
    location = os.getenv("OFSF_TEST_LIBPQ") or (str(bundled) if bundled.is_file() else find_library("pq"))
    if not location:
        raise RuntimeError("Set OFSF_TEST_LIBPQ to the path of libpq")
    with ExitStack() as stack:
        if os.name == "nt" and Path(location).is_absolute():
            stack.enter_context(os.add_dll_directory(str(Path(location).parent)))
        pg = c.CDLL(location)
        for name, result, args in (
            ("PQconnectdb", c.c_void_p, [c.c_char_p]), ("PQstatus", c.c_int, [c.c_void_p]),
            ("PQexec", c.c_void_p, [c.c_void_p, c.c_char_p]), ("PQresultStatus", c.c_int, [c.c_void_p]),
            ("PQntuples", c.c_int, [c.c_void_p]), ("PQgetvalue", c.c_char_p, [c.c_void_p,c.c_int,c.c_int]),
            ("PQresultErrorField",c.c_char_p,[c.c_void_p,c.c_int]),
            ("PQclear", None, [c.c_void_p]), ("PQfinish", None, [c.c_void_p]),
        ):
            func = getattr(pg, name)
            func.restype, func.argtypes = result, args
        conn = pg.PQconnectdb(dsn.encode())
        assert conn
        stack.callback(pg.PQfinish, conn)
        assert pg.PQstatus(conn) == 0, "Test PostgreSQL connection failed"

        def query(sql):
            result = pg.PQexec(conn, sql.encode())
            assert result
            try:
                status = pg.PQresultStatus(result)
                if status not in (1, 2):
                    raise RuntimeError("PostgreSQL fixture SQLSTATE " + str(pg.PQresultErrorField(result, ord("C"))))
                return [pg.PQgetvalue(result, i, 0).decode() for i in range(pg.PQntuples(result))]
            finally:
                pg.PQclear(result)
        yield query


def run(build):
    dsn = os.environ["OFSF_DATABASE_URL"]
    url = urlsplit(dsn)
    test_id = "ofsf_test_" + uuid4().hex
    role = test_id + "_app"
    password = secrets.token_hex(24)
    database = urlunsplit(url._replace(path="/" + test_id))
    host = url.netloc.rsplit("@", 1)[-1]
    runtime = urlunsplit(url._replace(netloc=f"{role}:{password}@{host}", path="/" + test_id))
    dll = library(build, "rebuild_archive")

    def bound(stack, url):
        store = archive.Archive(dll, url, 6)
        stack.callback(store.close)
        store.realm = "oldrealm"
        assert store.call("bind", create=False)
        return store

    with ExitStack() as lifetime:
        admin = lifetime.enter_context(connection(dsn))
        admin(f"CREATE ROLE {role} LOGIN PASSWORD '{password}'")
        lifetime.callback(admin, f"DROP ROLE {role}")
        admin("CREATE DATABASE " + test_id)
        lifetime.callback(admin, "DROP DATABASE " + test_id)
        owner = lifetime.enter_context(connection(database))
        owner("""CREATE SCHEMA ofsf_preferences;
            CREATE TABLE ofsf_preferences.realms(realm text PRIMARY KEY, ready boolean NOT NULL DEFAULT false, epoch bigint NOT NULL DEFAULT 0);
            CREATE TABLE ofsf_preferences.roles(realm text REFERENCES ofsf_preferences.realms, slot text, PRIMARY KEY(realm,slot));
            CREATE TABLE ofsf_preferences.entries(realm text,slot text,key bytea,value bytea,PRIMARY KEY(realm,slot,key),
                 FOREIGN KEY(realm,slot) REFERENCES ofsf_preferences.roles);
            INSERT INTO ofsf_preferences.realms VALUES('oldrealm',true,7);
            INSERT INTO ofsf_preferences.roles VALUES('oldrealm','a');
            INSERT INTO ofsf_preferences.entries VALUES('oldrealm','a','key','original')""")
        with ExitStack() as upgrade:
            store = bound(upgrade, database)
            assert store.call("get", slot="a", key="key") == "original"
            assert decor.call(store, "prepare") is False
            decor.call(store, "ready")
        owner(f"GRANT USAGE ON SCHEMA ofsf_preferences TO {role}; GRANT SELECT,INSERT,UPDATE,DELETE ON ALL TABLES IN SCHEMA ofsf_preferences TO {role}")
        with connection(runtime) as restricted:
            assert restricted("SELECT has_schema_privilege(current_user,'ofsf_preferences','CREATE')") == ["f"]
        store = bound(lifetime, runtime)
        assert decor.call(store, "prepare") is True
        decor.call(store, "change", slot="a", rows=[(1, "01")])
        assert store.call("put", slot="a", key="key", value="first")
        owner("BEGIN")
        owner("SELECT pg_advisory_xact_lock(hashtextextended('oldrealm:a',3933))")

        def waiters(count):
            deadline = time.monotonic() + 3
            while time.monotonic() < deadline:
                query = """SELECT count(*) FROM pg_locks WHERE NOT granted AND locktype='advisory'
                    AND database=(SELECT oid FROM pg_database WHERE datname=current_database())"""
                if int(owner(query)[0]) >= count:
                    return
                time.sleep(.01)
            raise TimeoutError(f"Expected {count} waiting PG slot operations")

        with ThreadPoolExecutor(3) as pool:
            try:
                remove = pool.submit(store.call, "remove_slot", slot="a")
                waiters(1)
                preference = pool.submit(store.call, "put", slot="a", key="late", value="delayed")
                layout = pool.submit(decor.call, store, "change", slot="a", rows=[(1, "02")])
                waiters(3)
                assert store.call("put", slot="b", key="independent", value="yes")
            finally:
                owner("COMMIT")
            remove.result(5)
            assert preference.result(5) is False
            try:
                layout.result(5)
            except RuntimeError as error:
                assert str(error).endswith("55000")
            else:
                raise AssertionError("Late decoration write recreated a deleted player")
        store.call("remove_slot", slot="a")
        assert decor.call(store, "read", slot="a") == []
        assert store.call("get", slot="a", key="key") is None
        assert owner("SELECT slot FROM ofsf_preferences.roles ORDER BY slot") == ["b"]
        assert owner("SELECT slot FROM ofsf_preferences.retired_slots") == ["a"]
    print("PASS active realm schema upgrade, read/write-only startup, ordered concurrent deletion, two stale writers fenced and unrelated player progress")


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--build-dir", type=Path, default=ROOT / "target" / "release")
    run(cli.parse_args().build_dir.resolve())
