"""Place two admitted requests inside real PG transactions while the owner stops the realm."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from http.client import HTTPConnection
import json
import secrets
import time

from archive_retirement import connection


def exercise(dsn,http,op,owner,slot):
    # Both tables and the synthetic role live only in this suite's disposable database.
    with connection(dsn) as sql, ThreadPoolExecutor(max_workers=2) as workers:
        key=secrets.randbelow(1000000000)+1
        sql(f"""CREATE FUNCTION test_drain_gate() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN PERFORM pg_advisory_xact_lock({key}); RETURN NEW; END $$;
            CREATE TRIGGER test_drain_signup BEFORE INSERT ON of_native_players
                FOR EACH ROW WHEN (NEW.username='drain-synthetic') EXECUTE FUNCTION test_drain_gate();
            CREATE TRIGGER test_drain_admin BEFORE INSERT ON of_native_management_audit
                FOR EACH ROW WHEN (NEW.operation='accounts.profile.update') EXECUTE FUNCTION test_drain_gate()""")
        def wait_for(count):
            until=time.monotonic()+9
            while time.monotonic()<until:
                if sql(f"SELECT count(*) FROM pg_locks WHERE locktype='advisory' AND database=(SELECT oid FROM pg_database WHERE datname=current_database()) AND objid={key} AND NOT granted")==[str(count)]:return
                time.sleep(.01)
            raise AssertionError(f"Only part of the expected {count} active requests reached the database")
        def register():
            with closing(HTTPConnection("127.0.0.1",http,timeout=12)) as conn:
                body=json.dumps({"username":"drain-synthetic","nickname":"DrainFixture","password":secrets.token_urlsafe(24)})
                conn.request("POST","/local/v1/accounts/register",body,{"Content-Type":"application/json"})
                r=conn.getresponse();r.read();return r.status
        sql(f"SELECT pg_advisory_lock({key})")
        try:
            signup=workers.submit(register);wait_for(1)
            admin=workers.submit(op,"accounts.profile.update",{"account_ref":slot,"world_level":4},token=owner)
            wait_for(2)
            assert op("realm.stop",{},token=owner)[1]["result"]=={"requested":True}
            # Keep both blocked across listener shutdown.
            time.sleep(.12)
        finally:
            sql(f"SELECT pg_advisory_unlock({key})")
        assert signup.result()==201
        reply=admin.result()
        assert reply[0]==200 and reply[1]["result"]["account"]["world_level"]==4,reply[:2]
        assert sql("SELECT COUNT(*) FROM of_native_players WHERE username='drain-synthetic'")==["1"]
        assert sql("SELECT COUNT(*) FROM of_native_management_audit WHERE operation='accounts.profile.update'")==["2"]
        sql("DROP TRIGGER test_drain_signup ON of_native_players; DROP TRIGGER test_drain_admin ON of_native_management_audit; DROP FUNCTION test_drain_gate()")
    print("PASS shutdown drains 2 admitted transactions held concurrently in PostgreSQL: stop acknowledged, signup HTTP 201 (one durable account), offline role update HTTP 200 (world level 4 and both audit rows persisted)")
