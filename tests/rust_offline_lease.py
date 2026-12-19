"""Inject actual PostgreSQL disconnects into both sides of offline backup/restore."""
import argparse
import os
from contextlib import ExitStack, contextmanager
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory, TemporaryFile
from time import monotonic, sleep
from urllib.parse import urlsplit,urlunsplit
from uuid import uuid4
from archive_retirement import ROOT, connection

LEASE=6177445104
COPY_GATE=919118343
LARGE_OBJECT=876543

def until(read):
    end=monotonic()+25
    while monotonic()<end:
        v=read()
        if v:return v
        sleep(.025)
    raise AssertionError("timed out waiting for the synthetic PostgreSQL barrier")

def owner(sql):
    return sql(f"""SELECT pid FROM pg_locks WHERE locktype='advisory' AND granted AND mode='ExclusiveLock'
       AND classid=({LEASE}::bigint>>32)::oid AND objid=({LEASE}::bigint%4294967296)::oid
       AND database=(SELECT oid FROM pg_database WHERE datname=current_database())""")

@contextmanager
def operation(binary,dsn,name,path):
    # A deliberately terminated parent must not wait on inherited output pipes.
    with TemporaryFile() as out,TemporaryFile() as err,subprocess.Popen(
        [str(binary),"--offline-operation",name,"--archive",str(path)],env=dict(os.environ,OFSF_DATABASE_URL=dsn),
        stdin=subprocess.DEVNULL,stdout=out,stderr=err) as proc:
        try:
            yield proc,err
        finally:
            if proc.poll() is None:proc.kill()
            proc.wait(20)

def finish(proc,err,ok,reason=None):
    code=proc.wait(45)
    err.seek(0)
    why=err.read()
    assert (code==0)==ok,(code,why[-1000:])
    if reason:assert reason in why,why[-1000:]

def run(binary):
    base=os.environ["OFSF_DATABASE_URL"]
    with ExitStack() as life:
        admin=life.enter_context(connection(base))
        def database():
            name="offline_lease_"+uuid4().hex
            admin("CREATE DATABASE "+name)
            life.callback(admin,"DROP DATABASE "+name+" WITH (FORCE)")
            dsn=urlunsplit(urlsplit(base)._replace(path="/"+name))
            return dsn,life.enter_context(connection(dsn)),life.enter_context(connection(dsn))
        src,source,block=database()
        dest,target,gate=database()
        stage=Path(life.enter_context(TemporaryDirectory()))
        backup=stage/"realm.pgdump"
        def command(dsn,name,path,ok,reason=None):
            with operation(binary,dsn,name,path) as (p,e):finish(p,e,ok,reason)
        source(f"""
            CREATE TABLE of_native_players(id integer PRIMARY KEY CHECK(pg_advisory_xact_lock({COPY_GATE}) IS NOT NULL), payload bytea);
            INSERT INTO of_native_players VALUES(7,decode(repeat('fd0033',8000),'hex'));
            CREATE TABLE of_native_management_audit(actor text,operation text,uid bigint,outcome text,detail text);
            SELECT lo_from_bytea({LARGE_OBJECT},decode('00ffde12','hex'));
        """)
        def empty():
            assert target("SELECT to_regclass('public.of_native_players') IS NULL")==["t"]
            assert target(f"SELECT count(*) FROM pg_largeobject_metadata WHERE oid={LARGE_OBJECT}")==["0"]

        block("BEGIN; LOCK TABLE of_native_players IN ACCESS EXCLUSIVE MODE")
        with operation(binary,src,"state.backup",backup) as (p,e):
            until(lambda:source("SELECT pid FROM pg_stat_activity WHERE datname=current_database() AND application_name='pg_dump' AND wait_event_type='Lock'"))
            assert source(f"SELECT pg_try_advisory_lock_shared({LEASE})")==["f"]
            pid=owner(source)[0]
            assert source("SELECT pg_terminate_backend("+pid+")")==["t"]
            until(lambda:source(f"SELECT pg_try_advisory_lock({LEASE})")==["t"])
            block("COMMIT")
            finish(p,e,False)
            source(f"SELECT pg_advisory_unlock({LEASE})")
        assert not backup.exists() and not list(stage.glob("*.partial"))
        assert source("SELECT count(*) FROM of_native_management_audit")==["0"]
        command(src,"state.backup",backup,True)
        assert source("SELECT count(*) FROM of_native_management_audit WHERE operation='state.backup' AND outcome='complete'")==["1"]

        # The owner of the lock must be the psql session writing COPY, including
        # when the archive fits entirely into an operating-system pipe buffer.
        for failure in ("writer","parent"):
            gate(f"SELECT pg_advisory_lock({COPY_GATE})")
            with operation(binary,dest,"state.restore",backup) as (p,e):
                writer=until(lambda:target("SELECT pid FROM pg_stat_activity WHERE datname=current_database() AND application_name='psql' AND wait_event_type='Lock'"))[0]
                assert owner(target)==[writer] and target(f"SELECT pg_try_advisory_lock_shared({LEASE})")==["f"]
                if failure=="writer":
                    assert target(f"SELECT pg_terminate_backend({writer})")==["t"]
                else:
                    p.kill()
                    p.wait(15)
                gate(f"SELECT pg_advisory_unlock({COPY_GATE})")
                finish(p,e,False)
                until(lambda:not owner(target))
            empty()

        # pg_restore emits its own transaction commands for large objects unless
        # its single-transaction mode is used. A late audit failure must undo them.
        source("ALTER TABLE of_native_management_audit ADD CHECK(operation<>'state.restore')")
        denied=stage/"late-failure.pgdump"
        command(src,"state.backup",denied,True)
        command(dest,"state.restore",denied,False)
        empty()
        truncated=stage/"truncated.pgdump"
        truncated.write_bytes(backup.read_bytes()[:-19])
        command(dest,"state.restore",truncated,False)
        empty()
        gate(f"SELECT pg_advisory_lock_shared({LEASE})")
        command(dest,"state.restore",backup,False,b"stop the realm")
        gate(f"SELECT pg_advisory_unlock_shared({LEASE})")
        command(dest,"state.restore",backup,True)
        assert target("SELECT octet_length(payload) FROM of_native_players WHERE id=7")==["24000"]
        assert target(f"SELECT encode(lo_get({LARGE_OBJECT}),'hex')")==["00ffde12"]
        assert target("SELECT count(*) FROM of_native_management_audit WHERE operation='state.restore' AND outcome='complete'")==["1"]
        command(dest,"state.restore",backup,False,b"restore requires an empty destination")
    print("PASS dump owner disconnect does not publish; restore writer/parent loss, late audit failure and truncated archive roll back; empty/live guards, successful retry and large-object recovery")

if __name__=="__main__":
    cli=argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--binary",type=Path,default=ROOT/"target/release/of-game-server.exe")
    run(cli.parse_args().binary.resolve(strict=True))
