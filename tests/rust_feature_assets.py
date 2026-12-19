"""Exercise launcher feature negotiation and immutable downloads across the native TLS account tunnel."""
from contextlib import closing
from hashlib import sha256
from http.client import HTTPConnection, parse_headers
import json


def prepare_fixture(temp, source, registry):
    from shutil import copyfile
    root=temp/'feature-assets';root.mkdir()
    for pack in json.loads(registry.read_bytes())['packs']:
        for f in pack['files']:copyfile(source/f['name'],root/f['name'])
    copyfile(registry,root/'catalog.json')
    return root


def generations(op,owner,worker,root,tls,port):
    from copy import deepcopy
    from contextlib import ExitStack
    import socket
    def get(path):
        with tls.open(port) as ch,closing(HTTPConnection('localhost',timeout=12)) as c:
            c.sock=ch;c.request('GET',path,headers={'X-OF-Resource-Plan':'plaza'});r=c.getresponse();assert r.status==200
            return r.read()
    def publish(index, expected=200):
        (root/'catalog.json').write_text(json.dumps(index),'utf8')
        status,doc,_=op('resources.features.reload',{},token=owner);assert status==expected,(status,doc)
        return doc.get('result')
    original=json.loads((root/'catalog.json').read_bytes())
    assert op('resources.features.reload',{},cookie=worker)[0]==403
    base=publish(original);assert base['published'] and base['file_count']==10
    old=get('/private/releases/'+base['revision'])
    changed=deepcopy(original);pack=changed['packs'][0];pack['version']+=1;item=pack['files'][0];path=root/item['name'];before=path.read_bytes()
    # Same Unity object data and CRC in a new, valid archive with changed producer metadata.
    at=before.index(b'2021.3.');after=before[:at]+before[at:].replace(b'2021.3.',b'2021.4.',1);path.write_bytes(after);item['sha256']=sha256(after).hexdigest()
    # Keep reading one response after two publications have removed its object
    # from the addressable generations. The transport must retain the byte owner.
    with ExitStack() as held:
        slow=held.enter_context(socket.socket());slow.setsockopt(socket.SOL_SOCKET,socket.SO_RCVBUF,8192);slow.settimeout(40);slow.connect(('127.0.0.1',port))
        old_hash=sha256(before).hexdigest();slow.sendall(f'GET /private/releases/{old_hash} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n'.encode())
        incoming=held.enter_context(slow.makefile('rb'));assert b' 200 ' in incoming.readline()
        assert int(parse_headers(incoming)['Content-Length'])==len(before)
        prefix=incoming.read(113)
        fresh=publish(changed);assert fresh['revision']!=base['revision'] and json.loads(get('/private/resource-plan'))['feature_assets']['revision']==fresh['revision']
        assert get('/private/releases/'+base['revision'])==old and get('/private/releases/'+old_hash)==before
        revised=deepcopy(changed);revised['packs'][0]['version']+=1;assert publish(revised)['revision']!=fresh['revision']
        with tls.open(port) as ch,closing(HTTPConnection('localhost',timeout=10)) as c:
            c.sock=ch;c.request('HEAD','/private/releases/'+old_hash);r=c.getresponse();assert r.status==404 and not r.read()
        slow.setsockopt(socket.SOL_SOCKET,socket.SO_RCVBUF,1024*1024)
        completed=prefix+incoming.read(len(before)-len(prefix));assert completed==before and sha256(completed).hexdigest()==old_hash
        print(f'PASS paused HTTP response held {len(before)} bytes across two publications; new HEAD returned 404 after eviction and resumed original bytes verified')
    fresh=publish(changed)
    assert get('/private/releases/'+item['sha256'])==after
    for edit in ('size','crc','format','missing','filename'):
        bad=deepcopy(changed);f=bad['packs'][0]['files'][0]
        if edit=='size':f['size']=12*1024*1024+1
        if edit=='crc':f['unity_crc']+=1
        if edit=='format':bad['version']=2
        if edit=='missing':f['name']='missing.bundle'
        if edit=='filename':f['name']='../source.bundle'
        publish(bad,409);assert json.loads(get('/private/resource-plan'))['feature_assets']['revision']==fresh['revision']
    invalid=b'UnityFS\0'+b'not sprite data';bad=deepcopy(changed);f=bad['packs'][0]['files'][0];f.update(sha256=sha256(invalid).hexdigest(),size=len(invalid));path.write_bytes(invalid);publish(bad,409)
    empty=publish({'version':1,'packs':[]});assert empty['published'] and empty['available'] and not empty['file_count']
    pointer=json.loads(get('/private/resource-plan'))['feature_assets'];assert pointer['revision']==empty['revision'] and json.loads(get(pointer['url']))=={'version':1,'packs':[]}
    assert get('/private/releases/'+item['sha256'])==after
    path.write_bytes(before);restored=publish(original);assert restored['revision']==base['revision']
    print('PASS explicit catalog revisions, hot artwork replacement, previous-generation fetch, size/CRC/type/format refusal, empty publication and root-only reload')


