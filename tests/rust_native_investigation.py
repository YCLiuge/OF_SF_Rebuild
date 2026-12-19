"""National PC client scenarios against a fresh authoritative PostgreSQL realm."""
from itertools import count
from time import time
from rust_native_tls import connection


def pin(peer,dsn,pb,connect):
    from test_native_gacha import call
    other,main=connect(True,"pin-other")
    assert not main.sp_open_status and not main.sp_check_status
    index=count(200); a,b="012345","543219"
    def op(peer,kind,value,old="",packet=None):
        peer.stream.settimeout(35)
        result=call(peer.stream,"SPOperate",packet or next(index),operate_type=kind,password=value,old_password=old)
        return result.status,result.sp_open_status,result.sp_check_status
    uid=peer.player_id
    with connection(dsn) as query:
        for invalid in ("", "１２３４５６","12345","abc123"):
            assert op(peer,1,invalid)==(3,False,False)
        assert op(peer,1,a)==(1,True,True)
        assert op(other,3,a)==(2,False,False)
        assert op(other,1,a)==(1,True,True)
        assert query("SELECT count(DISTINCT salt) FROM of_native_secondary_pin")==["2"]
        assert op(peer,3,b,packet=860)==(2,True,False)
        assert op(peer,3,b,packet=860)==(2,True,False)
        assert query(f"SELECT failures FROM of_native_secondary_pin WHERE uid={uid}")==["1"]
        assert op(peer,2,b,old=a)==(1,True,True)
        peer.stream.close();peer,main=connect(False)
        assert main.sp_open_status and not main.sp_check_status
        for _ in range(5):assert op(peer,3,a)==(2,True,False)
        assert int(query(f"SELECT blocked_until FROM of_native_secondary_pin WHERE uid={uid}")[0])>int(time())
        assert op(peer,3,b,packet=861)==(2,True,False)
        query(f"UPDATE of_native_secondary_pin SET blocked_until=0 WHERE uid={uid}")
        assert op(peer,3,b,packet=861)==(1,True,True)
        assert op(peer,4,a)==(2,True,False)
        assert op(peer,3,b,packet=861)==(1,True,False)
        assert op(peer,4,b)==(1,False,False)
    print("PASS two independent PIN salts, wrong-packet replay, persistent cooldown, change/close and physical reconnect flags")


