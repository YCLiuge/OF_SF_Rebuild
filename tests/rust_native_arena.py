"""Drive national Boss Rush, its season mail and field challenges across real process restarts."""
from contextlib import ExitStack
from datetime import datetime,timedelta,timezone
from pathlib import Path
from tempfile import TemporaryDirectory
import json
import os
import shutil
from itertools import count


def verify(character,sql,legacy,serving):
    from archive_retirement import ROOT
    from test_game_realm import pb
    from test_native_gacha import call
    seq=count(100)
    def req(sock,name,code=1,**kw):
        rsp=call(sock,name,next(seq),**kw)
        assert rsp.status==code,(name,code,rsp)
        return rsp
    sid=1001
    def boss(sock,name,code=1,**kw):return req(sock,"BossRush"+name,code,season_id=sid,**kw)
    def party(sock,*chars,code=1):return boss(sock,"EnterStage",code,characters=chars)
    def attempt(sock,state,ms=0,code=1,point=100001):return req(sock,"ChallengeStateUpdate",code,challenge_id=point,battle_state=state,use_time=ms)
    def stock(uid,num):
        raw=sql(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory WHERE uid={uid} AND instance=false AND item_key={num}")
        return pb.ItemDetail.FromString(bytes.fromhex(raw[0])).main_item.base_item.num if raw else 0
    (ROOT/".local").mkdir(exist_ok=True)
    with TemporaryDirectory(dir=ROOT/".local") as temp:
        res=Path(temp)/"resources"
        def link(source,target):
            try:os.link(source,target)
            except OSError:shutil.copyfile(source,target)
        shutil.copytree(legacy/"resources",res,copy_function=link)
        schedule=res/"data/BossRush.json";cfg=json.loads(schedule.read_bytes());schedule.unlink()
        season=next(v for v in cfg["boss_rush_season"]["datas"] if v["i_d"]==sid)
        stage = next(v for v in cfg["boss_rush_stage"]["datas"] if v["i_d"] == season["season_stage"])
        first = stage["boss_rush_stage_group_info"][0]
        dungeons = json.loads((res / "data/Dungeon.json").read_bytes())["dungeon"]["datas"]
        monster, = next(v for v in dungeons if v["i_d"] == first["dungeon_i_d"])["monster_i_ds"]
        cn=datetime.now(timezone(timedelta(hours=8)))
        date=lambda delta:(cn+timedelta(days=delta)).strftime("%Y-%m-%d %H:%M:%S")
        season.update(start_time=date(-3),end_time=date(1),show_rank_time=date(-3))
        schedule.write_text(json.dumps(cfg,ensure_ascii=False),encoding="utf-8")
        with serving(res),ExitStack() as stack:
            a,uid,_=character(0,True);stack.enter_context(a);b,friend,_=character(1,True);stack.enter_context(b)
            from rust_native_sweeps import verify as sweeps
            sweeps(a,uid,req,sql,legacy)
            req(a,"ChangeSceneChannel",scene_id=1,channel_label=1)
            req(b,"ChangeSceneChannel",scene_id=1,channel_label=1)
            attempt(a,1,5000,471);attempt(a,0,point=23456789,code=12);attempt(a,0);attempt(a,0,point=100002,code=1711)
            attempt(a,2);attempt(a,0);attempt(b,1,5000,471);attempt(a,1,0,3)
            assert attempt(a,1,30000).challenge_data.star==3
            attempt(a,0);attempt(a,1,48000)
            assert req(a,"ChallengeFriendRank").self_challenge.challenge_infos[0].use_time==30000
            req(a,"ChangeSceneChannel",scene_id=9999,channel_label=1)
            boss(a,"Info");tickets=stock(uid,131);assert tickets>=3,tickets
            boss(a,"StartBattle",471);boss(a,"QuestReward",2,achieve_id=18100101)
            sql(f"UPDATE of_native_players SET level=99 WHERE uid IN({uid},{friend})")
            boss(a,"StartChallenge",stage_index=0);boss(a,"StartChallenge",stage_index=0)
            assert stock(uid,131)==tickets-1
            party(a,99999,code=3);party(a,101001,101001,code=3);party(a,101001)
            start=boss(a,"StartBattle");assert boss(a,"StartBattle")==start
            boss(a,"LeaveStage",3,battle_info={"stage_index":8})
            req(b,"BossRushFriendDetail",780,player_id=uid)
        with serving(res),ExitStack() as stack:
            a,_,_=character(0,False);stack.enter_context(a);b,_,_=character(1,False);stack.enter_context(b)
            assert boss(a,"StartBattle")==start
            # A damage-only report and a stale client checkpoint both need a valid handoff.
            clear = boss(a, "LeaveStage", total_damage_hp=120000)
            assert boss(a, "LeaveStage", total_damage_hp=120000) == clear
            party(a,101001,code=1727)
            for actor, damage in ((101002, 120000), (101003, 160000)):
                snap = party(a, actor).battle_info
                assert snap.stage_index == 0 and snap.trigger_id == 2001, snap
                assert [(m.monster_id, m.remain_hp) for m in snap.monsters] == [(monster, first["max_h_p"] - damage)], snap
                boss(a, "StartBattle")
                stale = {"stage_index": 0, "trigger_id": 2001, "monsters": [{"monster_id": monster, "remain_hp": 35}]}
                boss(a, "LeaveStage", total_damage_hp=40000 if actor == 101002 else 0, battle_info=stale)
            stage_info = boss(a,"Info").info.stage_infos[0]
            assert stage_info.total_damage_hp == 160000 and stock(uid,131) == tickets-1
            assert [t.total_damage_hp for t in stage_info.teams] == [120000, 40000, 0]
            assert stage_info.teams[-1].total_consume_time >= 1
            boss(a,"TerminateChallenge");boss(a,"TerminateChallenge")
            assert boss(a,"FriendRank").rank_info[0].rank_info.score==160000
            assert req(a,"BossRushFriendDetail").details[0].stage[0].teams[0].characters[0]==101001
            reward=boss(a,"QuestReward",achieve_id=18100101);assert reward.rewards
            boss(a,"QuestReward",207,achieve_id=18100101)
            req(a,"ChangeSceneChannel",scene_id=1,channel_label=1)
            assert req(a,"ChallengeFriendRank").self_challenge.challenge_infos[0].use_time==30000
            sql(f"INSERT INTO of_native_action_challenge VALUES({uid},319,extract(epoch FROM now())::bigint+300,0)")
        season.update(end_time=date(-1));schedule.write_text(json.dumps(cfg,ensure_ascii=False),encoding="utf-8")
        with serving(res),ExitStack() as stack:
            a,_,_=character(0,False);stack.enter_context(a)
            req(a,"PlayerPing");boss(a,"Info",1660)
            for _ in range(5):req(a,"UnfreezePlayerAction",1660,verification_code=0)
            code=int(sql(f"SELECT code FROM of_native_action_challenge WHERE uid={uid}")[0]);assert code!=319
            req(a,"UnfreezePlayerAction",verification_code=code)
            ended = boss(a,"Info").info
            assert ended.end_time == int((cn - timedelta(days=1)).timestamp()) * 1000
            before = stock(uid,131)
            boss(a,"StartChallenge",310,stage_index=0)
            assert stock(uid,131) == before
            boss(a,"Info")
            letters=[pb.MailBriefData.FromString(bytes.fromhex(x)) for x in sql(f"SELECT encode(payload,'hex') FROM of_native_econ_mail WHERE uid={uid}")]
            prize=[m for m in letters if m.model_id==25];assert len(prize)==1 and prize[0].items
            assert sql(f"SELECT count(*) FROM of_native_boss_claims WHERE uid={uid} AND system='rank'")==["1"]
    print("PASS timed field challenges, Boss Rush reconnect, exact settlement replay, room-scoped bests, private friend details, reward and season mail deduplication, GM action-code renewal")