def exercise(tls, account_port, source, summary):
    def get(path, headers=None, method='GET'):
        with tls.open(account_port) as channel, closing(HTTPConnection('localhost',timeout=12)) as c:
            c.sock = channel
            c.request(method,path,headers=headers or {})
            r=c.getresponse()
            return r.status,r.read(),dict(r.getheaders())

    status, plain, _ = get('/private/resource-plan')
    assert status==200 and len(plain)<=512 and 'feature_assets' not in json.loads(plain)
    status, opt, _ = get('/private/resource-plan', {'X-OF-Resource-Plan':'plaza'})
    assert status==200 and len(opt)<=16896
    plan=json.loads(opt); assert 'plaza' in plan
    pointer=plan['feature_assets']; assert pointer['version']==1 and pointer['revision']==summary['revision']
    status, raw, headers=get(pointer['url']); assert status==200 and sha256(raw).hexdigest()==pointer['revision']
    assert get(pointer['url'], {'If-None-Match':headers['ETag']})[:2]==(304,b'')
    index=json.loads(raw);assert index['packs']==summary['packs'] and summary['available']
    files=[file for pack in index['packs'] for file in pack['files']]
    assert summary['file_count']==len(files)==10 and sum(item['size'] for item in files)==summary['bytes']
    for item in files:
        url=item['url']; assert url=='/private/releases/'+item['sha256']
        status,empty,head=get(url,method='HEAD');assert status==200 and not empty and int(head['Content-Length'])==item['size']
        status,content,headers=get(url);assert status==200 and content.startswith(b'UnityFS\0')
        assert sha256(content).hexdigest()==item['sha256'] and content==(source/item['name']).read_bytes()
        assert get(url,{'If-None-Match':'W/'+headers['ETag']})[:2]==(304,b'')
    assert get('/private/releases/'+'0'*64)[0]==404
    print('PASS ten pinned UnityFS feature files, bounded legacy plan, full digest/index identity and conditional GET over native player TLS')


def pressure(tls, port, player, login):
    """Fill the native transfer slots with paused TCP readers; probe the real player TLS paths."""
    from contextlib import ExitStack
    from time import perf_counter_ns as monotonic_ns
    import socket
    from local_game_service import MsgId, pb
    from local_game_wire import encode, receive
    def metadata(path, headers=None):
        with tls.open(port) as channel, closing(HTTPConnection('localhost',timeout=12)) as c:
            c.sock=channel;c.request('GET',path,headers=headers or {});r=c.getresponse()
            assert r.status==200,(path,r.status)
            return json.loads(r.read())
    def plan():return metadata('/private/resource-plan',{'X-OF-Resource-Plan':'plaza'})['feature_assets']
    pointer=plan();index=metadata(pointer['url']);largest=max((i for p in index['packs'] for i in p['files']),key=lambda i:i['size'])
    with ExitStack() as stack:
        opened=0
        for _ in range(20):
            s=stack.enter_context(socket.socket());s.setsockopt(socket.SOL_SOCKET,socket.SO_RCVBUF,4096);s.settimeout(8);s.connect(('127.0.0.1',port))
            s.sendall(f"GET {largest['url']} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n".encode())
            reader=stack.enter_context(s.makefile('rb'));status=reader.readline()
            if b' 429 ' in status:break
            assert b' 200 ' in status;opened+=1
        assert opened==16 and b' 429 ' in status,(opened,status)
        assert plan()==pointer and metadata(pointer['url'])==index
        t=monotonic_ns();assert login('login',{})[0]==200;login_ms=(monotonic_ns()-t)/1e6
        samples=[]
        for seq in range(470,490):
            t=monotonic_ns();player.stream.sendall(encode(MsgId.PlayerPingReq,pb.PlayerPingReq().SerializeToString(),seq))
            for _ in range(512):
                h,data=receive(player.stream)
                if h.msg_id==MsgId.PlayerPingRsp and h.packet_id==seq:break
            else:raise AssertionError('Player ping response missing')
            samples.append((monotonic_ns()-t)/1e6)
        assert max(samples)<2000 and login_ms<5000,(samples,login_ms)
    print(f'PASS {opened} saturated feature body slots; metadata 200; ACCOUNT login {login_ms:.1f} ms; 20 GAME pings p95 {sorted(samples)[18]:.1f} ms max {max(samples):.1f} ms')
