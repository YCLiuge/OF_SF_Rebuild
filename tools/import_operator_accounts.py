"""Migrate a stopped OF_SF Manager's accounts into a dedicated PostgreSQL database."""
import argparse
import ctypes
from ctypes.util import find_library
from contextlib import ExitStack, closing, contextmanager
import json
import os
from pathlib import Path
import sqlite3


def accounts(source):
    with closing(sqlite3.connect(source.resolve(strict=True).as_uri() + "?mode=ro", uri=True)) as db:
        records = db.execute("SELECT username, role, salt, verifier, permissions, revision FROM operators ORDER BY username")
        result = []
        for name, role, salt, verifier, raw_permissions, revision in records:
            permissions = json.loads(raw_permissions)
            if (role not in ("root", "operator") or not isinstance(salt, bytes) or len(salt) != 16
                    or not isinstance(verifier, bytes) or len(verifier) != 32
                    or not isinstance(permissions, list) or not all(isinstance(p, str) for p in permissions)
                    or type(revision) is not int or revision < 1):
                raise ValueError("Invalid legacy operator record")
            result.append(dict(username=name, is_root=role == "root", salt=salt.hex(), verifier=verifier.hex(),
                               permissions=permissions, revision=revision))
    if not any(row["is_root"] and row["username"] == "root" for row in result):
        raise ValueError("Missing core root account in legacy operator database")
    return result


@contextmanager
def postgres(dsn):
    # libpq is shipped with the PostgreSQL client. No pip installation or temporary
    # password/verifier file is required by the original embedded Python runtime.
    bin_dir = os.environ.get("OFSF_PG_BIN")
    with ExitStack() as stack:
        if bin_dir and os.name == "nt":
            stack.enter_context(os.add_dll_directory(str(Path(bin_dir).resolve())))
        location = (str(Path(bin_dir) / "libpq.dll") if os.name == "nt" and bin_dir else find_library("pq"))
        if location is None:
            raise RuntimeError("Install PostgreSQL client libpq; on Windows set OFSF_PG_BIN")
        lib = ctypes.CDLL(location)
        ptr, text, integer = ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int
        for symbol, ret, params in (
            ("PQconnectdb", ptr, [text]), ("PQstatus", integer, [ptr]), ("PQfinish", None, [ptr]),
            ("PQexecParams", ptr, [ptr, text, integer, ptr, ctypes.POINTER(text), ptr, ptr, integer]),
            ("PQresultStatus", integer, [ptr]), ("PQgetvalue", text, [ptr, integer, integer]),
            ("PQresultErrorField", text, [ptr, integer]), ("PQntuples", integer, [ptr]), ("PQclear", None, [ptr]),
        ):
            function = getattr(lib, symbol)
            function.restype, function.argtypes = ret, params
        conn = lib.PQconnectdb(dsn.encode("utf-8"))
        if not conn:
            raise RuntimeError("Could not allocate PostgreSQL connection")
        stack.callback(lib.PQfinish, conn)
        if lib.PQstatus(conn) != 0:
            raise RuntimeError("Could not connect to OFSF_OPERATOR_DATABASE_URL")

        def execute(statement, parameter=None):
            values = (text * 1)(parameter.encode("utf-8")) if parameter is not None else None
            reply = lib.PQexecParams(conn, statement.encode("utf-8"), int(values is not None), None, values, None, None, 0)
            if not reply:
                raise RuntimeError("PostgreSQL client failed to execute operator migration")
            try:
                if lib.PQresultStatus(reply) not in (1, 2):
                    state = (lib.PQresultErrorField(reply, ord("C")) or b"unknown").decode("ascii")
                    raise RuntimeError("Operator migration failed with SQLSTATE " + state)
                return lib.PQgetvalue(reply, 0, 0) if lib.PQntuples(reply) else None
            finally:
                lib.PQclear(reply)
        yield execute


def migrate(source, dsn):
    rows = accounts(source)
    columns = "username,is_root,salt,verifier,permissions,revision"
    with postgres(dsn) as query:
        query("BEGIN")
        query("SET LOCAL lock_timeout = '5s'")
        query("SET LOCAL client_encoding = 'UTF8'")
        # The Rust Manager creates its tables in the role's current schema. Quote
        # its name on the server before using it as an SQL identifier.
        schema = query("SELECT pg_catalog.quote_ident(current_schema())")
        if not schema:
            raise ValueError("Choose a writable schema for the Manager database role")
        target = schema.decode("utf-8") + ".of_manager_operators"
        query("SELECT pg_advisory_xact_lock(6177445105)")
        other = query("""SELECT EXISTS (SELECT 1 FROM pg_class JOIN pg_namespace ns ON ns.oid=relnamespace
                     WHERE NOT starts_with(ns.nspname, 'pg_') AND ns.nspname <> 'information_schema'
                     AND relkind IN ('r','p','v','m','f','S') AND (ns.nspname <> current_schema() OR relname NOT IN
                     ('of_manager_operators','of_manager_sessions','of_manager_identity_audit','of_manager_identity_audit_seq_seq')))""")
        if other == b"t":
            raise ValueError("Choose an empty database or the dedicated Manager identity database")
        query(f"""CREATE TABLE IF NOT EXISTS {target}(
                 username text PRIMARY KEY,is_root boolean NOT NULL DEFAULT false,salt bytea NOT NULL,
                 verifier bytea NOT NULL,permissions text[] NOT NULL DEFAULT '{{}}',revision bigint NOT NULL DEFAULT 1)""")
        query(f"LOCK TABLE {target} IN ACCESS EXCLUSIVE MODE")
        query("""CREATE TEMP TABLE imported_operators ON COMMIT DROP AS
                 SELECT username,is_root,decode(salt,'hex') AS salt,decode(verifier,'hex') AS verifier,permissions,revision
                 FROM jsonb_to_recordset($1::jsonb) AS r(username text,is_root boolean,salt text,verifier text,permissions text[],revision bigint)""",
              json.dumps(rows, separators=(",", ":")))
        existing = query(f"SELECT EXISTS(SELECT 1 FROM {target})") == b"t"
        incoming = f"SELECT {columns} FROM pg_temp.imported_operators"
        destination = f"SELECT {columns} FROM {target}"
        if existing:
            mismatch = query(f"SELECT EXISTS (({incoming} EXCEPT {destination}) UNION ALL ({destination} EXCEPT {incoming}))")
            if mismatch == b"t":
                raise ValueError("Existing Manager identities differ; supply an empty dedicated database")
        else:
            query(f"INSERT INTO {target} ({columns}) {incoming}")
        query("COMMIT")
    return {"operator_count": len(rows), "status": "already_imported" if existing else "imported"}


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--source", required=True, type=Path, help="Stopped .<realm>.operators.sqlite3 or its SQLite backup")
    args = cli.parse_args()
    dsn = os.environ.get("OFSF_OPERATOR_DATABASE_URL")
    if not dsn:
        cli.error("Set OFSF_OPERATOR_DATABASE_URL to the dedicated Manager database")
    print(json.dumps(migrate(args.source, dsn)))
