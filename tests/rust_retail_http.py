"""Exercise the PC bootstrap and direct Windows parent-child account handoff on an isolated realm."""
import argparse
from contextlib import closing
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import subprocess
import sys
from tempfile import TemporaryDirectory
from unittest.mock import patch
from urllib.parse import urlsplit,urlunsplit
from uuid import uuid4

ROOT=Path(__file__).resolve().parents[1]
sys.path[:0]=[str(ROOT/"tests"),str(ROOT)]


def child(game,legacy):
    from of_rebuild import load_legacy
    load_legacy(legacy);sys.path.insert(0,str(legacy/"tests"))
    import socket
    from test_game_realm import pb,MsgId,encode,receive,join
    assert input()=="attached"
    with socket.create_connection(("127.0.0.1",game),timeout=15) as sock:
        v=pb.VerifyLoginTokenReq(sdk_uid="retail-bili-guest",login_token="local-native-channel",account_type=2,os=1)
        sock.sendall(encode(MsgId.VerifyLoginTokenReq,v.SerializeToString(),1))
        head,b=receive(sock);reply=pb.VerifyLoginTokenRsp.FromString(b)
        assert head.packet_id==1 and reply.status==1 and reply.sdk_uid==v.sdk_uid and reply.account_type==v.account_type and reply.os==v.os,reply
        sock.sendall(encode(MsgId.PlayerLoginReq,pb.PlayerLoginReq().SerializeToString(),2))
        head,b=receive(sock);assert head.packet_id==2 and pb.PlayerLoginRsp.FromString(b).status==1
        main,_=join(sock);print(main.player_name)


