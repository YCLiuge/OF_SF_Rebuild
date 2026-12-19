"""Compare native launcher discovery, private provisioning and Mod catalogs with the original client."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, ExitStack
from hashlib import sha256
import http.client
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import monotonic, sleep
from urllib.parse import urlsplit, urlunsplit
from uuid import uuid4

sys.path.insert(0, str(Path(__file__).resolve().parent))
from archive_retirement import ROOT, connection
from archive_roundtrip import of_rebuild, test_ports


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--legacy", type=Path, default=ROOT.parent/"OverField-Server")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    legacy = args.legacy.resolve(strict=True)
    of_rebuild.load_legacy(legacy)
    import join_check
    import of_contracts as contracts
    from private_profiles import create_profile_server
    from local_identity import LocalIdentity
    base = os.environ["OFSF_DATABASE_URL"]
    db_name = "launcher_" + uuid4().hex
    dsn = urlunsplit(urlsplit(base)._replace(path="/"+db_name))
    with ExitStack() as stack:
        admin = stack.enter_context(connection(base))
        admin("CREATE DATABASE "+db_name)
        stack.callback(admin, "DROP DATABASE "+db_name+" WITH (FORCE)")
        sql = stack.enter_context(connection(dsn))
        tmp = Path(stack.enter_context(TemporaryDirectory()))
        catalog = tmp/"native"/contracts.CONTENT_FILE
        env = dict(os.environ, OFSF_DATABASE_URL=dsn, OFSF_CONTENT_CATALOG=str(catalog),
                   OFSF_RESOURCES=str(legacy/"resources"), OF_REGISTRATION="closed",
                   OF_ACCOUNT_REGISTRATION="open", OF_PLAYER_PUBLIC_PORTS="8443,09443", OF_HTTP_HOSTS="launcher.test")
        env.pop("OF_PLAYER_PUBLIC_ENDPOINTS",None)
        def cli(*args, ok=True, data=None):
            p = subprocess.run([str(binary),*args],cwd=tmp,env=env,input=data,capture_output=True,timeout=90)
            assert (p.returncode==0)==ok, (args[0],p.stderr[-450:])
            assert b"ofk_" not in p.stdout+p.stderr
            return p.stdout
        first = tmp/"profiles"/"first.json"
        cli("create-player","--out",first)
        saved = json.loads(first.read_bytes())
        assert saved["nickname"]=="队长"+saved["slot"][-12:]
        prior = first.read_bytes()
        cli("create-player","--out",first,ok=False)
        assert first.read_bytes()==prior and sql("SELECT count(*) FROM of_native_players")==["1"]
        # An initializing or orphaned worker still owns a share, but no live
        # supervisor has announced readiness. Neither operation may write.
        sql("SELECT pg_advisory_lock_shared(6177445104::bigint)")
        try:
            blocked = tmp/"profiles"/"blocked.json"
            cli("create-player","--out",blocked,ok=False)
            cli("bind-sdk","--profile",first,data=b"initializing-subject\n",ok=False)
            assert not blocked.exists() and sql("SELECT count(*) FROM of_native_players")==["1"]
        finally:
            sql("SELECT pg_advisory_unlock_shared(6177445104::bigint)")
        game,api = test_ports()
        cmd = [str(binary),"--workers","3","--game",f"127.0.0.1:{game}","--http",f"127.0.0.1:{api}"]
        def request(path, method="GET", body=None, host="localhost"):
            with closing(http.client.HTTPConnection("127.0.0.1",api,timeout=5)) as h:
                h.request(method,path,body,{"Host":host,"Content-Type":"application/json"})
                r=h.getresponse()
                return r.status,r.read()
        def start():
            proc = subprocess.Popen(cmd,env=env,cwd=tmp,stdout=subprocess.DEVNULL)
            def stop():
                if proc.poll() is None:
                    proc.terminate()
                proc.wait(15)
            stack.callback(stop)
            end=monotonic()+60
            while monotonic()<end and proc.poll() is None:
                try:
                    status,payload=request("/local/v1/region",host="launcher.test")
                    assert status==200
                    return stop,json.loads(payload)
                except OSError:
                    sleep(.05)
            raise RuntimeError("native listener did not become ready")
        stop,region=start()
        assert sql("""SELECT l.mode FROM pg_locks l JOIN pg_stat_activity a USING(pid)
                   WHERE a.application_name='ofsf-realm-control' AND l.locktype='advisory' AND l.database=(SELECT oid FROM pg_database WHERE datname=current_database())
                   AND classid=(6177445104::bigint >> 32)::oid AND objid=(6177445104::bigint % 4294967296)::oid AND granted""")==["ShareLock"]
        active_import=subprocess.run([str(binary),"--import-snapshot"],cwd=tmp,env=env,input=b"",capture_output=True,timeout=15)
        assert active_import.returncode and b"owns this realm" in active_import.stderr
        from unittest.mock import patch
        with patch.dict(os.environ,{"OF_PLAYER_PUBLIC_PORTS":env["OF_PLAYER_PUBLIC_PORTS"],"OF_PLAYER_PUBLIC_ENDPOINTS":""}):
            with create_profile_server(LocalIdentity(tmp/"old.sqlite3"),port=0,game_port=game) as old:
                # The private profile check compares the whole object with the session.
                expected=dict(old.region,realm_id=region["realm_id"])
                assert region==expected
        assert request("/local/v1/profiles","POST",b"{}")[0]==403
        live=tmp/"profiles"/"live.json"
        cli("create-player","--nickname","Cafe\u0301","--out",live)
        assert json.loads(live.read_bytes())["nickname"]=="Café"
        for action in ["bind-sdk","unbind-sdk"]:
            cli(action,"--profile",live,data=b"fixture-subject\n")
        join_check.check_player(f"http://127.0.0.1:{api}",live)
        assert sql("SELECT count(*) FROM of_native_players")==["2"]
        cli("create-player","--nickname","CAFÉ","--out",tmp/"conflict",ok=False)
        assert not (tmp/"conflict").exists()
        source=tmp/"source.json"
        payloads=[]
        for title in ["示例甲","示例乙"]:
            raw=json.dumps({"items":[{"text":"一\n二 / Ω","title":title,"id":"example.guide","kind":"guide"}],
                            "contract_version":"0.1.0"},ensure_ascii=True,indent=2).encode("utf-8-sig")
            reference=contracts.encode_catalog(raw)
            source.write_bytes(raw)
            outcome=json.loads(cli("content","validate",source))
            assert outcome=={"items":1,"content_manifest":sha256(reference).hexdigest()}
            assert json.loads(cli("content","publish",source))==outcome
            assert request(contracts.CONTENT_PATH)==(200,reference)
            assert json.loads(request(contracts.REALM_PATH)[1])==json.loads(contracts.responses(reference)[contracts.REALM_PATH])
            payloads.append(reference)
        invalid=b'{"contract_version":"0.1.0","items":[],"items":[]}'
        source.write_bytes(invalid)
        cli("content","publish",source,ok=False)
        assert request(contracts.CONTENT_PATH)==(200,payloads[1])
        catalog.write_bytes(invalid)
        assert request(contracts.CONTENT_PATH)==(503,b'{"error":"content_catalog_unavailable"}')
        sources=[]
        for i,payload in enumerate(payloads):
            path=tmp/f"catalog-{i}.json"
            path.write_bytes(payload)
            sources.append(path)
        cli("content","publish",sources[0])
        def readers():
            for _ in range(24):
                status,body=request(contracts.CONTENT_PATH)
                assert status==200 and body in payloads
        with ThreadPoolExecutor(max_workers=5) as threads:
            work=[threads.submit(readers) for _ in range(4)]
            for source in sources*3:
                cli("content","publish",source)
            for task in work:
                task.result()
        stop()
        del env["OF_PLAYER_PUBLIC_PORTS"]
        env["OF_PLAYER_PUBLIC_ENDPOINTS"]="https://Example.Test/,https://[2001:db8::1]:8443"
        stop,second=start()
        assert second["realm_id"]==region["realm_id"] and second["public_endpoints"]==["https://example.test:443","https://[2001:db8::1]:8443"]
        assert "public_ports" not in second
        stop()
        del env["OF_PLAYER_PUBLIC_ENDPOINTS"]
        _,local=start()
        assert "realm_id" not in local and "public_endpoints" not in local and "public_ports" not in local
    print("PASS original launcher joined operator role, online/offline provisioning, stable realm discovery and atomic byte-identical Mod catalog")


if __name__=="__main__":
    main()
