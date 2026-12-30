"""Exercise original Manager HTTP identities, moderation and admission against live native TLS players in disposable databases."""
import argparse
from base64 import b64decode
from hashlib import sha256
from contextlib import ExitStack, closing
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
from tempfile import TemporaryDirectory
from unittest.mock import patch
from urllib.parse import urlsplit,urlunsplit
from uuid import uuid4

sys.path.insert(0,str(Path(__file__).resolve().parent))
from rust_native_tls import ROOT,connection,of_rebuild,test_ports,serving,http_json


def exercise(args,dsn,operators,restore_dsn,temp):
    of_rebuild.load_legacy(args.legacy)
    sys.path.insert(0,str(args.legacy/"tests"))
    from local_game_service import MsgId,pb
    from local_game_wire import encode,receive
    from local_identity import LocalIdentity
    from player_tls_channels import PlayerTlsChannels
    from remote_password import RemotePassword
    from test_game_archive import put
    from test_game_realm import join
    from test_native_player_gateway import certificates
    from test_realm_maintenance import Tests as NoticeFixture
    certs=certificates(temp);assert certs
    game,http,public,manager,manager_https=test_ports(5)
    ports=(game,http,public,manager)
    tls=PlayerTlsChannels(f"https://localhost:{public}",str(certs/"ca.pem"),account_port=http,game_port=game)
    old=RemotePassword(LocalIdentity(temp/"player.sqlite"),tls,http,game)
    owner,password,worker_pwd=[secrets.token_urlsafe(32) for _ in range(3)]
    archive=temp/"本服角色备份.dump"
    def offline(name,db,ok=True):
        run=subprocess.run([str(args.binary),"--offline-operation",name,"--archive",str(archive)],capture_output=True,timeout=60,
                           env=dict(os.environ,OFSF_DATABASE_URL=db))
        if ok:
            assert run.returncode==0,run.stderr.decode(errors="replace")[-800:]
            assert json.loads(run.stdout)["ok"]
        else:
            assert run.returncode!=0
    def player_account(action,body):
        with tls.open(http) as channel:
            return http_json(channel,"POST","/local/v1/accounts/"+action,dict(username="player-route",password=password,**body))
    def api(path,body=None,token=None,cookie=None,origin=None,expected=None):
        with closing(HTTPConnection("127.0.0.1",manager,timeout=12)) as c:
            headers={"Content-Type":"application/json"}
            if token:headers["Authorization"]="Bearer "+token
            if cookie:headers["Cookie"]=cookie
            if origin:headers["Origin"]=origin
            if expected:headers["If-Match"]=expected
            c.request("POST" if body is not None else "GET",path,json.dumps(body) if body is not None else None,headers)
            r=c.getresponse();data=r.read();set_cookie=(r.getheader("Set-Cookie") or "").split(";",1)[0]
            return r.status,json.loads(data) if r.getheader("Content-Type","").startswith("application/json") else data,set_cookie
    def op(name,data=None,**kwargs):
        return api("/admin/v1/operations/"+name,data,**kwargs)
    def grant():
        code,data=player_account("login",{});assert code==200,(code,data.get("error"))
        return old.reserve(data["slot"],data["ticket"])
    def entered(player):
        player.stream.sendall(encode(MsgId.PlayerLoginReq,pb.PlayerLoginReq().SerializeToString(),2))
        h,b=receive(player.stream);assert h.msg_id==MsgId.PlayerLoginRsp and pb.PlayerLoginRsp.FromString(b).status==pb.StatusCode_OK
        join(player.stream)
    def gm(player,cmd):
        player.stream.sendall(encode(MsgId.GmCodeReq,pb.GmCodeReq(param=cmd).SerializeToString(),113))
        for _ in range(128):
            h,b=receive(player.stream)
            if h.msg_id==MsgId.GmCodeRsp:return pb.GmCodeRsp.FromString(b)
        raise AssertionError("Missing native GM response")
    admin_env={"OFSF_OPERATOR_DATABASE_URL":operators,"OFSF_ADMIN_HTTPS_LISTEN":f"127.0.0.1:{manager_https}",
               "OFSF_ADMIN_HTTPS_ORIGIN":f"https://localhost:{manager_https}",
               "OFSF_ADMIN_HTTPS_CERT":str(certs/"server.pem"),"OFSF_ADMIN_HTTPS_KEY":str(certs/"server.key")}
    if args.feature_pressure:
        from rust_feature_assets import prepare_fixture
        feature_root=prepare_fixture(temp,args.legacy/'resources/operator',ROOT/'crates/game-server/content/feature-assets.json')
        admin_env['OFSF_FEATURE_ASSETS']=str(feature_root)
    with patch.dict(os.environ,admin_env),serving(args,dsn,certs,ports,False,owner) as server:
        if args.offline:
            offline("state.backup",dsn,False)
            assert not archive.exists()
        page=api("/admin/");assert page[0]==200 and b"OF_SF_Manager" in page[1]
        from rust_feature_assets import exercise as verify_assets
        verify_assets(tls,http,args.legacy/'resources/operator',op('resources.catalog',token=owner)[1]['result']['feature_assets'])
        assert api("/admin/console.js")[0]==200
        assert api("/admin/v1/schema")[0]==401
        created=api("/admin/v1/operators",dict(username="caseworker",password=worker_pwd,operations=["accounts.find","accounts.kick"]),token=owner)
        assert created[0]==200,created[:2]
        def sign():
            code,data,cookie=api("/admin/v1/auth/login",{"username":"caseworker","password":worker_pwd});assert code==200 and cookie
            return cookie
        worker=sign()
        if args.feature_pressure:
            from rust_feature_assets import generations
            generations(op,owner,worker,feature_root,tls,http)
        from rust_manager_https import exercise as verify_management_transports
        verify_management_transports(certs,manager,manager_https,worker_pwd)
        assert api("/admin/v1/auth/session",cookie=worker)[1]["result"]["role"]=="operator"
        schema=api("/admin/v1/schema",cookie=worker)[1]["result"]["operations"]
        assert set(schema)=={"accounts.find","accounts.kick"}
        paths=api("/admin/v1/openapi.json",cookie=worker)[1]["paths"]
        assert "/admin/v1/operators" not in paths
        assert "/admin/v1/operations/accounts.kick" in paths and "/admin/v1/operations/accounts.reset" not in paths
        assert {p["name"] for p in paths["/admin/v1/operations/accounts.find"]["get"]["parameters"] if p["required"]}=={"field","value"}
        root_paths=api("/admin/v1/openapi.json",token=owner)[1]["paths"]
        root_schema=api("/admin/v1/schema",token=owner)[1]["result"]["operations"]
        assert {p.removeprefix("/admin/v1/operations/") for p in root_paths if p.startswith("/admin/v1/operations/")} == set(root_schema)
        for name,entry in root_schema.items():
            path="/admin/v1/operations/"+name
            method="get" if entry["readOnly"] else "post"
            assert set(root_paths[path])=={method} and root_paths[path][method]["x-realm-availability"]==entry["availability"]
            assert api(path,{} if entry["readOnly"] else None,token=owner)[0]==405,name
            if name not in schema:
                assert path not in paths and api(path,cookie=worker)[0]==403,name
        assert api("/admin/v1/workbenches")[0]==401
        assert "get" in paths["/admin/v1/workbenches"]
        delegated=api("/admin/v1/workbenches",cookie=worker)[1]["result"]["workbenches"]
        assert {area["id"] for area in delegated}=={"players","granted"}
        assert op("photos.list?before=9223372036854775807&limit=1",token=owner)[0]==200
        assert op("mail.list?include_names=true&limit=1",token=owner)[0]==200
        assert op("reports.list?resolved=1",token=owner)[0]==400
        assert set(root_paths["/admin/v1/operators"])=={"get","post"}
        assert root_paths["/admin/v1/auth/login"]["post"]["security"]==[]
        assert "ETag" in root_paths["/admin/v1/operations/gacha.get"]["get"]["responses"]["200"]["headers"]
        change=root_paths["/admin/v1/operations/gacha.set"]["post"]
        assert change["parameters"][0]["name"]=="If-Match" and "412" in change["responses"]
        cover="/admin/morning_e86a1c543e13.webp"
        for conditional in (False,True):
            with closing(HTTPConnection("127.0.0.1",manager,timeout=8)) as direct:
                direct.request("GET",cover,headers={"If-None-Match":tag} if conditional else {})
                response=direct.getresponse()
                raw=response.read()
                assert "immutable" in response.getheader("Cache-Control","")
                if conditional:
                    assert response.status==304 and not raw and response.getheader("ETag")==tag
                else:
                    tag=response.getheader("ETag")
                    assert response.status==200 and raw[:4]==b"RIFF" and tag
        for asset in ("/admin/","/admin/api.js","/admin/recruit-art/10040.webp"):
            with closing(HTTPConnection("127.0.0.1",manager,timeout=8)) as direct:
                direct.request("GET",asset)
                response=direct.getresponse(); raw=response.read(); tag=response.getheader("ETag")
                assert response.status==200 and raw and tag and "must-revalidate" in response.getheader("Cache-Control","")
            with closing(HTTPConnection("127.0.0.1",manager,timeout=8)) as direct:
                direct.request("GET",asset,headers={"If-None-Match":f'"previous", W/{tag}'})
                response=direct.getresponse()
                assert response.status==304 and not response.read() and response.getheader("ETag")==tag
        assert api("/admin/v1/operators",cookie=worker)[0]==403
        if args.gifts:
            from rust_http_gifts import exercise as gifts
            gifts(args.legacy,tls,http,old,entered,dsn,password)
        if args.player_kits:
            for index, kit in enumerate(args.player_kits):
                subprocess.run([sys.executable, "-B", str(ROOT/"tests/rust_player_kit_live.py"),
                    str(kit.resolve()), str(args.legacy.resolve()), str(temp), str(certs/"ca.pem"),
                    str(public), str(http), str(game), str(index)], check=True, timeout=100)
        if args.cpp_player:
            from rust_player_kit_live import cpp_launcher
            cpp_launcher(args.cpp_player.resolve(),args.legacy.resolve(),temp,certs,public,tls,http)
        code,account=player_account("register",{"nickname":"ModerationTest"});assert code==201
        assert account["plaza_scenery"] == {"halloween": False, "public_min": 1, "public_max": 99999}
        with tls.open(http) as channel:
            code,other=http_json(channel,"POST","/local/v1/accounts/register",dict(username="another-player",nickname="ReportTarget",password=password))
            assert code==201
        other_uid=op("accounts.find?field=username&value=another-player",token=owner)[1]["result"]["accounts"][0]["uid"]
        png=temp/"notice.png";png.write_bytes(NoticeFixture.png(199))
        jpeg=temp/"notice.jpg";jpeg.write_bytes(b64decode(
            b"/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0aHB"
            b"wgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/2wBDAQkJCQwLDBgNDRgyIRwhMjIyMjIyMjIy"
            b"MjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjL/wAARCAAEAAgDASIAAhEBAx"
            b"EB/8QAFQABAQAAAAAAAAAAAAAAAAAAAAb/xAAUEAEAAAAAAAAAAAAAAAAAAAAA/8QAFQEBAQAAAAAA"
            b"AAAAAAAAAAAABgf/xAAUEQEAAAAAAAAAAAAAAAAAAAAA/9oADAMBAAIRAxEAPwCPAH1of//Z"))
        post=op("notice.publish",dict(title="Test bulletin",body="Line 1\nLine 2",images=[str(png),str(jpeg)]),token=owner)
        assert post[0]==200,post[:2]
        nid=post[1]["result"]["id"]
        def public_get(path,raw=False):
            with tls.open(http) as channel:return http_json(channel,"GET",path,raw=raw)
        entry=public_get("/private/maintenance")[1]["notices"][0]
        with closing(HTTPConnection("127.0.0.1",http,timeout=10)) as local:
            local.request("HEAD","/private/maintenance");r=local.getresponse();assert r.status==200 and r.read()==b""
        assert entry["id"]==nid and len(entry["images"])==2
        for i,item in enumerate(entry["images"]):
            code,image=public_get(item["url"],True)
            assert code==200 and sha256(image).hexdigest()==item["sha256"] and image.startswith(b"\x89PNG\r\n\x1a\n")
            with tls.open(http) as channel:assert http_json(channel,"HEAD",item["url"],raw=True)==(200,b"")
            for method in ("GET","HEAD"):
                with closing(HTTPConnection("127.0.0.1",http,timeout=10)) as conn:
                    conn.request(method,"/private-game"+item["url"]);r=conn.getresponse()
                    assert r.status==200 and r.read()==(image if method=="GET" else b"")
            assert item["width"]==(1,8)[i] and item["height"]==(1,4)[i] and item["size"]==len(image)
        assert op("notice.edit",dict(id=nid,title="Updated"),token=owner)[0]==200
        assert op("maintenance.list",token=owner)[1]["result"]["notices"][0]["title"]=="Updated"
        assert op("notice.withdraw",dict(id=nid),token=owner)[0]==200
        assert not public_get("/private/maintenance")[1]["notices"]
        from rust_notice_images import exercise as verify_notice_images
        verify_notice_images(api,op,manager,http,owner,worker,public_get,png,jpeg)
        if args.rules:
            base_rules=op("rules.get",token=owner)[1]["result"]
            assert base_rules["public_max"]==99999 and base_rules["game_connections"]==16384
            assert op("rules.schedule",{"world_max":32767},token=owner)[0]==400
            assert op("rules.schedule",{"mp_team_members":100},token=owner)[0]==400
            rev='"'+sha256(json.dumps(base_rules,sort_keys=True,separators=(",",":")).encode()).hexdigest()+'"'
            assert op("rules.schedule",{"mp_team_members":3},token=owner,expected=rev)[1]["result"]["mp_team_members"]==3
            assert op("rules.schedule",{"mp_team_members":5},token=owner,expected=rev)[0]==412
            assert op("rules.set",{"world_max":32767},token=owner)[0]==409
        assert public_get(entry["images"][0]["url"],True)[0]==404
        package=temp/"测试更新 1.zip"
        package.write_bytes(os.urandom(2*1024*1024+43))
        digest=sha256(package.read_bytes()).hexdigest()
        release=dict(file=str(package),version="1.2.3",sha256=digest,notes="New client files")
        assert op("release.publish",release,cookie=worker)[0]==403
        assert op("release.publish",dict(release,sha256="0"*64),token=owner)[0]==400
        assert public_get("/private/maintenance")[1]["release"] is None
        install=op("release.publish",release,token=owner)
        assert install[0]==200,install[:2]
        info=install[1]["result"]
        assert public_get("/private/maintenance")[1]["release"]==info
        assert op("release.publish",dict(release,version="1.2.3.0"),token=owner)[0]==409
        assert op("release.publish",dict(release,version="1.2.4",sha256="0"*64),token=owner)[0]==400
        with tls.open(http) as channel:
            assert http_json(channel,"HEAD",info["url"],raw=True)==(200,b"")
        code,received=public_get(info["url"],True)
        assert code==200 and len(received)==info["size"] and sha256(received).hexdigest()==digest
        # Even when two publications share a file, an old confirmation must not hide the newer version.
        assert op("release.publish",dict(release,version="1.2.4"),token=owner)[0]==200
        assert op("release.withdraw",{"version":None},token=owner)[0]==400
        assert op("release.withdraw",{"version":info["version"]},token=owner)[0]==409
        assert public_get("/private/maintenance")[1]["release"]["version"]=="1.2.4"
        assert op("release.withdraw",{"version":"1.2.4"},token=owner)[0]==200
        assert op("release.withdraw",{"version":"1.2.4"},token=owner)[0]==409
        assert op("release.withdraw",{},token=owner)[0]==200
        assert public_get("/private/maintenance")[1]["release"] is None and public_get(info["url"],True)[0]==404
        slot=account["slot"];original=old.reserve(slot,account["ticket"])
        with old.connect(original) as player:
            entered(player);uid=player.player_id
            if args.feature_pressure:
                from rust_feature_assets import pressure
                pressure(tls,http,player,player_account)
            def gacha_ids():
                player.stream.sendall(encode(MsgId.GachaListReq,pb.GachaListReq().SerializeToString(),108))
                for _ in range(128):
                    h,b=receive(player.stream)
                    if h.msg_id==MsgId.GachaListRsp:
                        return {item.gacha_id for item in pb.GachaListRsp.FromString(b).gachas}
                raise AssertionError("Recruitment list did not arrive")
            player.stream.sendall(encode(MsgId.ReportReq,pb.ReportReq(report_status=pb.ChatViolation,reported_player_id=other_uid,chat_content="fixture chat",reason="fixture report").SerializeToString(),199))
            for _ in range(128):
                h,b=receive(player.stream)
                if h.msg_id==MsgId.ReportRsp:break
            assert h.msg_id==MsgId.ReportRsp and pb.ReportRsp.FromString(b).status==pb.StatusCode_OK
            reported=op("reports.list?resolved=false",token=owner)[1]["result"]["reports"][0]
            assert reported["reporter"]==uid and reported["target_name"]=="ReportTarget" and reported["content"]=="fixture chat"
            assert op("reports.resolve",{"id":reported["id"]},token=owner)[1]["result"]["resolved"]==reported["id"]
            assert not op("reports.list",token=owner)[1]["result"]["reports"]
            if args.banners:
                from rust_manager_banners import exercise as verify_banners
                verify_banners(op,owner,worker,player)
            warning=uuid4().hex
            with closing(HTTPConnection("127.0.0.1",manager,timeout=8)) as lost:
                lost.request("POST","/admin/v1/operations/update-warning",json.dumps({"operation_id":warning}),
                             {"Authorization":"Bearer "+owner,"Content-Type":"application/json"})
                # Simulate an operator losing the acknowledgement, after sending the full request.
            h,b=receive(player.stream)
            assert h.msg_id==MsgId.GmNotice and "2 分钟" in pb.GmNotice.FromString(b).notice[0]
            assert op("update-warning",dict(operation_id=warning),token=owner)[1]["result"]["recipients"]==1
            with connection(dsn) as query:
                assert query(f"SELECT count(*) FROM of_native_management_audit WHERE operation='update-warning' AND detail='{warning}'")==["1"]
            assert op("update-warning",dict(operation_id=uuid4().hex),token=owner)[0]==409
            with old.connect(old.reserve(other["slot"],other["ticket"])) as late:
                entered(late)
                from test_game_realm import next_msg
                note=next_msg(late.stream,MsgId.GmNotice,pb.GmNotice)
                assert len(note.notice)==1 and "短暂重启" in note.notice[0]
            with tls.open(http) as channel:
                code,other=http_json(channel,"POST","/local/v1/accounts/login",dict(username="another-player",password=password))
                assert code==200
            stone=pb.ItemDetail()
            stone.main_item.item_id=stone.main_item.inscription.inscription_id=20001
            stone.main_item.item_tag=pb.EBagItemTag_Inscription
            stone.main_item.inscription.level=10
            with connection(dsn) as query:
                query(f"INSERT INTO of_native_econ_items VALUES({uid},false,20001,"
                      f"decode('{stone.SerializeToString().hex()}','hex')) ON CONFLICT(uid,instance,item_key) "
                      "DO UPDATE SET payload=excluded.payload")
            detail=op("accounts.detail?account_ref="+slot,token=owner)[1]["result"]
            inscription,=[it for it in detail["bag_items"] if it["item_id"]==20001]
            assert inscription["kind"]=="inscription" and inscription["level"]==10 and not inscription["editable"]
            assert detail["account"]["uid"]==uid and detail["bag_items"] and detail["characters"],(uid,detail["account"],len(detail["bag_items"]),len(detail["characters"]))
            directory=op("accounts.list?query=player-route",token=owner)[1]["result"]["accounts"]
            fields=("uid","account_ref","password_version","has_character","world_level","garden_likes","is_gm")
            assert len(directory)==1 and all(directory[0][k]==detail["account"][k] for k in fields)
            snapshot=op("realm.telemetry",token=owner)[1]["result"]
            assert snapshot["runtime"]["http_port"]==http and snapshot["runtime"]["game_port"]==game
            assert snapshot["runtime"]["admin_worker_threads"]==int(os.environ.get("OFSF_ADMIN_WORKER_THREADS","1"))
            if args.isolation:
                from rust_manager_isolation import exercise as isolation
                isolation(dsn,op,owner,player,pb,encode,receive,put,manager,manager_https,certs)
            assert snapshot["runtime"]["registration"]=="open" and snapshot["storage"]["total_bytes"]==snapshot["database"]["total_bytes"]>0
            assert snapshot["counts"]["resolved_reports"]==1 and snapshot["counts"]["pending_reports"]==0
            assert any(p["uid"]==uid for p in snapshot["recent_players"])
            reader=api("/admin/v1/operators",dict(username="observatory",password=worker_pwd,operations=["realm.telemetry"]),token=owner)
            assert reader[0]==200
            _,_,read_cookie=api("/admin/v1/auth/login",dict(username="observatory",password=worker_pwd))
            assert read_cookie and op("realm.telemetry",cookie=read_cookie)[1]["result"]["recent_players"] is None
            assert op("accounts.list",cookie=read_cookie)[0]==403
            assert op("capacity.set",dict(limit=333),cookie=read_cookie)[0]==403
            if args.campaigns:
                from rust_native_campaigns import exercise_campaigns
                exercise_campaigns(op,owner,worker,old,other,player,entered,pb,encode,receive,player_account,password,tls,http,dsn)
            if args.rules:
                award=op("accounts.items.mutate",{"action":"grant","account_ref":slot,"items":[{"item":101,"quantity":13}]},token=owner)
                assert award[0]==200 and award[1]["result"]["delivered_live"],award[:2]
            if args.calendar:
                from rust_native_calendar import exercise as calendar
                calendar(args,op,owner,worker,tls,http,player,slot,pb,encode,receive,temp,dsn,player_account)
            if args.life_loadouts:
                from rust_native_loadout_life import exercise as life_loadouts
                life_loadouts(op,owner,worker,player,slot,old,other,entered,pb,receive,dsn)
            if args.photos:
                from rust_native_photos import exercise as photos
                photos(op,owner,worker,player,other,password,tls,http,old,entered,pb,encode,receive,dsn)
            if args.warehouse:
                from rust_native_warehouse import exercise as warehouse
                warehouse(args.legacy,player,dsn,pb)
            if args.full:
                from rust_native_fullsave import exercise as full
                full(args.legacy,player,dsn,pb)
            assert op("rewards.catalog?channel=mail&query=101",token=owner)[1]["result"]["items"][0]["id"]==101
            assert op("capacity.set",dict(limit=1),token=owner)[1]["result"]=={"limit":1,"used":1}
            with tls.open(http) as available:
                assert http_json(available,"GET","/local/v1/region")[0]==200
            assert op("capacity.set",dict(limit=18000),token=owner)[1]["result"]["limit"]==18000
            assert op("capacity.get",token=owner)[1]["result"]["limit"]==18000
            settings=op("gacha.get",token=owner)[1]["result"]
            saved_hash='"'+sha256(json.dumps(settings,sort_keys=True,separators=(",",":"),ensure_ascii=True).encode()).hexdigest()+'"'
            at_start=gacha_ids()
            assert 2000 in at_start
            assert op("gacha.set",{"pools":[]},token=owner,expected=saved_hash)[0]==200
            world=op("realm.telemetry",token=owner)[1]["result"]["world"]
            assert world["configured_pools"]==0 and world["enabled_pools"]==[]
            assert 2000 not in gacha_ids()
            assert op("gacha.set",settings,token=owner,expected=saved_hash)[0]==412
            assert op("gacha.enable",{"id":2000},token=owner)[0]==200
            assert 2000 in gacha_ids()
            assert op("gacha.set",settings,token=owner)[0]==200
            event=op("events.catalog",token=owner)[1]["result"]["events"][0]["id"]
            changes={"events":[{"id":event,"enabled":False,"opens_at":None,"closes_at":None}]}
            assert op("events.set",changes,token=owner)[1]["result"]==changes
            assert op("events.get",token=owner)[1]["result"]==changes
            assert op("realm.telemetry",token=owner)[1]["result"]["world"]["events"]=={"total":1,"disabled":1,"enabled":0}
            other_view=op("realm.telemetry",cookie=read_cookie)[1]["result"]
            assert other_view["world"]["events"]=={"total":1,"disabled":1,"enabled":0} and other_view["recent_players"] is None
            found=op("accounts.find?field=uid&value="+str(uid),cookie=worker)[1]["result"]["accounts"]
            assert len(found)==1 and found[0]["is_online"] and found[0]["account_ref"]==slot
            assert op("accounts.ban",{"account_ref":slot,"reason":"fixture"},cookie=worker)[0]==403
            assert op("accounts.kick",{"account_ref":slot},cookie=worker,origin="https://example.invalid")[0]==403
            assert gm(player,"/gm whoami").status!=pb.StatusCode_OK
            assert op("gm.grant",{"uid":uid},token=owner)[1]["result"]["changed"]
            gm_row=op("accounts.list?query=player-route",token=owner)[1]["result"]["accounts"][0]
            assert gm_row["is_gm"]
            for field,value in [("uid",uid),("username","player-route"),("nickname","ModerationTest")]:
                exact=op(f"accounts.find?field={field}&value={value}",token=owner)[1]["result"]["accounts"][0]
                assert exact.keys()==gm_row.keys()
                assert exact["is_gm"] and exact["has_character"] and exact["is_online"]
                assert all(exact[k]==gm_row[k] for k in ("uid","account_ref","password_version","world_level"))
            reply=gm(player,"/gm whoami");assert reply.status==pb.StatusCode_OK and str(uid) in reply.result
            first=gm(player,"/gm give 101 7")
            repeat=gm(player,"/gm give 101 7")
            assert first==repeat and first.reward_infos[0].num==7
            first=gm(player,f"/gm mail {uid} Ticket received")
            repeat=gm(player,f"/gm mail {uid} Ticket received")
            assert first==repeat and first.status==pb.StatusCode_OK
            mid=int(first.result.rsplit("#",1)[1])
            with connection(dsn) as query:
                assert query("SELECT count(*) FROM of_native_management_audit WHERE operation='gm.give'")==["1"]
                assert query("SELECT count(*) FROM of_native_management_audit WHERE operation='gm.mail'")==["1"]
                mail=pb.MailBriefData.FromString(bytes.fromhex(query(f"SELECT encode(payload,'hex') FROM of_native_econ_mail WHERE uid={uid} AND mail_id={mid}")[0]))
                assert mail.content=="Ticket received" and mail.mail_id==mid
            assert op("gm.list",token=owner)[1]["result"]["administrators"][0]["uid"]==uid
            assert op("gm.revoke",{"username":"player-route"},token=owner)[1]["result"]["changed"]
            assert gm(player,"/gm whoami").status!=pb.StatusCode_OK
            kicked=op("accounts.kick",{"account_ref":slot},cookie=worker)
            assert kicked[0]==200 and kicked[1]["result"]["kicked"]
            player.stream.settimeout(4);assert not player.stream.recv(1)
        assert not op("accounts.kick",{"account_ref":slot},cookie=worker)[1]["result"]["kicked"]
        permitted={"username":"caseworker","revision":created[1]["result"]["revision"],"operations":["accounts.find","accounts.ban","accounts.unban"]}
        assert api("/admin/v1/operators/permissions",permitted,token=owner)[0]==200
        assert api("/admin/v1/operators/permissions",permitted,token=owner)[0]==409
        assert api("/admin/v1/auth/session",cookie=worker)[0]==401
        worker=sign()
        with old.connect(grant()) as player:
            entered(player)
            banned=op("accounts.ban",{"account_ref":slot,"reason":"fixture"},cookie=worker)
            assert banned[0]==200 and banned[1]["result"]["kicked"]
            player.stream.settimeout(4)
            while player.stream.recv(4096):pass
        assert player_account("login",{})[0]==403
        assert op("accounts.bans",token=owner)[1]["result"]["bans"][0]["reason"]=="fixture"
        assert op("realm.stop",{},cookie=worker)[0]==403
        assert op("accounts.unban",{"account_ref":slot},cookie=worker)[1]["result"]["changed"]
        with old.connect(grant()) as player:
            entered(player)
            active=op("maintenance.set",{"enabled":True,"reason":"upgrade","revision":1},token=owner)[1]["result"]
            assert active["enabled"] and active["revision"]==2
            assert player_account("login",{})[0]==503
            assert put(player.stream,"maintenance-live","ok").status==pb.StatusCode_OK
            assert op("maintenance.set",{"enabled":False,"revision":1},token=owner)[0]==409
            assert op("maintenance.set",{"enabled":False,"revision":2},token=owner)[0]==200
        assert player_account("login",{})[0]==200
        saved=grant()
        version=op("accounts.list?query=player-route",token=owner)[1]["result"]["accounts"][0]["password_version"]
        rotated=secrets.token_urlsafe(20)
        change={"username":"player-route","account_ref":slot,"password_version":version,"new_password":rotated}
        assert op("accounts.reset",change,token=owner)[0]==200
        assert op("accounts.reset",change,token=owner)[0]==409
        assert player_account("login",{})[0]==401
        with tls.open(http) as channel:
            assert http_json(channel,"POST","/local/v1/accounts/launch",{"slot":slot,"resume":saved.resume_token})[0]==401
        password=rotated
        assert player_account("login",{})[0]==200
        with old.connect(grant()) as player:
            entered(player)
            changed=op("accounts.profile.update",{"account_ref":slot,"level":34,"world_level":3,"nickname":"NewProfile"},token=owner)
            assert changed[0]==200 and changed[1]["result"]["kicked_online"]
            assert changed[1]["result"]["account"]["nickname"]=="NewProfile" and changed[1]["result"]["account"]["level"]==34
        target={"account_ref":other["slot"],"username":"another-player","confirm_username":"different-player"}
        assert op("accounts.delete",target,token=owner)[0]==409
        target["confirm_username"]="another-player"
        assert op("accounts.delete",target,token=owner)[1]["result"]["deleted"]
        assert not op("accounts.find?field=uid&value="+str(other_uid),token=owner)[1]["result"]["accounts"]
        logs=op("audit.list",token=owner)[1]["result"]["records"]
        assert logs and all(row["seq_text"]==str(row["seq"]) and row["uid_text"]==(None if row["uid"] is None else str(row["uid"])) for row in logs)
        assert any(r["command"]=="accounts.ban" and r["source"]=="caseworker" for r in logs)
        assert api("/admin/v1/auth/logout",{},cookie=worker)[0]==200
        assert api("/admin/v1/auth/session",cookie=worker)[0]==401
        with tls.verified_socket() as channel:
            assert http_json(channel,"GET","/admin/",raw=True)[0] in (403,404)
        if args.drain:
            from rust_admin_drain import exercise as drain
            drain(dsn,http,op,owner,slot)
        else:
            assert op("realm.stop",{},token=owner)[1]["result"]=={"requested":True}
        assert server.wait(timeout=25)==0
        with connection(dsn) as query:
            assert query("SELECT pg_try_advisory_lock(6177445104)")==["t"]
    if args.feature_pressure:
        original=(feature_root/'catalog.json').read_bytes()
        (feature_root/'catalog.json').write_text('{"version":99,"packs":[]}','utf8')
        with patch.dict(os.environ,admin_env),serving(args,dsn,certs,ports,False,owner) as restarted:
            disabled=op('resources.catalog',token=owner)[1]['result']['feature_assets']
            assert disabled['published'] is False and disabled['revision'] is None and not disabled['available']
            (feature_root/'catalog.json').write_bytes(original)
            assert op('resources.features.reload',{},token=owner)[1]['result']['file_count']==10
            assert op('realm.stop',{},token=owner)[0]==200 and restarted.wait(timeout=25)==0
    if args.banners:
        from rust_manager_banners import await_state, verify_stop
        # A planned dispatch and an interrupted claim survive a realm restart.
        with connection(dsn) as query:
            ids = query("INSERT INTO of_native_banners(actor,operation_id,message,due,state) VALUES "
                        "('fixture','pending','while offline',now()-interval '1 second','pending'),"
                        "('fixture','sending','after crash',now()-interval '1 second','sending') RETURNING seq")
        with patch.dict(os.environ,admin_env), serving(args,dsn,certs,ports,False,owner) as restarted:
            for record in ids:
                assert await_state(op,owner,record,'sent')['recipients']==0
            with old.connect(grant()) as player:
                entered(player)
                verify_stop(op,owner,restarted,player)
        print('PASS native scrolling notices: wire delivery, scheduling, idempotency, cancellation, restart recovery, 120-second player shutdown warning')
    if args.rules:
        def stopped_rules(changes,expect_code):
            path=temp/"rules.json";path.write_text(json.dumps(changes),encoding="utf8")
            cmd=[str(args.binary),"--offline-operation","rules.set","--settings",str(path)]
            p=subprocess.run(cmd,env=dict(os.environ,OFSF_DATABASE_URL=dsn),capture_output=True,timeout=20)
            assert (p.returncode==0)==expect_code,p.stderr.decode(errors="replace")
        stopped_rules({"uid_start":1234567},False)
        stopped_rules({"world_max":21000,"game_connections":18300},True)
        with patch.dict(os.environ,{"OFSF_OPERATOR_DATABASE_URL":operators}),serving(args,dsn,certs,ports,False,owner) as restarted:
            assert op("rules.get",token=owner)[1]["result"]["world_max"]==21000
            assert op("capacity.get",token=owner)[1]["result"]["limit"]==18300
            assert op("realm.stop",{},token=owner)[0]==200 and restarted.wait(timeout=25)==0
    print("PASS native Manager: console, ACLs and revocation, account CRUD/moderation, GM, reports, maintenance/notices/images, package SHA-256 GET/HEAD, live gacha and capacity, shutdown and audit")
    if args.offline:
        offline("state.backup",dsn)
        assert archive.read_bytes()[:5]==b"PGDMP"
        original_hash=sha256(archive.read_bytes()).hexdigest()
        offline("state.backup",dsn,False)
        assert sha256(archive.read_bytes()).hexdigest()==original_hash
        offline("state.restore",dsn,False)
        offline("state.restore",restore_dsn)
        with connection(restore_dsn) as query:
            assert query("SELECT name||':'||level::text FROM of_native_players WHERE username='player-route'")==["NewProfile:34"]
            assert query("SELECT count(*) FROM of_native_management_audit WHERE operation='reports.resolve'")==["1"]
            assert query("SELECT count(*) FROM of_native_econ_mail WHERE uid="+str(uid))!=["0"]
        print("PASS stopped native realm: online lease refusal, archive publication, no overwrite, empty target restriction, restored PG role, mail and audit")