def run(args):
    from archive_roundtrip import test_ports
    from archive_retirement import connection
    from rust_native_tls import serving
    from of_rebuild import load_legacy
    load_legacy(args.legacy);sys.path.insert(0,str(args.legacy/"tests"))
    from test_native_player_gateway import certificates
    from game_dispatch import GameDispatch,ROUTES,PREFIX
    name="native_retail_"+uuid4().hex
    base=os.environ["OFSF_DATABASE_URL"];dsn=urlunsplit(urlsplit(base)._replace(path="/"+name))
    ports=test_ports(4);game,http,_,_=ports
    address=f"http://127.0.0.1:{http}"
    def raw(method,path,body=None,headers=None):
        with closing(HTTPConnection("127.0.0.1",http,timeout=35)) as conn:
            conn.request(method,path,json.dumps(body).encode() if body is not None else None,{"Content-Type":"application/json",**(headers or {})})
            reply=conn.getresponse();return reply.status,dict(reply.getheaders()),reply.read()
    def request(action,body,status):
        code,_,out=raw("POST","/local/v1/accounts/"+action,body);v=json.loads(out);assert code==status,(action,code,v);return v
    with TemporaryDirectory() as folder,connection(base) as admin:
        folder=Path(folder);certs=certificates(folder);admin("CREATE DATABASE "+name)
        try:
            env={"OF_DISPATCH_URL":address,"OF_ACCOUNT_NATIVE":"0","OF_NATIVE_SESSION":"isolated-retail-1"}
            if args.mount:env.update(OF_CLIENT_ROOT=str(args.mount),OF_RETAIL_STOCK_ONLY="1",OF_RETAIL_DOWNLOADS="1",OF_RETAIL_METADATA="2")
            original=GameDispatch(address,"127.0.0.1",game,client_root=args.mount)
            with patch.dict(os.environ,env),serving(args,dsn,certs,ports,False,"ignored"):
                for route in sorted(ROUTES):
                    for mount in ("","/private-game"):
                        code,_,raw_body=raw("POST",mount+route,{"unknown_client_mod":True})
                        expected,v=original.response(route)
                        body=json.loads(raw_body) if raw_body else None
                        if isinstance(v,dict) and "serverTime" in v:
                            assert abs(body.pop("serverTime")-v.pop("serverTime"))<3000
                        assert code==expected and body==v,(route,code,body,expected,v)
                    assert raw("POST",route,{},{"Cookie":"session=private"})[0]==403
                    assert raw("GET",route)[0]==405
                health=json.loads(raw("GET","/healthz")[2]);assert health["nativeBuild"]=="online-pc-1.1.12" and health["nativeSession"]==env["OF_NATIVE_SESSION"]
                region=json.loads(raw("GET","/local/v1/region")[2]);assert region["game_port"]==game and region["client_version"]=="1.1.12"
                check=request("check-nickname",{"nickname":"未使用角色名"},200);assert check["available"]
                lookup=request("lookup",{"username":"unknown-user-probe"},200);assert not lookup["exists"]
                assert raw("GET","/of-contracts/v1/content",headers={"Authorization":"unused"})[0]==403
                assert request("attach",{},403)["error"]=="native_account_mode_disabled"
                assert request("prepare",{"slot":"test","ticket":"test"},403)["error"]=="native_account_mode_disabled"
                if args.mount:
                    m=original.assets;leaf=next(iter(m._bundles));route=f"/Resources/{m.build}/{leaf}"
                    with m.open(leaf) as stream:expected=stream.read(256)
                    for prefix in ("","/private-game"):
                        code,head,part=raw("GET",prefix+route,headers={"Range":"bytes=0-255"})
                        assert (code,part)==(206,expected)
                        assert raw("HEAD",prefix+route,headers={"Range":"bytes=3-19"})[1]["Content-Length"]=="17"
                    assert raw("GET",route,headers={"Range":"bytes=2-1"})[0]==416
                    assert raw("GET",f"/Resources/{m.build}/{PREFIX}.version")[2]==m.plaza_version.encode()
                if args.mount and args.slow_downloads:
                    # The real installed file exceeds the TCP send window. Leave its response body unread.
                    largest=max(m._bundles,key=lambda key:m._bundles[key][1])
                    slow_path=f"/Resources/{m.build}/{largest}"
                    with socket.socket(socket.AF_INET,socket.SOCK_STREAM) as slow:
                        slow.setsockopt(socket.SOL_SOCKET,socket.SO_RCVBUF,4096);slow.settimeout(35)
                        slow.connect(("127.0.0.1",http))
                        slow.sendall(f"GET {slow_path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n".encode())
                        with slow.makefile("rb") as incoming:
                            assert incoming.readline().startswith(b"HTTP/1.1 200 ")
                            assert m._bundles[largest][1]>8*1024*1024
                            assert raw("GET",route,headers={"Range":"bytes=0-0"})[0]==429
                            assert raw("HEAD",route)[0]==200
                            meta=f"/Resources/{m.build}/{PREFIX}"
                            assert raw("GET",meta+".version")[2]==m.plaza_version.encode()
                            for ext in ("bytes","hash"):
                                assert raw("GET",meta+"_"+m.plaza_version+"."+ext,headers={"Range":"bytes=0-9"})[0]==206
                            assert raw("GET","/healthz")[0]==200
                            creds=dict(username="slow-download-probe",nickname="DownloadProbe",password=secrets.token_urlsafe(20))
                            assert request("register",creds,201)["slot"]==request("login",creds,200)["slot"]
                            assert raw("GET",route,headers={"Range":"bytes=0-0"})[0]==429
                    print(f"PASS occupied bundle download slot (1/1, {m._bundles[largest][1]} bytes, 4096-byte receive buffer), concurrent second bundle GET 429 before and after probes, version/HEAD/health 200, hash and manifest ranges 206, signup 201, login 200")
                if not args.mount:assert raw("GET","/Resources/absent/bundle")[0]==404
            if os.name=="nt":
                client=folder/"private-client";shutil.copytree(args.legacy/"runtime-win64",client)
                exe=client/"launcher.exe";shutil.copyfile(client/"python.exe",exe)
                (client/".of-private-client.json").write_text("{}")
                (client/"version").write_text("2026-10-21-14-06-13")
                env.update(OF_ACCOUNT_NATIVE="1",OF_PRIVATE_CLIENT_EXE=str(exe),
                           OF_QUICKSDK_VERIFY_URL="https://sdkapi-of.inutan.com/webapi/checkUserInfo")
                with patch.dict(os.environ,env),serving(args,dsn,certs,ports,False,"ignored"):
                    creds={"username":"local-seat-test","password":secrets.token_urlsafe(18)}
                    account=request("register",{**creds,"nickname":"本机接续"},201)
                    metadata={"client_version":"community.991","manifest":"custom-package","mods":["local.unlisted"]}
                    p=request("prepare",{"slot":account["slot"],"ticket":account["ticket"],**metadata},200)
                    assert p["pending"].startswith("ofh_") and p["expires_in"]==3600
                    assert request("launch",{"slot":p["slot"],"pending":p["pending"]},200)["ticket"].startswith("oft_")
                    account=request("login",creds,200)
                    proc=subprocess.Popen([str(exe),"-B",str(Path(__file__).resolve()),"--child",str(game),"--legacy",str(args.legacy)],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE)
                    try:
                        assert request("attach",{"pid":proc.pid,"ticket":account["ticket"],**metadata},200)=={"ok":True}
                        out,err=proc.communicate(b"attached\n",timeout=35)
                        assert proc.returncode==0,err.decode(errors="replace")
                    finally:
                        if proc.poll() is None:proc.kill();proc.wait()
                    from local_identity import LocalIdentity
                    from player_tls_channels import PlayerTlsChannels
                    from remote_password import RemotePassword
                    from rust_native_tls import http_json
                    from rust_open_clients import verify_open_clients
                    tls=PlayerTlsChannels(f"https://localhost:{ports[2]}",str(certs/"ca.pem"),account_port=http,game_port=game)
                    launcher=RemotePassword(LocalIdentity(folder/"public-launcher.sqlite"),tls,http,game)
                    def public_account(action,data):
                        with tls.open(http) as channel:
                            return http_json(channel,"POST","/local/v1/accounts/"+action,data)
                    verify_open_clients(public_account,launcher,tls,game)
                    print("PASS custom launcher metadata on local prepare and attach; public TLS tickets with local SDK enabled")
            print("PASS real PC discovery, both mounts, private origin, credential boundaries, local health, unavailable resources and Windows launcher-owned Unity handoff"+(", official mounted range/HEAD" if args.mount else ""))
        finally:admin("DROP DATABASE "+name+" WITH (FORCE)")
if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary",type=Path,default=ROOT/"target/debug/of-game-server.exe")
    p.add_argument("--legacy",type=Path,default=ROOT.parent/"OverField-Server")
    p.add_argument("--mount",type=Path,help="A complete, original, installed Windows game")
    p.add_argument("--slow-downloads",action="store_true",help="Hold the bundle quota with a slow receiver, then run manifest, account and health requests")
    p.add_argument("--child",type=int);a=p.parse_args();a.manager=False;a.package=None;a.workers=None;a.binary=a.binary.resolve()
    if a.child:child(a.child,a.legacy)
    else:run(a)
