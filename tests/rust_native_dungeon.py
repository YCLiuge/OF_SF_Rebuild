"""Drive original exploration messages over TCP against a disposable Rust + PostgreSQL realm."""
from argparse import ArgumentParser
from contextlib import closing, contextmanager
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
from tempfile import TemporaryFile
from time import monotonic, sleep
from urllib.parse import urlsplit, urlunsplit
from uuid import uuid4

from archive_retirement import ROOT, connection
from archive_roundtrip import test_ports
from of_rebuild import load_legacy


def run(args):
    load_legacy(args.legacy)
    sys.path.insert(0, str(args.legacy / "tests"))
    from test_game_realm import login, join, next_msg, pb, MsgId
    from test_native_gacha import call
    from local_game_wire import encode

    resources = args.legacy / "resources"
    data = resources / "data"
    stage = next(x for x in json.loads((data / "ScenesConfigAsset.json").read_bytes())["Dungeons"] if x["ID"] == 9600104)
    normal = {x["i_d"] for x in json.loads((data / "TreasureBox.json").read_bytes())["treasure_box"]["datas"] if x.get("new_treasure_box_reward_type") == 1}
    base = os.environ["OFSF_DATABASE_URL"]
    database = "native_explore_" + uuid4().hex
    dsn = urlunsplit(urlsplit(base)._replace(path="/" + database))
    game, http = test_ports()
    env = dict(os.environ, OFSF_DATABASE_URL=dsn, OF_ACCOUNT_REGISTRATION="open", OFSF_REQUIRE_ACCOUNT_CHALLENGE="0")
    users = [dict(username="explorer-"+k, nickname=k, password=secrets.token_urlsafe(24)) for k in ("first", "other")]

    @contextmanager
    def serving():
        with TemporaryFile() as logs:
            proc = subprocess.Popen([str(args.server), "--game", f"127.0.0.1:{game}", "--http", f"127.0.0.1:{http}", "--resources", str(resources)],env=env, stdout=logs, stderr=subprocess.STDOUT)
            try:
                until = monotonic() + 120
                while monotonic() < until and proc.poll() is None:
                    try:
                        with closing(HTTPConnection("127.0.0.1",http,timeout=2)) as c:
                            c.request("GET","/healthz")
                            if c.getresponse().status==200:break
                    except OSError:sleep(.1)
                else:raise AssertionError(("Rust startup",proc.poll()))
                yield
            except BaseException:
                logs.seek(0);print(logs.read()[-4000:].decode(errors="replace"),file=sys.stderr);raise
            finally:
                proc.terminate();proc.wait(timeout=30)

    def post(kind, data):
        with closing(HTTPConnection("127.0.0.1",http,timeout=45)) as c:
            c.request("POST","/local/v1/accounts/"+kind,json.dumps(data).encode(),{"Content-Type":"application/json"})
            r=c.getresponse();assert r.status in (200,201),(kind,r.status);return json.load(r)

    def character(i,new):
        a=post("register" if new else "login",users[i]);t=post("launch",{"ticket":a["ticket"],"slot":a["slot"]})
        c,_,uid=login(game,t["ticket"],reconnect=True);main,world=join(c)
        return c,uid,main,world

    def loot(items):
        return {x.main_item.item_id:x.main_item.base_item.num for x in items}
    def move(c,x,z):
        r=pb.PlayerSceneRecordReq()
        v=r.data.char_recorder_data_lst.add(char_id=101001);v.pos.x=x;v.pos.z=z;v.rot.y=4500
        c.sendall(encode(MsgId.PlayerSceneRecordReq,r.SerializeToString(),35))
        msg=next_msg(c,MsgId.PlayerSceneSyncDataNotice,pb.PlayerSceneSyncDataNotice)
        assert msg.data[0].data[0].char_recorder_data_lst[0].pos.x==x,msg
    from itertools import count
    packets=count(100)
    def action(c,name,packet=None,**kw):
        return call(c,name,next(packets) if packet is None else packet,**kw)
    def select(c,idx,pick,packet=None):
        return action(c,"TreasureBoxPickup",packet,box_index=idx,loc_type=1,pick_index=pick)
    def roll(c,idx):
        return action(c,"TreasureBoxOpen",treasure_box_index=idx,loc_type=1)
    def gear_items(items):
        return [x for x in items if x.main_item.WhichOneof("item") in ("armor","weapon")]
    def uuid(item):
        return getattr(item.main_item,item.main_item.WhichOneof("item")).instance_id
    def wallet(query,uid,item):
        raw=query(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory WHERE uid={uid} AND NOT instance AND item_key={item}")
        return pb.ItemDetail.FromString(bytes.fromhex(raw[0])).main_item.base_item.num if raw else 0

    did=9600104
    with connection(base) as admin:
        admin("CREATE DATABASE "+database)
        try:
            with connection(dsn) as sql:
                with serving():
                    a,owner,main,world=character(0,True);b,guest,_,_=character(1,True)
                    with a,b:
                        move(a,100,200)
                        next_msg(b,MsgId.PlayerSceneSyncDataNotice,pb.PlayerSceneSyncDataNotice)
                        assert action(a,"DungeonTaskFinishReward",dungeon_id=did).status==308
                        assert action(a,"DungeonEnter",dungeon_id=11101,char1=999).status==3
                        assert action(a,"DungeonView",dungeon_id=0).status==12
                        assert action(a,"DungeonFinish").status==305
                        first=action(a,"DungeonEnter",dungeon_id=11101,char1=101001)
                        assert first.status==1 and first.dungeon_data.enter_times==1,first
                        assert (first.team.char1.pos.x,first.team.char1.pos.z)==(-5047,3721)
                        move(a,-4010,3300)
                        repeat=action(a,"DungeonEnter",dungeon_id=11101,char1=101001)
                        assert repeat.dungeon_data.enter_times==1 and repeat.team.char1.pos.x==-4010,repeat
                        assert action(a,"ChangeSceneChannel",scene_id=9999,channel_label=1).status==3
                        assert action(b,"ChangeSceneChannel",scene_id=9999,channel_label=1).status==1
                        snap=next_msg(b,MsgId.SceneDataNotice,pb.SceneDataNotice)
                        assert owner not in [x.player_id for x in snap.data.players]
                        assert action(a,"CollectCoin",coin_index=0).status==3
                        move(a,-1025,4034)
                        assert loot(action(a,"CollectCoin",coin_index=0).rewards)=={106:1}
                        assert not action(a,"CollectCoin",coin_index=0).rewards
                        for index in (0,1,2,3,4,1):action(a,"MonsterDead",monster_index=index,monster_id=1014)
                        view=action(a,"DungeonView",dungeon_id=11101)
                        assert {x.achieve_id:x.count for x in view.task_data_lst}=={20101013:4,20101014:1},view
                        assert action(a,"DungeonFinish").dungeon_data.finish_times==1
                        assert action(a,"DungeonFinish").dungeon_data.finish_times==1
                        assert action(a,"DungeonExit").status==1
                        restored=next(x for x in next_msg(a,MsgId.SceneDataNotice,pb.SceneDataNotice).data.players if x.player_id==owner).team.char1.pos
                        assert (restored.x,restored.z)==(100,200)
                        assert action(a,"DungeonExit").status==1
                        entry=action(a,"DungeonEnter",char1=101001,dungeon_id=did)
                        assert entry.status==1 and len(entry.treasure_boxes)==len(stage["CollectionTreasureInfos"]),entry
                        for pt in stage["MonsterInfos"]:
                            for _ in range(2):action(a,"MonsterDead",monster_index=pt.get("Index",0),monster_id=pt["UnitID"])
                        indices=[r.get("Index",0) for r in stage["CollectionTreasureInfos"] if r["ID"] in normal]
                        boxes=[roll(a,i) for i in indices];assert all(x.status==1 for x in boxes),boxes
                        assert roll(a,indices[0])==boxes[0]
                        for pt in stage["CoinInfos"]:assert loot(action(a,"CollectCoin",coin_index=pt.get("Index",0)).rewards)=={106:1}
                        view=action(a,"DungeonView",dungeon_id=did);assert view.dungeon_data.all_task_finished and sorted(x.count for x in view.task_data_lst)==[3,6,7],view
                        assert action(a,"DungeonFinish").dungeon_data.finish_times==1
                        before={k:wallet(sql,owner,k) for k in (102,101,6016,6015,6017)}
                        paid=action(a,"DungeonTaskFinishReward",dungeon_id=did)
                        amounts=loot(paid.rewards);assert amounts=={102:50,101:5000,6016:2,6015:10,6017:6},paid
                        assert all(wallet(sql,owner,k)==before[k]+n for k,n in amounts.items())
                        assert action(a,"DungeonTaskFinishReward",dungeon_id=did).status==207
                        assert action(b,"DungeonTaskFinishReward",dungeon_id=did).status==308
                        # Index 0 cannot pick a static reward. -1 consumes the whole original roll.
                        idx=indices[0];assert select(a,idx,0).status==3
                        limit=action(a,"TempPackSort").temp_pack.max_size
                        blockers=[]
                        source=gear_items(boxes[0].items)[0]
                        for slot in range(1,limit+1):
                            blocker=pb.ItemDetail.FromString(source.SerializeToString());blocker.pack_type=1
                            blocker.main_item.temp_pack_index=slot
                            getattr(blocker.main_item,blocker.main_item.WhichOneof("item")).instance_id=123000+slot
                            blockers.append(f"({owner},{slot},decode('{blocker.SerializeToString().hex()}','hex'))")
                        sql("INSERT INTO of_native_temp_pack VALUES "+",".join(blockers))
                        cash=wallet(sql,owner,101)
                        assert select(a,idx,-1).status==1410 and roll(a,idx)==boxes[0]
                        assert wallet(sql,owner,101)==cash
                        assert action(a,"TempPackItemDrop",index=1).status==1
                        assert len(action(a,"TempPackSort").temp_pack.item_infos)==limit-1
                        sql(f"DELETE FROM of_native_temp_pack WHERE uid={owner}")
                        pickup_packet=next(packets)
                        taken=select(a,idx,-1,pickup_packet);gear=gear_items(taken.items);assert gear and all(d.pack_type==1 for d in gear),taken
                        assert set(map(uuid,gear))==set(map(uuid,gear_items(boxes[0].items)))
                        after=wallet(sql,owner,101)
                        assert select(a,idx,-1,pickup_packet)==taken
                        assert wallet(sql,owner,101)==after and sql(f"SELECT count(*) FROM of_native_temp_pack WHERE uid={owner}")==[str(len(gear))]
                        assert not select(a,idx,-1).items
                        snapshot=action(a,"TempPackSort");assert snapshot.status==1 and snapshot.temp_pack.max_size>=30
                        assert action(a,"TempPackItemDrop",index=99999).status==3
                        pending=indices[1];unclaimed=roll(a,pending)
                        assert not action(b,"TempPackSort").temp_pack.item_infos
                with serving():
                    c,uid,roster,world=character(0,False)
                    with c:
                        assert uid==owner and {d.dungeon_id:d.finish_times for d in world.data.dungeons}=={11101:1,did:1}
                        assert action(c,"TempPackSort")==snapshot
                        held=snapshot.temp_pack.item_infos[0];category=held.WhichOneof("item")
                        item_row=next(x for x in json.loads((data/(category.title()+".json")).read_bytes())[category]["datas"] if x.get("item_i_d")==held.item_id)
                        character_rows={x["i_d"]:x for x in json.loads((data/"Character.json").read_bytes())["character"]["datas"]}
                        cid=next(c.character_id for c in roster.characters if
                                 character_rows[c.character_id].get("new_weapon_system_type") in {1,2,3,4} - {item_row["new_weapon_system_type"]})
                        assert action(c,"TempPackWearEquip",char_id=99,index=1).status==3
                        worn=action(c,"TempPackWearEquip",char_id=cid,index=1)
                        assert worn.status==1 and len(worn.temp_pack.item_infos)==len(snapshot.temp_pack.item_infos)-1,worn
                        native_id=getattr(held,category).instance_id
                        raw=sql(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory WHERE uid={owner} AND instance AND item_key={native_id}")[0]
                        assert getattr(pb.ItemDetail.FromString(bytes.fromhex(raw)).main_item,category).wearer_id==cid
                        assert action(c,"DungeonTaskFinishReward",dungeon_id=did).status==207
                        assert action(c,"DungeonEnter",dungeon_id=did,char1=101001).status==1
                        assert roll(c,pending)==unclaimed
                        one=select(c,pending,1);assert len(one.items)==1
                        assert len(roll(c,pending).items)==len(unclaimed.items)-1
                        assert action(c,"DungeonExit").status==1
                        held=action(c,"TempPackSort").temp_pack
                        if held.item_infos:
                            deposited=action(c,"TempPackItemStore");assert deposited.status==1
                            assert all(x.pack_type==0 and x.main_item.temp_pack_index==0 for x in deposited.items)
                        assert not action(c,"TempPackSort").temp_pack.item_infos
                        for k in map(uuid,gear):
                            assert sql(f"SELECT count(*) FROM of_native_econ_inventory WHERE uid={owner} AND instance AND item_key={k}")==["1"]
        finally:
            admin("DROP DATABASE "+database+" WITH (FORCE)")
    print("PASS real Rust TCP / PostgreSQL: 11101 and 9600104, authored goals, independent players, original rewards, stable chest rolls, partial picks, exploration gear and restart")


if __name__=="__main__":
    p=ArgumentParser(description=__doc__)
    p.add_argument("--legacy",type=Path,default=ROOT.parent/"OverField-Server")
    p.add_argument("--server",type=Path,default=ROOT/"target/debug/of-game-server.exe")
    run(p.parse_args())
