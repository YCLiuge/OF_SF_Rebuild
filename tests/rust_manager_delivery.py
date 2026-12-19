"""Real Rust realm + content, disposable PostgreSQL and signed local download fixture."""
import argparse, base64, json, os, secrets, time
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import rsa, padding
from rust_manager_mod_browser import (ROOT, isolated_postgres, database, serving, request, native_process,
                                      test_ports, fetch, wait, edge_page, check_tabs, visible)

MIB = 1 << 20
OP = "delivery.manage"


def fixture(root):
    control = root / "control"
    for name in ("policy", "runtime"):
        (control / name).mkdir(parents=True)
    current = control / "policy/limits.json"
    current.write_text(json.dumps(dict(revision=1, parallel=2, bytes_per_second=4*MIB)))
    stable = root / "manifests/test/stable"
    stable.mkdir(parents=True)
    (stable / "current.json").write_text(json.dumps(dict(schema=1, realm="test", channel="stable",
        sequence=1, issued_at=1, expires_at=2, release_id="test",host_abi="test",objects=[])))
    (stable / "current.sig").write_text("00"*64)
    objects = root / "store/objects"
    objects.mkdir(parents=True)
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    def b64(raw):
        return base64.b64encode(raw).decode()
    def item(data):
        digest = sha256(data).hexdigest()
        (objects/digest).write_bytes(data)
        return dict(sha256=digest,size=len(data),chunks=[digest])
    public = key.public_key().public_bytes(serialization.Encoding.DER,serialization.PublicFormat.PKCS1)
    (root / "delivery.json").write_text(json.dumps(dict(store=str(objects.parent), control=str(control),
        public_key=b64(public), bytes_per_second=MIB, parallel=1)))
    paths = []
    for name, scope, fields in (("windows-taptap","ofsf.windows.taptap.v1",["pack","index"]),
                                ("android","ofsf.android.v1",["resources","base","ui"])):
        files={field:item(field.encode() if i else bytes([len(name)])*(8*MIB)) for i,field in enumerate(fields)}
        paths.append("/mod/v1/objects/"+files[fields[0]]["sha256"])
        body=json.dumps(dict(schema=1,channel=scope,sequence=1,block=8*MIB,**files)).encode()
        sig=key.sign(body,padding.PKCS1v15(),hashes.SHA256())
        (objects.parent/(name+".json")).write_text(json.dumps(dict(payload=b64(body),signature=b64(sig))))
    return control,paths