if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary",type=Path,default=ROOT/"target"/"release"/"of-game-server.exe")
    p.add_argument("--offline",action="store_true",help="Also require pg_dump, pg_restore and psql, and verify stopped-state round trips")
    p.add_argument("--drain",action="store_true",help="Require admitted account and operator writes to commit during graceful shutdown")
    p.add_argument("--banners",action="store_true",help="Exercise native banner frames, schedules, restart and the full 120-second shutdown countdown")
    p.add_argument("--feature-pressure",action="store_true",help="Saturate optional art downloads while measuring real game ping, plan negotiation and account login")
    p.add_argument("--isolation",action="store_true",help="Run real game traffic while both operator SQL pools are blocked")
    p.add_argument("--gifts",action="store_true",help="Compare launcher gift catalog and exercise authenticated purchases over TLS")
    p.add_argument("--campaigns",action="store_true",help="Check owner-issued mail and redemption codes against native game clients")
    p.add_argument("--rules",action="store_true",help="Check inventory management, scheduled rules, stopped UID guard and restart activation")
    p.add_argument("--calendar",action="store_true",help="Check live fireworks, plaza, blessing tree and resource changes")
    p.add_argument("--life-loadouts",action="store_true",help="Check combat-family loadouts and targeted online/offline profession levels")
    p.add_argument("--player-kits",nargs=2,type=Path,metavar=("R36","FEATURE_ZIP"),help="Join the isolated TLS realm with both distributed r36 runtimes")
    p.add_argument("--cpp-player",type=Path,help="Use the released C++ launcher to authenticate, issue a ticket and launch a native scene reader")
    p.add_argument("--photos",action="store_true",help="Check native player photo publishing and operator moderation")
    p.add_argument("--warehouse",action="store_true",help="Compare a permanent warehouse redemption against the original server")
    p.add_argument("--full",action="store_true",help="Compare the permanent progress redemption with the original game database")
    p.add_argument("--resource-root",action="append",type=Path,default=[],help="Original Client folder for positive stock resource import tests (repeatable)")
    p.add_argument("--legacy",type=Path,default=ROOT.parent/"OverField-Server")
    args=p.parse_args();args.binary=args.binary.resolve(strict=True);args.legacy=args.legacy.resolve(strict=True);args.manager=True;args.package=None
    base=os.environ["OFSF_DATABASE_URL"]
    with ExitStack() as stack:
        admin=stack.enter_context(connection(base));dsns=[]
        for _ in range(3):
            name="ofnative_manager_"+uuid4().hex
            admin("CREATE DATABASE "+name)
            stack.callback(admin,"DROP DATABASE "+name+" WITH (FORCE)")
            dsns.append(urlunsplit(urlsplit(base)._replace(path="/"+name)))
        temp=Path(stack.enter_context(TemporaryDirectory(prefix="rust-manager-")))
        exercise(args,*dsns,temp)
