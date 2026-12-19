"""Exercise the retail plaza protocol with isolated and nearby real TLS clients."""
from itertools import count
import json
from time import sleep
from rust_native_tls import connection


def exercise(legacy,peer,dsn,pb,connect):
    from test_native_gacha import call
    from test_game_realm import MsgId,next_msg
    from local_game_wire import receive,encode
    a=peer.stream;owner=peer.player_id
    b,_=connect(True,"student");student=b.player_id;b=b.stream
    c,_=connect(True,"witness");c=c.stream;seq=count(3000)
    def rpc(s,name,packet=None,**fields):return call(s,name,packet or next(seq),**fields)
    def frames(s):
        s.sendall(encode(MsgId.PlayerPingReq,pb.PlayerPingReq().SerializeToString(),3888));out=[]
        kinds=("PopEmojiNotice","PlaceCampFireNotice","RemoveCampFireNotice","SceneInterActionPlayStatusNotice","SendActionNotice","SendActionStudyNotice","ActionStudyNotice","SendMultipleActionCompleteNotice","ClapResultNotice","ThrowDiceNotice","ThrowDiceResultNotice","ServerSceneSyncDataNotice","AchieveActionUnLockNotice","SceneSitChairRsp")
        known={getattr(MsgId,k):getattr(pb,k) for k in kinds}
        while True:
            h,raw=receive(s)
            if h.msg_id==MsgId.PlayerPingRsp and h.packet_id==3888:return out
            if h.msg_id in known:out.append(known[h.msg_id].FromString(raw))
    def notices(s,kind):return [v for v in frames(s) if isinstance(v,getattr(pb,kind))]
    def locate(s,channel):
        assert rpc(s,"ChangeSceneChannel",scene_id=9999,channel_label=channel).status==1
        return next_msg(s,MsgId.SceneDataNotice,pb.SceneDataNotice).data
    assert rpc(a,"CollectVoiceRegion",voice_id=101).status==1
    assert rpc(a,"CollectVoiceRegion",voice_id=999999).status==3
    for s,ch in [(a,1),(b,1),(c,2)]:locate(s,ch)
    assert rpc(a,"CollectVoiceRegion",voice_id=101).status==3
    assert rpc(a,"PopEmoji",emoji_id=612033).status==12
    for sequence in (5201, 5201, 5202):
        assert rpc(a,"PopEmoji",sequence,emoji_id=101).status==1
    assert [v.from_player_id for v in notices(b,"PopEmojiNotice")]==[owner,owner]
    assert not notices(c,"PopEmojiNotice")
    for sitting in (True, False):
        for _ in range(2):
            assert rpc(a,"SceneSitChair",chair_id=1,seat_id=0,is_sit=sitting).status==1
        seen=notices(b,"SceneSitChairRsp")
        assert [(v.player_id,v.chair_id,v.is_sit) for v in seen]==[(owner,1,sitting)]
        assert not notices(c,"SceneSitChairRsp")

    # Day 9's first gondola has four seats. The first nearby chair has only one.
    def ride(s,seat=3,sitting=True,chair=10126):
        return rpc(s,"SceneSitChair",chair_id=chair,seat_id=seat,is_sit=sitting)
    assert ride(a,-1).status==3 and ride(a,4).status==3
    assert ride(a,1,chair=10141).status==3 and ride(a,0,chair=10231).status==3
    boarded=ride(a)
    assert boarded==pb.SceneSitChairRsp(status=1,player_id=owner,chair_id=10126,seat_id=3,is_sit=True),boarded
    for fid in (10126,101):  # Direct ID, or secondary controllers 10101/10102.
        assert rpc(a,"PlaceFurniture",furniture_id=fid,furniture_item_id=5043910).status==1709
    assert ride(a)==boarded and notices(b,"SceneSitChairRsp")==[boarded]
    assert not notices(c,"SceneSitChairRsp")
    assert ride(b).status==581 and ride(a,0).status==582
    assert ride(a,0,False).status==3 and ride(b,0).status==1
    assert ride(c).status==1  # Same seat on channel 2.
    snapshot=locate(c,1)
    assert {(v.player_id,v.chair_id,v.seat_id) for v in snapshot.chair_info_list}=={
        (owner,10126,3),(student,10126,0)}
    assert ride(a,sitting=False).status==1
    locate(b,2)
    left=notices(c,"SceneSitChairRsp")
    assert [(v.player_id,v.chair_id,v.seat_id,v.is_sit) for v in left]==[
        (owner,10126,3,False),(student,10126,0,False)]
    assert ride(c,0).status==1 and ride(c,0,False).status==1
    locate(c,2)
    locate(b,1)

    act=pb.ScenePlayerActionStatus(id=39,value1=101)
    assert rpc(a,"SceneInterActionPlayStatus",push_type=2,action_status=act).status==1
    assert notices(b,"SceneInterActionPlayStatusNotice")[0].action_status==act and not notices(c,"SceneInterActionPlayStatusNotice")
    all=locate(c,1);assert next(v for v in all.players if v.player_id==owner).status==act
    assert rpc(a,"SceneInterActionPlayStatus",push_type=3,action_status=act).status==1;locate(c,2)
    def clap(s,x,z,seq):return rpc(s,"Clap",seq,movement_id=1061,position=pb.Vector3(x=x),forward=pb.Vector3(z=z))
    assert clap(a,0,100,5301).status==1 and clap(b,201,-100,5302).status==1 and not notices(a,"ClapResultNotice")
    assert clap(b,100,-100,5303).status==1
    assert list(notices(a,"ClapResultNotice")[0].matched_player_id_lst)==[owner,student] and not notices(c,"ClapResultNotice")
    assert clap(b,100,-100,5303).status==1 and not notices(a,"ClapResultNotice")
    assert rpc(a,"SendAction",action_id=10000).status==1
    assert notices(b,"SendActionNotice")[0].multiple_need_count==1
    assert rpc(c,"MultipleActionAccept",action_id=10000,from_player_id=owner).status==1708
    assert rpc(b,"MultipleActionAccept",action_id=10000,from_player_id=owner).status==1724
    assert rpc(a,"FriendAdd",player_id=student).status==1
    assert rpc(b,"FriendHandle",player_id=owner,is_agree=True).status==1
    with connection(dsn) as query:
        query(f"UPDATE of_native_friends SET intimacy=150 WHERE owner IN ({owner},{student}) AND other_uid IN ({owner},{student})")
    accepted=rpc(b,"MultipleActionAccept",5304,action_id=10000,from_player_id=owner)
    assert accepted.status==1,(accepted,[(v.player_id,str(v.team.char1.pos)) for v in all.players])
    assert list(notices(a,"SendMultipleActionCompleteNotice")[0].action_player_ids)==[owner,student]
    assert rpc(b,"MultipleActionAccept",5304,action_id=10000,from_player_id=owner).status==1 and not notices(a,"SendMultipleActionCompleteNotice")
    with connection(dsn) as query:
        def seed(who,item,n):
            d=pb.ItemDetail(main_item=pb.ItemInfo(item_id=item,base_item=pb.BaseItem(item_id=item,num=n)))
            query(f"INSERT INTO of_native_econ_items VALUES({who},false,{item},decode('{d.SerializeToString().hex()}','hex')) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload")
        for who in (owner,student):seed(who,2020,1)
        for s,die,pips in [(a,31,2),(b,32,5)]:
            assert rpc(s,"ThrowDice",5501,dice_id=die,pips=pips,position=pb.Vector3()).status==1
            assert rpc(s,"ThrowDice",5501,dice_id=die,pips=pips,position=pb.Vector3()).status==1
            assert rpc(s,"ThrowDice",5502,dice_id=die,pips=pips,position=pb.Vector3()).status==13
        result=notices(a,"ThrowDiceResultNotice")[-1].zone_result_lst[0].result_lst
        assert [(v.player_id,v.pips,v.won_result) for v in result]==[(owner,2,0),(student,5,1)] and not notices(c,"ThrowDiceNotice")
        seed(owner,2050,1);seed(owner,2051,1)
        camp=rpc(a,"PlaceCampFire",5601,action_id=1050,pos=pb.Vector3());assert camp.status==1 and camp.camp_fire.player_id==owner
        assert rpc(a,"PlaceCampFire",5601,action_id=1050,pos=pb.Vector3())==camp
        assert len(notices(b,"PlaceCampFireNotice"))==1 and not notices(c,"PlaceCampFireNotice")
        assert rpc(a,"PlaceCampFire",action_id=1051,pos=pb.Vector3(x=590)).status==1470
        assert rpc(a,"PlaceCampFire",action_id=1050,pos=pb.Vector3(x=900)).status==13
        assert list(locate(c,1).camp_fires)==[camp.camp_fire];locate(c,2)
        assert rpc(b,"RemoveCampFire",camp_fire_id=camp.camp_fire.id).status==3
        assert rpc(a,"RemoveCampFire",camp_fire_id=camp.camp_fire.id).status==1
        assert notices(b,"RemoveCampFireNotice")[0].camp_fire_id[0]==camp.camp_fire.id
        music=json.loads((legacy/"resources/data/PlazaMusic.json").read_bytes());item=music["instruments"][0];song=music["notes"][0]
        assert rpc(a,"PlayMusicNote",music_note_id=song).status==3
        assert rpc(a,"ChangeMusicalItem",musical_item_instance_id=item).musical_item_id==item
        assert rpc(a,"ChangeMusicalItem",source=1,musical_item_instance_id=43212).status==1706
        assert rpc(a,"PlaceFurniture",furniture_item_id=item,furniture_id=43212,pos=pb.Vector3(x=21)).status==1
        assert rpc(b,"ChangeMusicalItem",source=1,musical_item_instance_id=43212).musical_item_id==item
        first=rpc(a,"PlayMusicNote",5701,music_note_id=song)
        sleep(.005)  # A fresh self-start would otherwise round to the same millisecond.
        assert first.status==1 and rpc(a,"PlayMusicNote",5701,music_note_id=song)==first
        assert sum(
            action.player.HasField("playing_music_note")
            for v in notices(b,"ServerSceneSyncDataNotice") for row in v.data
            if row.player_id==owner for action in row.server_data
            if action.action_type==pb.SceneActionType_UPDATE_MUSICAL_ITEM
        )==1
        assert rpc(b,"PlayMusicNote",music_note_id=song,join_player_id=owner).start_time==first.start_time
        assert rpc(c,"PlayMusicNote",music_note_id=song,join_player_id=owner).status==3
        def student_music():
            return [action.player for v in notices(a,"ServerSceneSyncDataNotice") for row in v.data
                    if row.player_id==student for action in row.server_data
                    if action.action_type==pb.SceneActionType_UPDATE_MUSICAL_ITEM]
        assert student_music()[-1].playing_music_note.start_time==first.start_time
        assert rpc(b,"PlayMusicNote",music_note_id=song,join_player_id=owner).start_time==first.start_time
        assert not student_music()
        assert rpc(b,"PlayMusicNote").status==1
        assert not student_music()[-1].HasField("playing_music_note")
        assert rpc(b,"PlayMusicNote").status==1
        assert not student_music()
        clip=10043;cfg=json.loads((legacy/"resources/data/Expression.json").read_bytes())
        cond={g['achieve_condition_i_d'] for m in cfg['expression']['datas'] for g in m['expression_group_info'] if g.get('is_study') and g['action_i_d']==clip}
        manuals=[r['param'][0] for r in json.loads((legacy/'resources/data/Achieve.json').read_bytes())['achieve']['datas'] if r.get('i_d') in cond]
        query(f"UPDATE of_native_players SET full_teaching=false WHERE uid={student}")
        query(f"DELETE FROM of_native_econ_achievements WHERE uid={student} AND achievement IN ({','.join(map(str,cond))})")
        for item in manuals:seed(student,item,0)
        assert rpc(b,"SendAction",action_id=clip).status==1331
        assert rpc(a,"SendAction",action_id=clip).status==1
        assert notices(b,"SendActionStudyNotice")[0].action_id==clip
        assert rpc(b,"ActionStudy",5607,action_id=clip,player_id=owner).status==1
        expires=int(query(f"SELECT expires FROM of_native_studied_actions WHERE uid={student} AND clip={clip}")[0]);assert rpc(b,"ActionStudy",5607,action_id=clip,player_id=owner).status==1
        assert rpc(b,"ActionStudy",action_id=clip,player_id=owner).status==570
        assert rpc(b,"SendAction",action_id=clip).status==1 and notices(a,"SendActionNotice")[-1].is_study
        b.close();again,_=connect(False,"student");b=again.stream
        restored=next_msg(b,MsgId.AchieveActionUnLockNotice,pb.AchieveActionUnLockNotice);assert restored.study_action[clip]==expires
        query(f"UPDATE of_native_studied_actions SET expires=1 WHERE uid={student} AND clip={clip}");assert rpc(b,"SendAction",action_id=clip).status==1331
    print("PASS 12 retail plaza routes across 3 TLS clients and PG: room isolation, voice, music join time, furniture ownership, pose, teaching expiry/relogin, campfire debit/removal, high-five, dice and invitation replay")
