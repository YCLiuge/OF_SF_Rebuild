"""Native multiplayer course scenarios. Run rust_native_teams.py --courses."""
from collections import defaultdict
from contextlib import ExitStack
import json
from time import time,sleep,monotonic


def courses(character,sql,legacy):
    from local_game_wire import encode,receive
    from test_game_realm import pb,MsgId
    observed=defaultdict(lambda:defaultdict(list))
    selected=("MPPlayRoomEventNotice","MPRoomEnterNotice","MPPlayRoomSettlementNotice",
              "SceneMPBeaconNotice","MPTeamBeaconNotice","MPBeaconCanStartNotice","MPRoomAssignHostNotice",
              "MPRoomDismissNotice","MPPlayRoomExitNotice","CollapseFailNotice",
              "SceneDataNotice","PlayerMPGameNotice","PlayerSceneSyncDataNotice","ServerSceneSyncDataNotice",
              "AchieveNotice")
    classes={getattr(MsgId,name):(name,getattr(pb,name)) for name in selected}
    seq=100
    def call(sock,name,code=1,**values):
        nonlocal seq
        seq+=1
        sock.sendall(encode(getattr(MsgId,name+"Req"),getattr(pb,name+"Req")(**values).SerializeToString(),seq))
        while True:
            head,data=receive(sock)
            if head.msg_id==getattr(MsgId,name+"Rsp") and head.packet_id==seq:
                rsp=getattr(pb,name+"Rsp").FromString(data)
                assert rsp.status==code,(name,code,rsp.status)
                return rsp
            if head.msg_id in classes:
                kind,cls=classes[head.msg_id]
                observed[sock][kind].append(cls.FromString(data))
    def last(sock,kind):
        call(sock,"PlayerPing")
        return observed[sock][kind][-1]
    pos=pb.Vector3(x=103,y=201,z=302)
    timer=lambda: int(time()*1000)
    def move(sock, location=pos):
        req=pb.PlayerSceneRecordReq()
        rec=req.data.char_recorder_data_lst.add(char_id=101001)
        rec.pos.CopyFrom(location);rec.rot.y=1
        sock.sendall(encode(MsgId.PlayerSceneRecordReq,req.SerializeToString(),99))
        call(sock,"PlayerPing")
    def life_events(sock):
        call(sock,"PlayerPing")
        return [item.player for notice in observed[sock]["ServerSceneSyncDataNotice"] for entry in notice.data for item in entry.server_data if item.action_type==pb.SceneActionType_UPDATE_CHARACTER_DEAD]
    def money(uid,item):
        result=sql(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory WHERE uid={uid} AND item_key={item} AND NOT instance")
        return pb.ItemDetail.FromString(bytes.fromhex(result[0])).main_item.base_item.num if result else 0
    def wait_start(stamp):
        sleep(max(0,(stamp-timer())/1000)+0.05)
    with ExitStack() as stack:
        def connect(i,new=True):
            c,uid,_=character(i,new);stack.enter_context(c);return c,uid
        (a,aa),(b,bb),(c,cc),(o,oo)=[connect(i) for i in range(4)]
        for client,ch in ((a,1),(b,1),(c,1),(o,2)):
            call(client,"ChangeSceneChannel",scene_id=9999,channel_label=ch);move(client)
        assert not life_events(o)
        call(a,"CharacterDead",3,character_id=999)
        call(a,"CharacterDead",character_id=101001);call(a,"CharacterDead",character_id=101001)
        assert len(life_events(b))==1 and life_events(b)[0].team.char1.is_dead
        call(a,"CharacterRevive",character_id=101001)
        assert not life_events(b)[-1].team.char1.is_dead and not life_events(o)
        from rust_native_abyss import exercise
        exercise(a,o,aa,call,sql,legacy,observed[a]["AchieveNotice"])
        move(a)
        created=call(a,"MPTeamCreate",team_name="联机验收",mode_id=1001,sub_mode_id=100101,character_id=101001)
        team=created.team_detail.base.team_id
        call(b,"MPBeaconAction",1608,action=2)
        assert not last(b,"SceneMPBeaconNotice").beacons[bb].ListFields()
        token=pb.ItemDetail();token.main_item.item_id=117;token.main_item.base_item.item_id=117;token.main_item.base_item.num=8
        sql(f"INSERT INTO of_native_econ_items VALUES({aa},false,117,decode('{token.SerializeToString().hex()}','hex')) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload")
        place=call(a,"MPBeaconAction",action=1,position=pos)
        assert place.beacon.status==1
        # A local prop already exists for the captain. Guests key it by team.
        assert aa != team and place.beacon.owner_id == aa
        assert list(last(a, "SceneMPBeaconNotice").beacons) == [aa]
        assert last(a, "MPTeamBeaconNotice").beacon.owner_id == aa
        assert last(b, "SceneMPBeaconNotice").beacons[team].position == pos
        assert last(b, "SceneMPBeaconNotice").beacons[team].owner_id == team
        # A real team ID must win over a historical join via a captain UID.
        sql(f"SELECT setval(pg_get_serial_sequence('of_native_mp_teams','id'),{aa},false)")
        other = call(o, "MPTeamCreate", team_name="二队", mode_id=1001, sub_mode_id=100101, character_id=101001)
        assert other.team_detail.base.team_id == aa
        call(b, "MPTeamJoin", 1637, team_id=aa, character_id=101001)
        call(o, "MPTeamDismiss")
        call(a,"MPGameStart",1644)
        call(o,"MPTeamJoin",1637,team_id=team,character_id=101001)
        for sock,label in ((b,aa),(c,team)):
            assert call(sock,"MPTeamJoin",team_id=label,character_id=101001).team_detail.base.team_id==team
        call(b,"MPBeaconAction",1609,action=1,position=pos)
        call(a,"MPGameStart",1645);call(a,"MPBeaconAction",1624,action=1,position=pos)
        assert call(a,"MPBeaconAction",action=2).beacon.status==2
        assert call(a,"MPBeaconAction",action=2,position=pos).beacon.status==1
        assert last(b, "MPTeamBeaconNotice").beacon.owner_id == team
        moves = len(observed[b]["SceneMPBeaconNotice"])
        call(a, "MPBeaconAction", action=2, position=pos)
        call(b, "PlayerPing")
        assert len(observed[b]["SceneMPBeaconNotice"]) == moves
        levels=json.loads((legacy/"resources/data/ScenesConfigAsset.json").read_text(encoding="utf-8-sig"))["MiniGameInfos"]
        if isinstance(levels,dict):levels=levels["datas"]
        levels={row["ID"]:row for row in levels}
        def in_place(sock, ready, expected=1, key=team):
            # Native client leaves both type tags at zero. False has an empty payload.
            params = [pb.CommonParam(int_value=key), pb.CommonParam(bool_value=ready)]
            reply = call(sock, "GenericSceneA", expected, generic_msg_id=3, params=params)
            assert reply.generic_msg_id == 3
            assert list(reply.params) == (params if expected == 1 else []), "retail retries on a missing ack"
        def start():
            call(a,"MPBeaconAction",action=4)
            in_place(o, True, 1608)
            in_place(b, True, 1608, team + 1)
            in_place(b, True)
            assert last(a, "MPTeamBeaconNotice").beacon.members[bb]
            tracked = ("MPTeamBeaconNotice", "SceneMPBeaconNotice", "MPBeaconCanStartNotice")
            def totals():
                call(a, "PlayerPing")
                return [len(observed[a][name]) for name in tracked]
            sent = totals()
            for _ in range(20):
                in_place(b, True)
                call(b, "MPBeaconPlayerReady", team_id=team, is_ready=True)
            assert call(b, "GenericSceneA", 3, generic_msg_id=3,
                        params=[pb.CommonParam(int_value=team)]).generic_msg_id == 3
            assert call(b, "GenericSceneA", 3, generic_msg_id=4).generic_msg_id == 4
            assert totals() == sent, "unchanged readiness must not rebroadcast"
            move(b, pb.Vector3(x=99000, y=1, z=1))
            in_place(b, True, 1625)
            in_place(b, False)
            assert not last(a, "MPTeamBeaconNotice").beacon.members[bb]
            in_place(b, True, 1625)
            move(b)
            in_place(b, True)
            call(b, "ChangeSceneChannel", scene_id=9999, channel_label=2)
            # Rsp precedes the departure transaction. A subsequent ordered
            # request on this same socket waits for publication to finish.
            in_place(b, True, 1625)
            assert not last(a, "MPTeamBeaconNotice").beacon.members[bb]
            call(b, "ChangeSceneChannel", scene_id=9999, channel_label=1)
            move(b)
            assert [x.owner_id for x in last(b, "SceneDataNotice").data.m_p_beacons] == [team]
            in_place(b, True)
            call(c,"MPBeaconPlayerReady",team_id=team,is_ready=True)
            assert last(a,"MPBeaconCanStartNotice").can_start
            before=money(aa,117)
            opened=call(a,"MPGameStart");assert opened.team_id==team
            call(a,"MPGameStart",1647);assert money(aa,117)==before-1
            call(b,"MPTeamQuit",1647);call(o,"MPPlayRoomReady",1628,ready=True)
            for sock in (a,b,c):call(sock,"MPPlayRoomReady",ready=True)
            enter=last(a,"MPRoomEnterNotice");ev=last(a,"MPPlayRoomEventNotice").events[-1]
            assert last(a,"MPRoomAssignHostNotice").room_id==team
            assert ev.event_type==2 and ev.play_mode==enter.game_mode_info.game_mode
            return enter,ev.game_start_time
        def leave(sockets):
            for client in sockets:assert call(client,"MPPlayRoomExit").team_id==team
            assert sql("SELECT count(*) FROM of_native_mp_rounds")==["0"]
        def smash(i):return pb.MPPlayRoomEvent(event_type=4,id=i)
        enter,stamp=start();n=levels[enter.game_mode_info.gameplay_id]["EntityCount"]
        assert list(enter.room_info.destroy_object.remain_object_list)==list(range(1,n+1))
        call(b,"MPPlayRoomEvent",1627,events=[smash(1)])
        call(o,"SceneTransmit",229,player_id=aa)
        call(a,"CharacterDead",character_id=101001)
        assert life_events(b)[-1].team.char1.is_dead
        assert sql(f"SELECT count(*) FROM of_native_downed WHERE uid={aa} AND scope=-1")==["1"]
        assert sql(f"SELECT count(*) FROM of_native_downed WHERE uid={aa} AND scope=0")==["0"]
        # Observe the same channel from outside the round. Drain earlier
        # notices before reconnecting so even a transient public ENTER counts.
        call(o,"ChangeSceneChannel",scene_id=9999,channel_label=1)
        public = last(o,"SceneDataNotice").data
        assert public.channel_label == 1 and [p.player_id for p in public.players] == [oo]
        sync = "ServerSceneSyncDataNotice"
        offsets = {}
        for viewer in (o,a,c):
            call(viewer,"PlayerPing")
            offsets[viewer] = len(observed[viewer][sync])
        b.close();b,uid=connect(1,False);assert uid==bb
        snapshot=last(b,"PlayerMPGameNotice")
        assert snapshot.m_p_room.game_start_time==stamp and snapshot.m_p_team.base.mode_info.gameplay_id==enter.game_mode_info.gameplay_id
        for viewer in (o,a,c):
            call(viewer,"PlayerPing")
            changes = [action.action_type for notice in observed[viewer][sync][offsets[viewer]:]
                       for entry in notice.data if entry.player_id == bb
                       for action in entry.server_data
                       if action.action_type in (pb.SceneActionType_LEAVE, pb.SceneActionType_ENTER)]
            expected = [] if viewer is o else [pb.SceneActionType_LEAVE, pb.SceneActionType_ENTER]
            assert changes == expected, (viewer is o, changes)
        call(o,"ChangeSceneChannel",scene_id=9999,channel_label=2)
        wait_start(stamp)
        before=[money(uid,121) for uid in (aa,bb,cc,oo)]
        call(a,"MPPlayRoomEvent",3,events=[smash(1),smash(n+1)])
        call(b,"MPPlayRoomEvent",events=[smash(1)])
        call(b,"MPPlayRoomEvent",events=[smash(1)])
        call(c,"MPPlayRoomExit")
        call(a,"MPPlayRoomEvent",events=[smash(i) for i in range(2,n+1)])
        result=last(b,"MPPlayRoomSettlementNotice")
        assert result.rank.star==3 and {row.player_id:row.count for row in result.rank.destroy_object}=={aa:n-1,bb:1,cc:0}
        assert result.rewards[0].main_item.base_item.num==1500
        assert [money(uid,121)-prior for uid,prior in zip((aa,bb,cc,oo),before)]==[1500,1500,0,0]
        call(a,"MPPlayRoomEvent",1627,events=[smash(1)])
        assert call(a,"MPPlayRoomRewardInfo").score_week_remain==5000000-1500
        leave((a,b))
        call(a,"MPTeamGameModeChange",mode_id=1002,sub_mode_id=100201)
        # Changing the mode withdraws a previous beacon in the original service.
        if sql("SELECT count(*) FROM of_native_mp_beacons")==["0"]:call(a,"MPBeaconAction",action=1,position=pos)
        enter,stamp=start();wait_start(stamp)
        pads=levels[enter.game_mode_info.gameplay_id]["EntityCount"]
        assert list(enter.room_info.magic_platform.show_platform_list)==[1]
        call(a,"MPPlayRoomEvent",events=[pb.MPPlayRoomEvent(event_type=7,id=1)])
        call(a,"MPPlayRoomEvent",events=[pb.MPPlayRoomEvent(event_type=8,id=1)])
        sleep(5.6)
        call(b,"PlayerPing")
        assert any(ev.event_type==10 and ev.id==2 for n in observed[b]["MPPlayRoomEventNotice"] for ev in n.events)
        for client in (a,b,c):
            call(client,"MPPlayRoomEvent",events=[pb.MPPlayRoomEvent(event_type=7,id=i) for i in range(1,pads+1)])
        result=last(a,"MPPlayRoomSettlementNotice")
        assert result.rank.star==3 and {r.player_id for r in result.rank.magic_platform}=={aa,bb,cc}
        leave((a,b,c))
        call(o,"SendChatMsg",1608,text="/collapse")
        call(b,"SendChatMsg",1609,text="/collapse")
        assert "坍塌" in call(a,"SendChatMsg",text="/collapse").text
        enter,stamp=start()
        assert enter.game_mode_info.game_mode==5 and enter.game_mode_info.sub_mode_id==100601
        wait_start(stamp)
        for sock in (b,b,a,c):call(sock,"CollapseFail")
        result=last(a,"MPPlayRoomSettlementNotice")
        assert not result.rewards and {r.player_id:r.count for r in result.rank.collapse_object}=={aa:0,bb:0,cc:0}
        call(a,"CollapseFail",1627)
        leave((a,b,c))
        # Confirm loading-timeout cleanup without requiring a gameplay message.
        call(a,"MPBeaconAction",action=4)
        for sock in (b,c):call(sock,"MPBeaconPlayerReady",team_id=team,is_ready=True)
        call(a,"MPGameStart")
        sql(f"UPDATE of_native_mp_rounds SET state=jsonb_set(state::jsonb,'{{opened}}','1')::text,due=1 WHERE team={team}")
        until=monotonic()+6
        while sql("SELECT count(*) FROM of_native_mp_rounds")!=["0"] and monotonic()<until:sleep(.1)
        assert sql("SELECT count(*) FROM of_native_mp_rounds")==["0"]
        assert last(c,"MPRoomDismissNotice").team_id==team
        call(a,"ChangeSceneChannel",scene_id=9999,channel_label=2)
        call(a,"MPBeaconAction",1639,action=3)
        assert not last(b, "SceneMPBeaconNotice").beacons[team].ListFields()
        in_place(b, True, 1639)
        call(o,"PlayerPing")
        assert not observed[o]["MPRoomEnterNotice"] and not observed[o]["MPPlayRoomSettlementNotice"]
        assert not observed[o]["SceneMPBeaconNotice"]
    print("PASS native PostgreSQL + four TCP players: beacon, countdown, reconnect, course event batching, rankings, quotas, atomic tickets and arcade credits, both courses and optional collapse")
