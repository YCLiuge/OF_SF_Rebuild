"""Exercise the release binary over loopback against two real, locally built releases."""
import argparse, base64, concurrent.futures, http.client, json, os, socket, subprocess, time, tempfile
from pathlib import Path

def exercise(binary, work, pc):
    with tempfile.TemporaryDirectory(prefix='http-',dir=work) as directory:
        root=Path(directory)
        stable=root/'manifests/fixture/stable'
        stable.mkdir(parents=True)
        (stable/'current.json').write_text(json.dumps(dict(schema=1,realm='fixture',channel='stable',
            sequence=1,issued_at=1,expires_at=2,release_id='ok',host_abi='ok',objects=[])))
        (stable/'current.sig').write_text('00'*64)
        store=root/'delivery'
        objects=store/'objects'
        objects.mkdir(parents=True)
        (root/'delivery.json').write_text(json.dumps(dict(store=str(store),public_key=(work/'public.txt').read_text(),parallel=2,bytes_per_second=4194304)))
        tests=[]
        for name,fields in [('android',['base','ui','resources','bootstrap']),('windows-taptap',['index','pack'])]:
            doc=(work/(name+'.json')).read_bytes()
            (store/(name+'.json')).write_bytes(doc)
            data=json.loads(base64.b64decode(json.loads(doc)['payload']))
            for field in fields:
                key=data[field]['sha256']
                src=pc/('pc.'+field) if name.startswith('win') else work/'objects'/key
                os.link(src,objects/key)
                tests.append((key,src))
        with socket.socket() as listen:
            listen.bind(('127.0.0.1',0))
            port=listen.getsockname()[1]
        def get(path,headers=None,method="GET"):
            conn=http.client.HTTPConnection('127.0.0.1',port,timeout=12)
            try:
                conn.request(method,'/mod/v1/'+path,headers=headers or {})
                r=conn.getresponse()
                return r.status,r.read(),r.headers
            finally:conn.close()
        p=subprocess.Popen([binary,'content','--release-root',root,'--listen','off','--http-listen',f'127.0.0.1:{port}'],
                        creationflags=getattr(subprocess,'CREATE_NO_WINDOW',0))
        try:
            for i in range(60):
                if p.poll()!=None: raise RuntimeError('early exit')
                try:
                    assert get('realms/fixture/channels/stable/current')[0]==200
                    break
                except OSError:time.sleep(.1)
            def check():
                for name in ['android','windows-taptap']:
                    r,b,_=get('realms/ofsf/channels/'+name+'/current')
                    assert r==200 and b==(work/(name+'.json')).read_bytes(),(name,r,len(b))
            check()
            for key,src in tests:
                route='objects/'+key
                n=src.stat().st_size
                status,_,h=get(route,method="HEAD")
                assert status==200 and int(h['Content-Length'])==n
                assert get(route,{'If-None-Match':h['ETag'],'Range':'bytes=0-2'})[0]==304
                if n>(8<<20):
                    assert get(route,{'Range':'bytes=0-8388608'})[0]==416
                    assert get(route)[0]==416
                for off in [0,n//2,n-123]:
                    r,b,h=get(route,{'Range':f'bytes={off}-{off+122}'})
                    assert r==206 and h['Content-Range']==f'bytes {off}-{off+122}/{n}'
                    with src.open('rb') as f:
                        f.seek(off)
                        assert f.read(123)==b
            with concurrent.futures.ThreadPoolExecutor(max_workers=3) as pool:
                start=time.monotonic()
                tasks=[pool.submit(get,route,{'Range':'bytes=0-4194303'}) for i in range(2)]
                time.sleep(.15)
                assert get(route,{'Range':'bytes=0-1'})[0]==429
                assert get('realms/fixture/channels/stable/current')[0]==200
                assert all(t.result()[0]==206 for t in tasks)
                elapsed=time.monotonic()-start
                assert elapsed>1.75,elapsed
            (store/'android.json').write_text('{"payload":"AA==","signature":"AA=="}')
            time.sleep(16)
            check()
            print('PASS two signed manifests, six objects, ranges including >4GiB, invalid refresh, 304/416/429, stable, shared throttle',round(elapsed,2))
        finally:
            if p.poll()==None:p.terminate()
            p.wait(timeout=10)

if __name__=="__main__":
    ap=argparse.ArgumentParser(description=__doc__)
    for key in ['binary','work','pc']:ap.add_argument(key,type=lambda s:Path(s).resolve())
    exercise(**vars(ap.parse_args()))
