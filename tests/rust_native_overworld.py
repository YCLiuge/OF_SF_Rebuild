"""Real client packets drive character-private overworld events and treasure recovery."""
from contextlib import ExitStack
from itertools import count


def verify(character,sql,serving):
    from test_game_realm import pb,MsgId,next_msg
    from test_native_gacha import call
    seq=count(21000)
    def ask(c,name,status=1,**args):
        rsp=call(c,name,next(seq),**args);assert rsp.status==status,(name,status,rsp)
        return rsp
    def travel(c,s,ch=1):
        ask(c,"ChangeSceneChannel",scene_id=s,channel_label=ch)
        return next_msg(c,MsgId.SceneDataNotice,pb.SceneDataNotice).data
    def puzzle(c,state,win=False,status=1):
        return ask(c,"RiddleStateUpdate",status,riddle_id=100001,battle_state=state,is_win=win)
    def enc(c,state,status=1):
        return ask(c,"BattleEncounterStateUpdate",status,encounter_id=1073,battle_state=state)
    def box(c,i,status=1):return ask(c,"TreasureBoxOpen",status,box_type=1,treasure_box_index=i)
    with serving(),ExitStack() as stack:
        a,uid,first_main=character(0,True);stack.enter_context(a);b,bid,_=character(1,True);stack.enter_context(b)
        travel(a,100)
        ask(a,"CollectVoiceRegion",voice_id=101);ask(a,"CollectVoiceRegion",voice_id=101)
        assert 101 in travel(a,100).region_voices and 101 not in travel(a,100,2).region_voices
        travel(a,1);travel(b,1)
        ask(a,"CollectVoiceRegion",3,voice_id=101)
        def flag(phase,code=1):return ask(a,"FlagBattleStateUpdate",code,battle_id=110020,mission_type=0,battle_state=phase)
        flag(pb.Finish,3);flag(pb.Start);f=flag(pb.Finish);assert f.battle_data.finish_times==1
        flag(pb.Start);flag(pb.Fail);assert not travel(b,1).flags
        assert next(r for r in travel(a,1).flags if r.battle_id==110020).finish_times==1
        puzzle(a,pb.Finish,True,3);puzzle(a,pb.Start);puzzle(a,pb.Reset)
        first=puzzle(a,pb.Finish,True);idx=first.dynamic_treasure_box_base_info.index
        assert first.dynamic_treasure_box_base_info.box_id==2001 and puzzle(a,pb.Finish,True)==first
        assert len(box(a,idx).items)>0;box(b,idx,841)
        travel(a,2);travel(a,1)
        letters=[pb.MailBriefData.FromString(bytes.fromhex(raw)) for raw in sql(f"SELECT encode(payload,'hex') FROM of_native_econ_mail WHERE uid={uid}")]
        assert len([m for m in letters if m.model_id==3 and m.items])==1
        info=ask(a,"BattleEncounterInfo",encounter_ids=[1073,1073])
        assert len(info.encounters)==1 and info.encounters[0].box_id==300000
        member=first_main.team.char1
        prior=pb.Character.FromString(next(v for v in first_main.characters if v.character_id==member).SerializeToString())
        prior.level=1;prior.max_level=20;prior.exp=0
        sql(f"INSERT INTO of_native_econ_characters VALUES({uid},{member},decode('{prior.SerializeToString().hex()}','hex')) ON CONFLICT(uid,character_id) DO UPDATE SET payload=excluded.payload")
        enc(a,pb.Finish,3);enc(a,pb.Start);won=enc(a,pb.Finish)
        gained=pb.Character.FromString(bytes.fromhex(sql(f"SELECT encode(payload,'hex') FROM of_native_econ_characters WHERE uid={uid} AND character_id={member}")[0]))
        assert (gained.level,gained.exp)==(1,137),(gained.level,gained.exp)
        eid=won.dynamic_treasure_box_base_info.index
        assert eid>idx and won.dynamic_treasure_box_base_info.box_id==300000
        enc(a,pb.Start,3)
        assert len(box(a,eid).items)>=2
        travel(a,1,2);box(a,eid,3);travel(a,1)
    with serving(),ExitStack() as stack:
        a,_,_=character(0,False);stack.enter_context(a);b,_,_=character(1,False);stack.enter_context(b)
        snapshot=travel(a,1);travel(b,1)
        assert any(f.battle_id==110020 for f in snapshot.flags)
        assert any(r.riddle_id==100001 and r.is_win for r in snapshot.riddles)
        assert any(e.battle_id==1073 for e in snapshot.encounter_data)
        box(b,eid,841)
        original=box(a,eid).items;take=call(a,"TreasureBoxPickup",7733,box_type=1,box_index=eid,pick_index=1)
        assert take.status==1 and len(take.items)==1
        assert call(a,"TreasureBoxPickup",7733,box_type=1,box_index=eid,pick_index=1)==take
        assert len(ask(a,"TreasureBoxPickup",box_type=1,box_index=eid,pick_index=-1).items)==len(original)-1
    print("PASS native overworld flag wins, original voice scope, riddle recovery mail, encounter XP, chest owner/channel, persisted rolls, partial pickup and restart")