def exercise(binary, mod_binary, pg, resources, screens):
    http,game,admin=test_ports(3)
    token,password=secrets.token_urlsafe(24),secrets.token_urlsafe(24)
    with ExitStack() as stack:
        stack.enter_context(isolated_postgres(pg))
        realm,query=stack.enter_context(database())
        operators,_=stack.enter_context(database())
        root=Path(stack.enter_context(TemporaryDirectory(prefix="of-download-test-"))).resolve()
        control,paths=fixture(root)
        env=dict(os.environ,OFSF_DATABASE_URL=realm,OFSF_OPERATOR_DATABASE_URL=operators,OF_ADMIN_PORT=str(admin),
            OF_ADMIN_TOKEN=token,OFSF_ADMIN_INITIAL_PASSWORD=secrets.token_urlsafe(22),OFSF_DELIVERY_CONTROL=str(control))
        stack.enter_context(native_process(binary,resources,env,http,game))
        def op(**data):
            return request(admin,"POST","/admin/v1/operations/"+OP,token,data)
        def applied(rev):
            code,r=op(action='status')
            return code==200 and r["result"]["confirmed"] and r["result"]["desired"]["revision"]==rev
        def update(rev,speed,slots):
            return op(action="set",expected_revision=rev,bytes_per_second=speed*MIB,parallel=slots)[0]
        def read(port,path):
            code,headers,body=fetch(port,path,headers={'Range':'bytes=0-8388607'})
            assert code==206 and len(body)==8*MIB and sha256(body).hexdigest()==path.rsplit('/',1)[1]
        with serving(mod_binary, root) as port:
            wait(lambda:applied(1))
            with ThreadPoolExecutor(max_workers=3) as pool:
                start=time.monotonic()
                pending=[pool.submit(read,port,path) for path in paths]
                time.sleep(.15)
                assert fetch(port,paths[0],headers={'Range':'bytes=0-123'})[0]==429
                assert fetch(port,paths[0],method='HEAD')[0]==200
                for job in pending:job.result()
                duration=time.monotonic()-start
                assert 3.85<duration<5, duration
                print("shared cap MiB/s",round(16/duration,2),flush=True)
                assert update(1,0,2)==400 and update(1,4,13)==400
                race=[pool.submit(update,1,64,8) for _ in range(2)]
                assert sorted(f.result() for f in race)==[200,409]
                wait(lambda:applied(2))
                start=time.monotonic()
                list(pool.map(lambda path:read(port,path),paths*2))
                elapsed=time.monotonic()-start
                assert .46<elapsed<1.3,elapsed
                print("64 MiB/s aggregate measured",round(32/elapsed,2),flush=True)
            f=control/"policy/limits.json"
            valid=f.read_bytes()
            f.write_bytes(b"{")
            status=control/"runtime/status.json"
            wait(lambda:json.loads(status.read_bytes())["read_error"])
            assert json.loads(status.read_bytes())["applied"]["revision"]==2
            f.write_bytes(valid)
            wait(lambda:applied(2))
        with serving(mod_binary,root) as port:
            start=time.monotonic()
            read(port,paths[0])
            assert time.monotonic()-start<.65
            assert update(2,32,8)==200
            wait(lambda:applied(3))
            print("PASS 429, malformed policy, CAS, persistence and restart",flush=True)
            for name,grants in [('reader',['maintenance.list']),('downloads',[OP])]:
                assert request(admin,'POST','/admin/v1/operators',token,
                    dict(username=name,password=password,operations=grants))[0]==200
            page=stack.enter_context(edge_page(f"http://127.0.0.1:{admin}/admin/",screens))
            js=page.js
            for name in ['reader','downloads']:
                js("document.getElementById('admin-username').value="+json.dumps(name)+
                   ";document.getElementById('admin-password').value="+json.dumps(password)+
                   ";document.getElementById('login').requestSubmit()")
                wait(lambda:js("!!document.querySelector('#operations [data-nav=notices]') && !document.getElementById('workspace').hidden"))
                if js("location.hash!=='#notices'"): page.click("#operations [data-nav=notices]")
                page.route('notices')
                if name=='reader':
                    assert js("!document.querySelector('#publish-delivery')")
                    assert js("""fetch('/admin/v1/operations/delivery.manage',{method:'POST',
                        headers:{'Content-Type':'application/json'},body:'{"action":"status"}'}).then(r=>r.status)""")==403
                    page.click('#logout')
                    wait(lambda:js("document.getElementById('workspace').hidden"))
                    continue
                check_tabs(page,['delivery'])
                wait(lambda:visible(page,'delivery') and js("document.querySelector('#delivery-speed')?.value==='32'"))
                page.click('#publish-delivery .preset-chips button','64')
                page.click('#publish-delivery [type=submit]')
                wait(lambda:applied(4) and js("document.querySelector('#publish-delivery .tag').textContent==='已生效'"))
                assert js("document.querySelector('#publish-delivery .delivery-metrics strong').innerText")== '64 MiB/s'
                page.fits("download settings")
                page.screenshot("download-settings")
                page.viewport(390,844)
                page.fits("mobile download settings")
                page.screenshot("download-settings-mobile")
                assert query("SELECT count(*) FROM of_native_management_audit WHERE actor='downloads' AND operation='delivery.manage' AND outcome='stored'")==["1"]
                print("PASS browser settings, live acknowledgement, ACL, mobile and audit")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/of-game-server.exe")
    parser.add_argument("--mod-binary", type=Path, default=ROOT / "target/release/of-mod-service.exe")
    parser.add_argument("--pg-bin", type=Path, default=ROOT / ".local/pg/bin")
    parser.add_argument("--resources", type=Path, default=ROOT.parent / "OverField-Server/resources")
    parser.add_argument("--screenshots", type=Path)
    args = parser.parse_args()
    exercise(args.binary, args.mod_binary, args.pg_bin, args.resources, args.screenshots)
