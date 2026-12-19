"""A live player write must keep exclusive maintenance out after loss of the control connection."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, ExitStack
import http.client
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryFile
from time import monotonic, sleep
from urllib.parse import urlsplit, urlunsplit
from uuid import uuid4

sys.path.insert(0,str(Path(__file__).resolve().parent))
from archive_retirement import ROOT, connection
from archive_roundtrip import test_ports


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary",type=Path,required=True)
    parser.add_argument("--legacy",type=Path,default=ROOT.parent/"OverField-Server")
    args=parser.parse_args()
    exe=args.binary.resolve(strict=True)
    base=os.environ["OFSF_DATABASE_URL"]
    name="realm_ownership_"+uuid4().hex
    dsn=urlunsplit(urlsplit(base)._replace(path="/"+name))
    env=dict(os.environ,OFSF_DATABASE_URL=dsn,OF_REGISTRATION="open")
    api,game=test_ports()
    realm_key="""l.locktype='advisory' AND l.granted AND l.database=(SELECT oid FROM pg_database WHERE datname=current_database())
       AND l.objsubid=1 AND l.classid=(6177445104::bigint >> 32)::oid AND l.objid=(6177445104::bigint % 4294967296)::oid"""
    with ExitStack() as stack:
        admin=stack.enter_context(connection(base))
        admin("CREATE DATABASE "+name)
        stack.callback(admin,"DROP DATABASE "+name+" WITH (FORCE)")
        sql=stack.enter_context(connection(dsn))
        blocker=stack.enter_context(connection(dsn))
        log=stack.enter_context(TemporaryFile())
        def request(nickname=None):
            with closing(http.client.HTTPConnection("127.0.0.1",api,timeout=15)) as channel:
                if nickname is None:
                    channel.request("GET","/local/v1/region")
                else:
                    channel.request("POST","/local/v1/profiles",json.dumps({"nickname":nickname}).encode(),{"Content-Type":"application/json"})
                r=channel.getresponse()
                r.read()
                return r.status
        def serve():
            proc=subprocess.Popen([str(exe),"--http",f"127.0.0.1:{api}","--game",f"127.0.0.1:{game}","--resources",str(args.legacy.resolve()/"resources"),"--workers","3","--pg-connections","4"],env=env,stdout=log,stderr=log)
            def stop():
                if proc.poll() is None:
                    proc.terminate()
                proc.wait(15)
            stack.callback(stop)
            end=monotonic()+45
            while proc.poll() is None and monotonic()<end:
                try:
                    if request()==200:
                        return proc
                except OSError:
                    sleep(.05)
            raise AssertionError("isolated authority did not start")
        for outcome in ("commit","rollback"):
            old=serve()
            if outcome=="rollback":
                sql("ALTER TABLE of_native_legacy_profiles ADD CONSTRAINT fixture_refuse_insert CHECK(false) NOT VALID")
            control=sql(f"""SELECT l.pid FROM pg_locks l JOIN pg_stat_activity a USING(pid) WHERE {realm_key}
                AND a.application_name='ofsf-realm-control'""")
            assert len(control)==1
            blocker("BEGIN")
            # A new profile inserts its player first, then its private credential on the same transaction.
            blocker("LOCK TABLE of_native_legacy_profiles IN SHARE MODE")
            nick="Before "+outcome
            with ThreadPoolExecutor(max_workers=1) as clients:
                write=clients.submit(request,nick)
                try:
                    end=monotonic()+8
                    while monotonic()<end:
                        writer=sql("""SELECT l.pid FROM pg_locks l WHERE NOT granted AND mode='RowExclusiveLock'
                              AND relation='of_native_legacy_profiles'::regclass
                              AND EXISTS(SELECT FROM pg_locks p WHERE p.pid=l.pid AND p.granted
                              AND p.relation='of_native_players'::regclass AND p.mode='RowExclusiveLock')
                              AND database=(SELECT oid FROM pg_database WHERE datname=current_database())""")
                        if writer:break
                        sleep(.02)
                    assert len(writer)==1
                    assert sql(f"SELECT mode FROM pg_locks l WHERE {realm_key} AND pid={int(writer[0])}")==["ShareLock"]
                    assert sql(f"""WITH lost AS MATERIALIZED (SELECT pg_terminate_backend({int(control[0])},3000) AS done)
                        SELECT pg_try_advisory_xact_lock(6177445104) FROM lost WHERE done""")==["f"]
                finally:
                    blocker("ROLLBACK")
                released=monotonic()
                while sql("SELECT pg_try_advisory_xact_lock(6177445104)")==["f"]:
                    assert monotonic()-released<15,"successor could not acquire after releasing the blocked player write"
                    sleep(.005)
                elapsed=monotonic()-released
                result=write.result(timeout=10)
            assert old.wait(timeout=12)!=0
            expected="1" if outcome=="commit" else "0"
            assert (result==201)==(outcome=="commit"),(outcome,result)
            assert sql(f"SELECT count(*) FROM of_native_players WHERE name='{nick}'")==[expected]
            assert sql(f"SELECT count(*) FROM of_native_players JOIN of_native_legacy_profiles USING(uid) WHERE name='{nick}'")==[expected]
            if outcome=="rollback":
                sql("ALTER TABLE of_native_legacy_profiles DROP CONSTRAINT fixture_refuse_insert")
            print(f"PASS observed {outcome}: blocked exclusive while writer live; {elapsed:.3f}s from unblocking write to first exclusive acquisition (5ms poll); HTTP {result}, roles and credentials {expected}",flush=True)
        serve()
        assert request("After handover")==201
        assert sql("SELECT count(*) FROM of_native_players WHERE name='After handover'")==["1"]
    print("PASS blocked native player write retained realm lease after control connection loss, exclusive takeover succeeded after drain")


if __name__=="__main__":
    main()
