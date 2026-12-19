"""Exercise operator calendar changes through the original client's public and game protocols."""
from contextlib import closing
from datetime import datetime, timedelta, timezone
from hashlib import sha256
from http.client import HTTPConnection
import json
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile

from rust_native_tls import ROOT, connection


def exercise(args, op, owner, worker, tls, http, player, slot, pb, encode, receive, temp, dsn, player_account):
    def public(path, method="GET", **headers):
        with tls.open(http) as sock, closing(HTTPConnection("localhost",timeout=12)) as conn:
            conn.sock=sock
            conn.request(method,path,headers={"Connection":"close",**headers})
            rsp=conn.getresponse()
            return rsp.status,rsp.read(),rsp.getheader("Content-Length")
    def get(name):
        return op(name,token=owner)[1]["result"]
    def set_(name,value):
        result=op(name,value,token=owner)
        assert result[0]==200,(name,result[:2])
        return result[1]["result"]
    def call(msg,req,rsp,seq):
        player.stream.sendall(encode(msg,req.SerializeToString(),seq))
        for _ in range(256):
            h,b=receive(player.stream)
            if h.msg_id==msg+1:return rsp.FromString(b)
        raise AssertionError(msg)
    plaza=dict(theme=get("plaza.catalog")["themes"][0]["id"],arcade=0,activities=[],
               opens_at="2020-01-01 00:00:00",closes_at="2099-12-31 23:59:59")
    assert op("plaza.set",plaza,cookie=worker)[0]==403
    assert op("plaza.set",dict(plaza,activities=[0]),token=owner)[0]==400
    assert set_("plaza.set",plaza)==get("plaza.get")==plaza
    assert json.loads(public("/private/plaza")[1])==plaza
    assert {"plaza_stage","plaza_stage_path"}.isdisjoint(json.loads(public("/private/resource-plan")[1]))
    stage_plan=lambda:json.loads(public("/private/resource-plan",**{"X-OF-Resource-Plan":"plaza"})[1])
    assert stage_plan()["plaza_stage"]==plaza["theme"] and stage_plan()["plaza"]==plaza
    # Both clients see the same snapshot. Stage edits never replace the
    # independent display choice, including when a legacy editor sends {}.
    off, on = {"halloween": False}, {"halloween": True}
    assert get("scenery.get") == off
    empty_revision = '"' + sha256(b'{"halloween":false}').hexdigest() + '"'
    assert op("scenery.set", on, cookie=worker)[0] == 403
    for invalid in ({}, {"halloween": 1}, {"halloween": "false"}, dict(on, theme=2)):
        assert op("scenery.set", invalid, token=owner)[0] == 400
    stable_region = json.loads(public("/local/v1/region")[1])
    assert "plaza_scenery" not in stable_region
    def display(expected):
        assert json.loads(public("/local/v1/region")[1]) == stable_region
        code, login = player_account("login", {})
        assert code == 200
        projection = stage_plan()["plaza_scenery"]
        assert projection == login["plaza_scenery"]
        assert projection["halloween"] is expected
        assert 0 < projection["public_min"] <= projection["public_max"] < 1_000_000
        assert "plaza_scenery" not in json.loads(public("/private/resource-plan")[1])
    display(False)
    assert op("scenery.set", on, token=owner, expected=empty_revision)[0] == 200
    assert get("scenery.get") == on
    assert op("scenery.set", off, token=owner, expected=empty_revision)[0] == 412
    assert get("plaza.get") == plaza and stage_plan()["plaza"] == plaza
    display(True)
    set_("plaza.set", {})
    display(True)
    set_("plaza.set", plaza)
    display(True)
    assert set_("scenery.set", off) == off
    display(False)
    assert get("plaza.get") == plaza
    catalog = json.loads((args.legacy/"resources/data/Scene.json").read_bytes())["scene_theme"]["datas"]
    paths = {row["i_d"]: row["asset_path"] for row in catalog}
    assert stage_plan()["plaza_stage_path"]==paths[plaza["theme"]]
    for path in ("/private/resource-plan","/private/plaza"):
        with closing(HTTPConnection("127.0.0.1",http,timeout=10)) as local:
            local.request("HEAD",path);r=local.getresponse()
            assert r.status==200 and r.read()==b"" and int(r.getheader("Content-Length"))>0
    set_("events.set",dict(mode="permanent",events=[]))
    assert json.loads(public("/private/plaza",**{"X-OF-Activity-Calendar":"2"})[1])["activity_mode"]=="permanent"
    assert "activity_mode" not in json.loads(public("/private/plaza")[1])
    plan=json.loads(public("/private/resource-plan",**{"X-OF-Resource-Plan":"plaza"})[1])
    assert plan["plaza"]["activity_mode"]=="permanent"
    assert plan["plaza_stage"]==plaza["theme"] and "plaza_stage" not in plan["plaza"]
    set_("events.set",dict(mode="calendar",events=[]))
    trees={"trees":[dict(id=101,enabled=True,opens_at=plaza["opens_at"],closes_at=plaza["closes_at"])]}
    assert set_("blessings.set",trees)==get("blessings.get")==trees
    assert public("/private/plaza")[0]==200
    assert json.loads(public("/private/plaza")[1])["blessings"]==trees["trees"]
    assert op("blessings.set",{"trees":trees["trees"]*2},token=owner)[0]==400
    assert set_("accounts.items.mutate",dict(action="grant",account_ref=slot,items=[dict(item=125,quantity=65)]))["delivered_live"]
    def unlock(node,seq):
        return call(2587,pb.BlessTreeUnlockReq(def_id=101,tree_id=node),pb.BlessTreeUnlockRsp,seq)
    assert unlock(20,3012).status==1681
    first=unlock(11,3013)
    assert first.status==1 and first.rewards[0].main_item.base_item.item_id==102
    assert unlock(11,3013)==first and unlock(11,3014).status==1680
    assert list(call(2585,pb.BlessTreeReq(def_id=101),pb.BlessTreeRsp,3015).tress.tree_ids)==[11]
    with connection(dsn) as query:
        assert query(f"SELECT count(*) FROM of_native_bless_nodes WHERE uid={player.player_id} AND tree=101 AND node=11")==["1"]
    now=datetime.now(timezone(timedelta(hours=8)))
    set_("fireworks.set",{"mode":"disabled"})
    assert call(1201,pb.ChangeSceneChannelReq(scene_id=9999),pb.ChangeSceneChannelRsp,3016).status==1
    for _ in range(256):
        h,b=receive(player.stream)
        if h.msg_id==1016:break
    show=dict(mode="daily",start=now.strftime("%H:%M"),minutes=10)
    assert set_("fireworks.set",show)==get("fireworks.get")==show
    later=dict(start=(now+timedelta(hours=8)).strftime("%H:%M"),minutes=5)
    multi=dict(mode="daily",windows=[later,dict(start=show["start"],minutes=10)])
    saved=set_("fireworks.set",multi)
    assert saved==get("fireworks.get") and saved["windows"]==sorted(multi["windows"],key=lambda w:w["start"])
    invalid=dict(mode="daily",windows=[dict(start="23:57",minutes=8),dict(start="00:04",minutes=1)])
    assert op("fireworks.set",invalid,token=owner)[0]==400 and get("fireworks.get")==saved
    player.stream.sendall(encode(1007,pb.PlayerPingReq().SerializeToString(),3017))
    for _ in range(256):
        h,b=receive(player.stream)
        if h.msg_id==2160:
            info=pb.FireworksStartNotice.FromString(b).fireworks_info
            assert info.fireworks_id==10000 and info.fireworks_duration_time==600
            assert 0<=now.timestamp()-info.fireworks_start_time<60
            break
    else:raise AssertionError("Missing stock fireworks notice in the public plaza")
    set_("fireworks.set",{"mode":"disabled"})
    set_("plaza.set",{});set_("blessings.set",{"trees":[]})
    automatic = stage_plan()
    assert automatic["plaza_stage"] in {row["id"] for row in get("plaza.catalog")["themes"]}
    assert automatic["plaza_stage_path"] == paths[automatic["plaza_stage"]]
    source=json.loads((ROOT/"crates/game-server/content/manager-calendar.json").read_bytes())
    base,latest=source["patch"],max(source["deltas"])
    assert not any(v["available"] for v in get("resources.catalog")["versions"])
    assert op("resources.set",{"release":latest},token=owner)[0]==409
    bad=temp/"bad-resource.zip"
    with ZipFile(bad,"w") as output:
        for name in source["deltas"][base]:output.writestr(name,b"wrong content")
    assert op("resources.import",{"release":base,"file":str(bad)},token=owner)[0]==400
    if args.resource_root:
        for release in [latest,base]:
            path=temp/(release+".zip")
            with ZipFile(path,"w",ZIP_DEFLATED) as bundle:
                for name,digest in source["deltas"][release].items():
                    key=Path(name).stem
                    candidates=(p for root in args.resource_root for p in (
                        root/".of-plaza-stock"/name,root/name,
                        root/"launcher_Data/yoo/DefaultPackage/ManifestFiles"/name,
                        root/"launcher_Data/yoo/DefaultPackage/CacheFiles"/key[:2]/key/"__data"))
                    data=next((raw for p in candidates if p.is_file() and sha256(raw:=p.read_bytes()).hexdigest()==digest),None)
                    assert data is not None,("original resource missing",name)
                    bundle.writestr(name,data)
            assert set_("resources.import",dict(file=str(path),release=release))=={"release":release}
            if release==latest:assert op("resources.set",dict(release=latest),token=owner)[0]==409
        assert set_("resources.set",dict(release=latest))==get("resources.get")
        raw=(temp/(latest+".zip")).read_bytes()
        assert public("/private/resource-deltas/"+latest)==(200,raw,str(len(raw)))
        assert public("/private/resource-deltas/"+latest,"HEAD")== (200,b"",str(len(raw)))
        assert json.loads(public("/private/resource-plan")[1])["release"]==latest
    print("PASS native calendar: client editions, blessing prerequisites/replay/PG ledger, live fireworks and resource validation; original package round trip:",bool(args.resource_root))
