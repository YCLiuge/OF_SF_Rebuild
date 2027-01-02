"""Drive native private/public homes through two Rust launches and a disposable PostgreSQL realm."""
from argparse import ArgumentParser
from contextlib import closing,contextmanager
from http.client import HTTPConnection
import json,os,secrets,subprocess,sys
from pathlib import Path
from tempfile import TemporaryDirectory,TemporaryFile
from time import sleep,monotonic
from urllib.parse import urlsplit,urlunsplit
from uuid import uuid4
from archive_retirement import ROOT,connection
from archive_roundtrip import test_ports
from of_rebuild import load_legacy


def run(args):
    load_legacy(args.legacy)
    sys.path.insert(0,str(args.legacy/"tests"))
    from test_game_realm import login,join,next_msg,pb,MsgId
    from test_native_gacha import call
    from local_game_wire import encode
    base=os.environ["OFSF_DATABASE_URL"]
    database="native_home_"+uuid4().hex
    dsn=urlunsplit(urlsplit(base)._replace(path="/"+database))
    game,http=test_ports()
    env=dict(os.environ,OFSF_DATABASE_URL=dsn,OF_ACCOUNT_REGISTRATION="open",OFSF_REQUIRE_ACCOUNT_CHALLENGE="0")
    @contextmanager
    def serving():
        with TemporaryFile() as out:
            proc=subprocess.Popen([str(args.server),"--game",f"127.0.0.1:{game}","--http",f"127.0.0.1:{http}",
                                   "--resources",str(args.legacy/"resources")],env=env,stdout=out,stderr=subprocess.STDOUT)
            try:
                until=monotonic()+75
                while monotonic()<until and proc.poll() is None:
                    try:
                        with closing(HTTPConnection("127.0.0.1",http,timeout=2)) as c:
                            c.request("GET","/healthz")
                            if c.getresponse().status==200:break
                    except OSError:sleep(.08)
                else:raise AssertionError(f"Rust home fixture startup exit={proc.poll()}")
                yield
            except BaseException:
                out.seek(0);print(out.read()[-1200:].decode(errors="replace"),file=sys.stderr);raise
            finally:
                proc.terminate();proc.wait(timeout=20)
            # On Windows the worker can exit before PostgreSQL observes EOF.
            # Probe the same transaction lock in this disposable database.
            # It is released at the end of the statement, before the CLI runs.
            deadline = monotonic() + 5
            while query("SELECT pg_try_advisory_xact_lock(6177445104)") != ["t"]:
                if monotonic() >= deadline:
                    raise TimeoutError("Previous test realm still owns the database lease")
                sleep(.025)
    users=[{"username":"home-"+k,"nickname":k,"password":secrets.token_urlsafe(24)} for k in
           ("owner","guest","watcher","stage-owner","stage-guest","plaza-guest",
            "holder","rider","observer","mobile-guest")]
    def post(kind,data):
        with closing(HTTPConnection("127.0.0.1",http,timeout=35)) as c:
            c.request("POST","/local/v1/accounts/"+kind,json.dumps(data).encode(),{"Content-Type":"application/json"})
            r=c.getresponse();assert r.status in (200,201),(kind,r.status);return json.load(r)
    def character(i,new,login_client=login):
        grant=post("register" if new else "login",users[i]);ticket=post("launch",{"slot":grant["slot"],"ticket":grant["ticket"]})
        c,_,uid=login_client(game,ticket["ticket"],reconnect=True);main,scene=join(c)
        return c,uid,main,scene
    def go(c,ch,status=1):
        r=call(c,"ChangeSceneChannel",30,scene_id=9999,channel_label=ch);assert r.status==status,(ch,r)
        if status==1:return next_msg(c,MsgId.SceneDataNotice,pb.SceneDataNotice).data
    def place(c,item,fid=0,seq=31):
        return call(c,"PlaceFurniture",seq,furniture_id=fid,furniture_item_id=item,pos=pb.Vector3(x=15),rot=pb.Vector3(y=75))
    def count(query,uid,item):
        raw=query(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory WHERE uid={uid} AND NOT instance AND item_key={item}")[0]
        return pb.ItemDetail.FromString(bytes.fromhex(raw)).main_item.base_item.num
    def stock(query,uid,item,n):
        d=pb.ItemDetail()
        d.main_item.item_id=item
        if item in (5041006,5043910,5044001,5044006,5044010):d.main_item.item_tag=pb.EBagItemTag_Furniture
        d.main_item.base_item.item_id=item
        d.main_item.base_item.num=n
        payload=d.SerializeToString().hex()
        query(f"INSERT INTO of_native_econ_items(uid,instance,item_key,payload) VALUES({uid},false,{item},decode('{payload}','hex')) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload")
    def stock_support(query,uid,vehicle):
        asset=pb.ItemDetail()
        if vehicle:
            slot=9000123
            asset.main_item.item_id=1009001
            asset.main_item.item_tag=pb.EBagItemTag_Weapon
            asset.main_item.weapon.weapon_id=1009001
            asset.main_item.weapon.instance_id=slot

        else:
            slot=4645001
            asset.main_item.item_id=slot
            asset.main_item.item_tag=pb.EBagItemTag_Fashion
            asset.main_item.outfit.outfit_id=slot
            asset.main_item.outfit.dye_schemes.add(is_un_lock=True)
        dbflag="true" if vehicle else "false"
        query(f"INSERT INTO of_native_econ_items(uid,instance,item_key,payload) VALUES({uid},{dbflag},{slot},decode('{asset.SerializeToString().hex()}','hex')) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload")
        return slot
    def equip_support(query,client,uid,main,vehicle):
        lead=main.team.char1
        slot=stock_support(query,uid,vehicle)
        if vehicle:
            assert call(client,"UpdateCharacterAppearance",100,char_id=lead,appearance=pb.CharacterAppearance(vehicle_instance_id=slot+1)).status==3
            assert call(client,"UpdateCharacterAppearance",101,char_id=lead,appearance=pb.CharacterAppearance(vehicle_instance_id=slot)).status==1
        else:
            preset=pb.OutfitPreset(pend_pelvis=slot)
            assert call(client,"OutfitPresetUpdate",100,char_id=lead,preset=preset).status==1
            assert call(client,"OutfitPresetSwitch",101,char_id=lead,use_preset_index=0).status==1
            assert call(client,"OutfitHideSwitch",111,char_id=lead,hide_info=pb.OutfitHideInfo(hide_orn=True)).status==1
    res=args.legacy/"resources/data"
    item=json.loads((res/"PlazaMusic.json").read_bytes())["instruments"][0]
    lamp=next(r["i_d"] for r in json.loads((res/"HomeItem.json").read_bytes())["room_decor"]["datas"] if any(v["pos_i_d"]==1 for v in r.get("pos_decor_info",[])))
    with connection(base) as admin:
        admin("CREATE DATABASE "+database)
        try:
            with connection(dsn) as query:
                from native_chair_lifecycle import exercise as chairs
                from native_stage_furniture_actions import exercise as stage_furniture
                if args.residents:
                    from native_home_residents import exercise
                    exercise(serving, character, go, place, stock, query, res, pb, MsgId)
                    return
                if args.chairs_only:
                    with serving():
                        chairs(character,query,stock,count,pb,MsgId)
                    return
                if args.furniture_replay:
                    from native_furniture_replay import exercise
                    with serving():
                        exercise(character,query,stock,count,go,pb,MsgId)
                    return
                if args.garden_projection:
                    from native_garden_projection import exercise
                    with serving():
                        exercise(character,query,stock,stock_support,count,res,lamp,pb,MsgId)
                    return
                if args.mobile_furniture:
                    from native_mobile_furniture import exercise
                    with serving():
                        exercise(character,query,stock,count,go,pb,MsgId)
                    return
                if args.public_capacity:
                    from native_public_furniture_capacity import exercise as public_capacity
                    def write_rules(settings, expect_success=True):
                        with TemporaryDirectory() as tmp:
                            path = Path(tmp) / "housing-rules.json"
                            path.write_text(json.dumps(settings), encoding="utf-8")
                            result = subprocess.run(
                                [str(args.server), "--offline-operation", "rules.set", "--settings", str(path)],
                                env=env, capture_output=True, timeout=30,
                            )
                            error = result.stderr.decode(errors="replace")
                            assert "stop the realm before changing its rules" not in error, error
                            assert (result.returncode == 0) == expect_success, error
                        return json.loads(result.stdout)["result"] if expect_success else None
                    public_capacity(serving, character, query, stock, count, pb, MsgId, write_rules)
                    return
                if args.stage_only:
                    with serving():
                        stage_furniture(character,query,stock,count,pb,MsgId)
                    return
                with serving():
                    a,owner,initial,_=character(0,True);b,guest,guest_main,_=character(1,True)
                    with a,b:
                        assert go(a,owner).scene_garden_data.garden_name=="owner"
                        assert call(b,"TransmitScene",91,friend_id=owner).status==780
                        assert call(b,"FriendAdd",92,player_id=owner).status==1
                        assert call(a,"FriendHandle",93,player_id=guest,is_agree=True).status==1
                        assert call(b,"TransmitScene",94,friend_id=owner).channel_id==owner
                        assert call(b,"SceneTransmit",95,player_id=owner).channel_label==owner
                        assert call(a,"SwitchGardenStatus",3,is_open=False).status==1
                        assert call(b,"SceneTransmit",96,player_id=owner).status==235
                        assert call(b,"ChangeSceneChannel",97,target_player_label=owner).status==235
                        go(b,owner,pb.StatusCode_SCENE_CHANNEL_PRIVATE)
                        assert call(a,"SwitchGardenStatus",4,is_open=True).status==1
                        assert call(b,"ChangeSceneChannel",98,target_player_label=owner).status==1
                        public=next_msg(b,MsgId.SceneDataNotice,pb.SceneDataNotice).data
                        assert public.scene_garden_data.garden_name=="owner"
                        equip_support(query,a,owner,initial,True)
                        equip_support(query,b,guest,guest_main,False)
                        fashion=100_000_000_000+guest*1000+22
                        assert call(a,"SceneSitChair",102,chair_id=fashion,is_sit=True).status==1
                        assert call(b,"SceneSitVehicle",103,chair_id=owner,seat_id=1,is_sit=True).status==1726
                        assert call(a,"SceneSitChair",104,chair_id=fashion,is_sit=False).status==1
                        assert call(b,"SceneSitVehicle",105,chair_id=owner,seat_id=1,is_sit=True).status==1
                        assert call(a,"SceneSitVehicle",106,chair_id=owner,seat_id=1,is_sit=True).status==581
                        assert call(a,"SceneSitVehicle",107,chair_id=owner,seat_id=0,is_sit=True).status==1
                        mounted=go(a,owner)
                        assert dict(mounted.vehicle_info_list[0].seat_info)=={0:owner,1:guest}
                        assert next(x for x in mounted.players if x.player_id==owner).vehicle_item_id==1009001
                        assert call(b,"SceneSitVehicle",108,chair_id=owner,is_sit=False).seat_id==1
                        assert call(b,"SceneSitVehicle",109,chair_id=owner,seat_id=1,is_sit=True).status==1
                        # Removing the owner's actual equipped vehicle detaches both riders immediately.
                        assert call(a,"UpdateCharacterAppearance",112,char_id=initial.team.char1,appearance=pb.CharacterAppearance()).status==1
                        assert not go(a,owner).vehicle_info_list
                        go(a,2)
                        assert call(b,"SceneSitVehicle",110,chair_id=owner,is_sit=False).status==583
                        go(a,owner)
                        likes=call(b,"DoLikes",10)
                        assert likes.status==1 and likes.like_nums==1 and call(b,"DoLikes",10)==likes
                        assert call(a,"GardenLikeRecord",11).record[0].player_id==guest
                        assert call(a,"GetGardenInfo",12).garden_info.access_num==1
                        from native_gomoku_actions import exercise
                        watcher,_,_,_=character(2,True)
                        with watcher:
                            go(watcher,owner)
                            winning,paid=exercise(a,b,watcher,owner,guest,call,next_msg,pb,MsgId,place,stock,query)
                        decor=pb.RoomDecorData(pos_id=1,decor_id=lamp,item_id=lamp)
                        assert call(b,"SetRoomDecor",16,decor_list=[decor]).status==3
                        assert call(a,"SetRoomDecor",17,decor_list=[decor]).status==1
                        assert list(next_msg(b,MsgId.RoomDecorNotice,pb.RoomDecorNotice).decor_list)==[decor]
                        balance=count(query,owner,item)
                        first=place(a,item);assert first.status==1
                        fid=first.furniture_details_info.furniture_id
                        assert place(a,item)==first and count(query,owner,item)==balance-1
                        assert dict(call(a,"GardenFurnitureScheme",70).schemes)==dict.fromkeys(range(3),"")
                        assert call(a,"GardenFurnitureSave",71,scheme_id=0).status==1
                        rename=pb.GardenFurnitureSchemeSetNameReq(scheme_id=0,name="first home")
                        a.sendall(encode(MsgId.GardenFurnitureSchemeSetNameReq,rename.SerializeToString(),72))
                        assert next_msg(a,MsgId.GardenFurnitureSchemeSetNameRsp,pb.GardenFurnitureSchemeSetNameRsp).status==1
                        assert list(call(a,"GardenSchemeFurnitureList",73,scheme_id=0).furniture_item_id)==[item]
                        assert call(b,"GardenFurnitureApplyScheme",74,scheme_id=0).status==3
                        assert call(b,"TakeOutFurniture",41,furniture_id=fid,is_put_in_package=True).status!=1
                        assert go(b,owner).scene_garden_data.furniture_player_map[fid]==owner
                        other=place(b,item);assert other.status==1 and not place(b,item,seq=32).status==1
                        assert call(a,"GardenFurnitureRemoveAll",75).status==1 and count(query,owner,item)==balance
                        assert set(go(b,owner).scene_garden_data.furniture_player_map)=={other.furniture_details_info.furniture_id}
                        assert call(a,"GardenFurnitureApplyScheme",76,scheme_id=0).status==1 and count(query,owner,item)==balance-1
                        chair=5043910
                        stock(query,owner,chair,1)
                        cid=next(c.character_id for c in initial.characters if c.character_id!=initial.team.char1)
                        chars=json.loads((res/"Character.json").read_bytes())
                        track=next(v for v in chars["character"]["datas"] if v["i_d"]==cid)["achieve_reward_i_d"]
                        medal=next(v for v in chars["character_achieve_reward"]["datas"] if v["i_d"]==track)["achieve_reward_info"][4]
                        stock(query,owner,medal["unlock_item_i_d"],medal["unlock_item_count"])
                        armchair=785432
                        chair_placed=place(a,chair,armchair,77)
                        assert chair_placed.status==1,chair_placed
                        extra=armchair*100+2
                        assert call(b,"SceneSitChair",80,chair_id=extra,seat_id=1,is_sit=True).status==1
                        assert call(a,"GardenPlaceCharacter",78,character_id=cid,furniture_id=extra,seat_id=1).status==1709
                        assert call(b,"SceneSitChair",81,chair_id=extra,seat_id=1,is_sit=False).status==1
                        assert call(a,"GardenPlaceCharacter",79,character_id=cid,furniture_id=extra,seat_id=1).status==1
                        assert call(b,"SceneSitChair",82,chair_id=extra,seat_id=1,is_sit=True).status==581
                        assert call(b,"SceneSitChair",83,chair_id=-armchair,seat_id=0,is_sit=True).status==1
                        snap=go(a,owner)
                        assert [(v.character_id,v.furniture_id,v.seat_id) for v in snap.placed_characters]==[(cid,extra,1)]
                        assert [(v.player_id,v.chair_id,v.seat_id) for v in snap.chair_info_list]==[(guest,-armchair,0)]
                        assert call(a,"UpdateTeam",84,char1=cid).status==1707
                        assert call(b,"TakeOutFurniture",42,furniture_id=other.furniture_details_info.furniture_id,is_put_in_package=True).status==1
                        go(b,2);before=count(query,guest,item)
                        transient=place(b,item);assert transient.status==1 and count(query,guest,item)==before-1
                        go(b,owner)
                        assert call(b,"PlayerPing",43).status==1 and count(query,guest,item)==before
                        hand=call(b,"HandingFurniture",44,item_id=item);assert hand.status==1
                        assert count(query,guest,item)==before-1
                        previews=go(a,owner).scene_garden_data.player_handing_furniture_info_map
                        assert previews[hand.furniture_id].player_id==guest
                    # EOF must repair the held preview, or the next boot will repair it exactly once.
                with serving():
                    c,one,main,scene=character(0,False)
                    with c:
                        assert one==owner
                        assert call(c,"GomokuSinglePlayerReward",312,**winning)==paid
                        data=go(c,owner)
                        assert cid in main.placed_characters and data.placed_characters[0].character_id==cid
                        assert call(c,"GardenFurnitureScheme",85).schemes[0]=="first home"
                        assert call(c,"TakeOutFurniture",86,furniture_id=armchair,is_put_in_package=True).status==1
                        assert not go(c,owner).placed_characters
                        assert data.room_decor_list[0]==decor and data.scene_garden_data.furniture_player_map[fid]==owner
                        assert next(x.num for x in main.furniture_item_info if x.item_id==item)==1
                        assert count(query,guest,item)==before
                        assert call(c,"SceneTransmit",99,player_id=guest).status==11
                        assert call(c,"TakeOutFurniture",50,furniture_id=fid,is_put_in_package=True).status==1
                        assert count(query,owner,item)==balance
                    stage_furniture(character,query,stock,count,pb,MsgId)
                    chairs(character,query,stock,count,pb,MsgId)
        finally:admin("DROP DATABASE "+database+" WITH (FORCE)")
    print("PASS private house/friend travel, likes, decor, escrow, three furnishing schemes, visitor furniture, chairs, fashion/vehicle support, cycle rejection, residents, party conflicts, preview, three-player Gomoku, durable arcade redemption, restart and public reclaim")

if __name__=="__main__":
    cli=ArgumentParser(description=__doc__)
    cli.add_argument("--legacy",type=Path,default=ROOT.parent/"OverField-Server")
    cli.add_argument("--server",type=Path,default=ROOT/"target/debug/of-game-server.exe")
    cli.add_argument("--chairs-only",action="store_true",help="Run only the multiplayer chair lifecycle checks")
    cli.add_argument("--stage-only",action="store_true")
    cli.add_argument("--residents", action="store_true", help="Test display eligibility and resident persistence")
    cli.add_argument("--public-capacity", action="store_true")
    cli.add_argument("--furniture-replay", action="store_true", help="Check repeated holds in large public and private gardens")
    cli.add_argument("--garden-projection", action="store_true", help="Compare live garden replays with same-room reloads")
    cli.add_argument("--mobile-furniture", action="store_true", help="Check Android and Windows views of the same furniture")
    run(cli.parse_args())