def world(legacy,peer,dsn,pb,connect):
    from local_game_wire import encode, receive
    from test_native_gacha import call
    from test_game_realm import next_msg,MsgId
    helper,_=connect(True,"rift-friend");other,_=connect(True,"rift-other")
    a,b,c=peer.stream,helper.stream,other.stream
    uid,friend=peer.player_id,helper.player_id
    def rpc(sock,name,**fields):return call(sock,name,getattr(MsgId,name+"Req"),**fields)
    with connection(dsn) as query:
        def stock(item,n):
            value=pb.ItemDetail(main_item=pb.ItemInfo(item_id=item,base_item=pb.BaseItem(item_id=item,num=n)))
            query(f"INSERT INTO of_native_econ_items VALUES({uid},false,{item},decode('{value.SerializeToString().hex()}','hex')) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload")
        def balance(who,item):
            rows=query(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory WHERE uid={who} AND NOT instance AND item_key={item}")
            return pb.ItemDetail.FromString(bytes.fromhex(rows[0])).main_item.base_item.num if rows else 0
        areas=rpc(a,"ExploreInit");assert {r.explore_id for r in areas.explore}=={10101,10102,10201,10202,10301}
        assert rpc(a,"Explore",explore_id=901,is_activity=True).status==30
        assert all(balance(uid,i)>0 for i in (100001502,100001503)),"new PC character lacks map permits"
        assert rpc(a,"Explore",explore_id=10201).status==1 and rpc(a,"ExploreCancel",explore_id=10201).status==1
        assert rpc(a,"SelfIntervalInit").interval_id==101
        stock(102,0);area={"explore_id":10101}
        assert rpc(a,"Explore",**area).status==1 and rpc(a,"Explore",**area).status==693
        assert rpc(a,"ExploreReward",**area).status==698 and rpc(a,"ExploreQuickFinish",**area).status==13
        stock(102,2);assert rpc(a,"ExploreQuickFinish",**area).status==1 and balance(uid,102)==1
        assert rpc(a,"ExploreQuickFinish",**area).status==207
        initial={i:balance(uid,i) for i in (101,109)}
        assert rpc(a,"ExploreReward",**area).explore.times==1
        assert rpc(a,"ExploreCollectReward",**area).explore.collect_reward
        assert rpc(a,"ExploreCollectReward",**area).status==207
        assert all(balance(uid,i)==n+15 for i,n in initial.items())
        captain=rpc(a,"IntervalStart");assert captain.status==1 and rpc(a,"IntervalStart")==captain
        run=rpc(a,"SelfIntervalInit").interval; key=dict(friend_id=uid,interval_param=str(run.create_time))
        assert rpc(b,"IntervalJoin",**key).status==780 and rpc(c,"IntervalReward",**key).status==3
        assert rpc(a,"FriendAdd",player_id=friend).status==1 and rpc(b,"FriendHandle",player_id=uid,is_agree=True).status==1
        assert rpc(b,"FriendIntervalInit").friend_infos[0].player_id==uid
        before=balance(friend,10); joined=rpc(b,"IntervalJoin",**key)
        assert joined.status==1 and joined.finish_time==captain.finish_time-600000
        notice=next_msg(a,MsgId.IntervalChangeNotice,pb.IntervalChangeNotice);assert notice.finish_time==joined.finish_time
        assert rpc(b,"IntervalJoin",**key)==joined and balance(friend,10)==before-10
        assert [v.player_id for v in rpc(a,"SelfIntervalInit").interval.member]==[uid,friend]
        assert rpc(a,"IntervalQuick").status==13
        query(f"UPDATE of_native_interval_runs SET finish=(extract(epoch from clock_timestamp())*1000)::bigint+61500 WHERE owner={uid}")
        stock(102,200);assert rpc(a,"IntervalQuick").status==1 and balance(uid,102)==180
        assert rpc(a,"IntervalQuick").status==718
        for sock,q in [(a,2),(b,1)]:
            got=rpc(sock,"IntervalReward",**key);assert got.status==1 and {v.main_item.item_id:v.main_item.base_item.num for v in got.rewards}=={101:q,109:q}
            assert rpc(sock,"IntervalReward",**key).status==207
        assert not rpc(b,"FriendIntervalInit").join_infos
        when=rpc(a,"SupplyBoxInfo").next_reward_time;assert rpc(a,"SupplyBoxReward").next_reward_time==when
        query(f"UPDATE of_native_players SET supply_next=1 WHERE uid={uid}");before=balance(uid,101)
        assert rpc(a,"SupplyBoxReward").status==1 and rpc(a,"SupplyBoxReward").status==2 and balance(uid,101)==before+1000
        assert rpc(a,"CollectMoon",moon_id=11001001).status==904
        def moon_info(sock,scene_id):
            request=pb.GetCollectMoonInfoReq(scene_id=scene_id)
            sock.sendall(encode(MsgId.GetCollectMoonInfoReq,request.SerializeToString(),9909))
            notices=[]
            for _ in range(160):
                header,raw=receive(sock)
                if header.msg_id==MsgId.CollectMoonInfoUpdateNotice:
                    notices.append(pb.CollectMoonInfoUpdateNotice.FromString(raw).status)
                if header.msg_id==MsgId.GetCollectMoonInfoRsp and header.packet_id==9909:
                    info=pb.GetCollectMoonInfoRsp.FromString(raw)
                    break
            else:
                raise AssertionError("moon state response missing")
            assert not notices
            assert info.status==1 and info.scene_id==scene_id
            return list(info.collected_moon_ids)
        def moon_scene(scene_id, refresh=True):
            assert rpc(a,"ChangeSceneChannel",scene_id=scene_id).status==1
            view=next_msg(a,MsgId.SceneDataNotice,pb.SceneDataNotice)
            assert view.data.scene_id==scene_id
            if refresh:
                assert next_msg(a,MsgId.CollectMoonInfoUpdateNotice,pb.CollectMoonInfoUpdateNotice).status==1
            assert moon_info(a,5 if scene_id!=5 else 4)==[]
            return moon_info(a,scene_id)
        assert moon_scene(1)==[]
        assert moon_info(a,1)==[]
        assert moon_scene(1,refresh=False)==[]
        start=balance(uid,124)
        first=call(a,"CollectMoon",9910,moon_id=11001001)
        assert first.status==1 and [(i.main_item.item_id,i.main_item.base_item.num) for i in first.rewards]==[(124,5)]
        assert call(a,"CollectMoon",9910,moon_id=11001001)==first
        assert not call(a,"CollectMoon",9911,moon_id=11001001).rewards
        assert balance(uid,124)==start+5
        stock(124,2**32-1)
        assert call(a,"CollectMoon",9912,moon_id=11001002).status!=1
        assert list(rpc(a,"GetCollectMoonInfo",scene_id=1).collected_moon_ids)==[11001001]
        stock(124,start+5)
        assert call(a,"CollectMoon",9912,moon_id=11001002).rewards[0].main_item.base_item.num==5
        assert balance(uid,124)==start+10
        assert moon_scene(2)==[]
        assert call(a,"CollectMoon",9910,moon_id=11001001).status==904
        assert moon_scene(1)==[11001001,11001002]
        assert not rpc(b,"GetCollectMoonInfo",scene_id=1).collected_moon_ids
        emotion_scene, emotion = emotion_moons(a,b,uid,pb,query,rpc,moon_scene)
        if emotion_scene != 1:
            assert moon_scene(1)==[11001001,11001002]
        data=pb.MoonSpotData(id=1);data.pos.x=100;data.rot.y=1
        assert rpc(b,"PlaceMoonSpot",operate=1,data=data).status==2
        query(f"INSERT INTO of_native_gm(uid) VALUES({uid}),({friend})")
        assert rpc(a,"PlaceMoonSpot",operate=1,data=data).status==1
        spots=query(f"SELECT id FROM of_native_moon_spots WHERE owner={uid}");assert len(spots)==1
        assert rpc(a,"PlaceMoonSpot",operate=1,data=data).status==1 and query("SELECT count(*) FROM of_native_moon_spots")==["1"]
        spot=pb.MoonSpotData(instance_id=int(spots[0]));assert rpc(b,"PlaceMoonSpot",operate=2,data=spot).status==3
        spot.pos.x=55;spot.rot.y=1;assert rpc(a,"PlaceMoonSpot",operate=3,data=spot).status==1
        assert rpc(a,"PlaceMoonSpot",operate=2,data=spot).status==1 and query("SELECT count(*) FROM of_native_moon_spots")==["0"]
        disassemble(a,b,uid,pb,query,rpc)
        a.close()
        again,main=connect(False)
        assert main.scene_id==1
        assert next_msg(again.stream,MsgId.CollectMoonInfoUpdateNotice,pb.CollectMoonInfoUpdateNotice).status==1
        assert moon_info(again.stream,5)==[]
        assert moon_info(again.stream,1)==[11001001,11001002]
        assert emotion_state(again.stream,rpc,emotion_scene)[emotion]
        assert emotion_state(again.stream,rpc,1003)[11153001]
        assert not call(again.stream,"CollectMoon",9920,moon_id=11001001).rewards
        assert balance(uid,124)==start+10
    print("PASS three national TLS clients: investigations, cross-role rift joins and notices, exact rewards, supply, daily emotion moons, field fragments, GM beacon ownership, atomic gear disassembly and replay")


def emotion_state(sock,rpc,scene):
    return {info.moon_id:info.interacted for info in rpc(sock,"GetCollectMoonInfo",scene_id=scene).emotion_moons}


def emotion_moons(a,b,uid,pb,query,rpc,enter):
    from hashlib import sha256
    from test_native_gacha import call

    maps=(1,2,3,4,5,1000,1001,1002)
    ordinary={scene:emotion_state(a,rpc,scene) for scene in maps}
    rotating=[scene for scene in maps if ordinary[scene]]
    assert len(rotating)==1 and len(ordinary[rotating[0]])==6,ordinary
    scene=rotating[0]
    points=ordinary[scene]
    assert not any(points.values()) and points==emotion_state(b,rpc,scene)
    assert all(moon//1000%100==(scene-950 if scene>=1000 else scene) for moon in points)
    fixed={11153001:False,11153002:False,11153003:False}
    assert emotion_state(a,rpc,1003)==emotion_state(b,rpc,1003)==fixed
    assert emotion_state(a,rpc,100)=={}
    generic=rpc(a,"GenericGameB",generic_msg_id=6)
    assert generic.status==1 and generic.generic_msg_id==0 and [p.int_value for p in generic.params]==[1003]

    day=int(query("SELECT floor((extract(epoch from clock_timestamp())+10800)/86400)::bigint")[0])
    fixed_id=11153001
    legacy_packet=9951
    def old_receipt(moon_id,packet):
        request=pb.EmotionMoonInteractReq(emotion_moon_id=moon_id)
        response=pb.EmotionMoonInteractRsp(status=1,info=pb.EmotionMoonInfo(moon_id=moon_id,interacted=True))
        query(f"""INSERT INTO of_native_mutation_receipts(uid,session,msg,packet,digest,result)
          SELECT uid,coalesce(economic_session,epoch),2581,{packet},
            decode('{sha256(request.SerializeToString()).hexdigest()}','hex'),
            decode('{response.SerializeToString().hex()}','hex')
          FROM of_native_players WHERE uid={uid}""")

    def last_day(moon_id):
        return query(f"SELECT value FROM of_native_recovery WHERE uid={uid} AND kind='emotion_moon_daily' AND key='{moon_id}'")

    # Existing permanent marks and yesterday's latest-day row do not turn today's point off.
    query(f"INSERT INTO of_native_goal_claims VALUES({uid},'emotion_moons',{fixed_id})")
    query(f"INSERT INTO of_native_recovery VALUES({uid},'emotion_moon_daily','{fixed_id}','{day-1}')")
    old_receipt(fixed_id,legacy_packet)
    enter(1003)
    assert emotion_state(a,rpc,1003)==fixed
    fixed_reply=call(a,"EmotionMoonInteract",legacy_packet,emotion_moon_id=fixed_id)
    assert fixed_reply.status==1 and fixed_reply.info.interacted and last_day(fixed_id)==[str(day)]
    assert call(a,"EmotionMoonInteract",legacy_packet,emotion_moon_id=fixed_id)==fixed_reply
    assert emotion_state(a,rpc,1003)=={**fixed,fixed_id:True}
    assert emotion_state(b,rpc,1003)==fixed
    assert query(f"SELECT count(*) FROM of_native_goal_claims WHERE uid={uid} AND system='emotion_moons' AND key={fixed_id}")==["1"]

    inactive=2 if scene==1 else 1
    inactive_id=11100001+1000*inactive
    enter(inactive)
    old_receipt(inactive_id,9952)
    assert call(a,"EmotionMoonInteract",9952,emotion_moon_id=inactive_id).status==3
    assert last_day(inactive_id)==[]
    enter(scene)
    point=next(iter(points))
    assert call(a,"EmotionMoonInteract",legacy_packet,emotion_moon_id=fixed_id).status==3
    assert call(a,"EmotionMoonInteract",9953,emotion_moon_id=11001001).status==3
    reply=call(a,"EmotionMoonInteract",9954,emotion_moon_id=point)
    assert reply.status==1 and reply.info.interacted and last_day(point)==[str(day)]
    assert call(a,"EmotionMoonInteract",9954,emotion_moon_id=point)==reply
    assert emotion_state(a,rpc,scene)=={**points,point:True} and emotion_state(b,rpc,scene)==points
    return scene,point


def disassemble(a,b,uid,pb,query,rpc):
    from test_native_gacha import call
    weapons=[5000201,5000202];armor=5000203
    for key,kind,template in [(weapons[0],"weapon",1302503),(weapons[1],"weapon",1302503),(armor,"armor",2115002)]:
        item=pb.ItemDetail(main_item=pb.ItemInfo(item_id=template,item_tag=2 if kind=="weapon" else 3))
        obj=getattr(item.main_item,kind);setattr(obj,kind+"_id",template);obj.instance_id=key;obj.level=100;obj.property_index=11
        if key==weapons[1]:obj.is_lock=True
        query(f"INSERT INTO of_native_econ_items VALUES({uid},true,{key},decode('{item.SerializeToString().hex()}','hex'))")
    assert rpc(a,"EquipDisassemble",weapon_ids=weapons).status==3
    assert rpc(b,"EquipDisassemble",weapon_ids=weapons[:1]).status==3
    assert rpc(a,"EquipDisassemble",weapon_ids=[armor]).status==3
    assert rpc(a,"EquipDisassemble",weapon_ids=[weapons[0]]*2).status==3
    fields={"weapon_ids":weapons[:1],"armor_ids":[armor]}
    done=rpc(a,"EquipDisassemble",**fields);assert done.status==1 and list(done.weapon_ids)==weapons[:1] and list(done.armor_ids)==[armor] and done.items,done
    assert rpc(a,"EquipDisassemble",**fields)==done and call(a,"EquipDisassemble",9915,**fields).status==3
    assert query(f"SELECT count(*) FROM of_native_econ_inventory WHERE uid={uid} AND instance AND item_key IN ({weapons[0]},{armor})")==["0"]
