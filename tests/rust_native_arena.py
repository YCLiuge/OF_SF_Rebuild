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
        courses = stage["boss_rush_stage_group_info"]
        first = courses[0]
        hp = [c["max_h_p"] for c in courses]
        dungeons = json.loads((res / "data/Dungeon.json").read_bytes())["dungeon"]["datas"]
        monster, = next(v for v in dungeons if v["i_d"] == first["dungeon_i_d"])["monster_i_ds"]
        cn=datetime.now(timezone(timedelta(hours=8)))
        date=lambda delta:(cn+timedelta(days=delta)).strftime("%Y-%m-%d %H:%M:%S")
        def settled(sock, count):
            info = boss(sock, "Info").info
            assert info.current_stage_index == -1 and not info.challenge_end_time and not info.used_characters, info
            assert len(info.stage_infos) == len(hp) and info.best_total_score == sum(hp[:count]), info
            for i, row in enumerate(info.stage_infos):
                assert (row.stage_index, row.is_passed, row.best_score) == (i, i < count, hp[i] if i < count else 0), row
                assert not row.total_damage_hp and not row.total_score and not row.teams, row

        def victory(sock, index, **report):
            reply = boss(sock, "LeaveStage", win=True, **report)
            assert (reply.stage_best_score, reply.best_total_score) == (hp[index], sum(hp[:index+1])), reply
            assert boss(sock, "LeaveStage", win=True, **report) == reply
            settled(sock, index + 1)

        # Start on day one, then advance only this disposable schedule on restart.
        season.update(start_time=date(0),end_time=date(1),show_rank_time=date(0))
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

            player, pid, _ = character(2, True)
            stack.enter_context(player)
            req(player, "ChangeSceneChannel", scene_id=9999, channel_label=1)
            settled(player, 0)
            available = stock(pid, 131)
            boss(player, "StartChallenge", stage_index=0)
            # A snapshot-only roster must not gain an unowned starter from the template.
            assert sql(f"SELECT main_snapshot IS NULL FROM of_native_players WHERE uid={pid}") == ["t"]
            saved = pb.PlayerMainDataRsp(characters=[pb.Character(character_id=101001, level=17)])
            sql(f"UPDATE of_native_players SET main_snapshot=decode('{saved.SerializeToString().hex()}','hex') WHERE uid={pid}")
            try:
                party(player, 101003, code=3)
                party(player, 101001)
            finally:
                sql(f"UPDATE of_native_players SET main_snapshot=NULL WHERE uid={pid}")
            boss(player, "StartBattle")
            partial = boss(player, "LeaveStage", total_damage_hp=120000)
            assert partial.stage_best_score == partial.best_total_score == 0
            next_team = party(player, 101002).battle_info
            assert next_team.monsters[0].remain_hp == hp[0] - 120000
            boss(player, "StartBattle")
            boss(player, "LeaveStage", 3, win=True, battle_info={"stage_index": 1})
            live = boss(player, "Info").info
            assert live.current_stage_index == 0 and not live.best_total_score and not live.stage_infos[0].is_passed
            assert live.stage_infos[0].total_score == 120000
            # Killing blow is one point short in the damage counter. The win must close the relay.
            next_team.monsters[0].remain_hp = 0
            victory(player, 0, total_damage_hp=hp[0]-120001, battle_info=next_team)
            boss(player, "StartChallenge", 310, stage_index=1)
            assert stock(pid, 131) == available - 1

        season.update(start_time=date(-3), show_rank_time=date(-3))
        schedule.write_text(json.dumps(cfg,ensure_ascii=False),encoding="utf-8")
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

            player, same, _ = character(2, False)
            stack.enter_context(player)
            assert same == pid
            settled(player, 1)
            boss(player, "LeaveStage", 471, win=True)
            boss(player, "StartChallenge", stage_index=1)
            boss(player, "StartChallenge", 470, stage_index=2)
            assert party(player, 101001).battle_info.stage_index == 1
            boss(player, "StartBattle")
            victory(player, 1)  # Minimal win-only payload.
            boss(player, "StartChallenge", stage_index=2)
            party(player, 101001)
            boss(player, "StartBattle")
            victory(player, 2, total_damage_hp=hp[2], battle_info={
                "stage_index": 2, "trigger_id": 2001, "monsters": [{"monster_id": monster, "remain_hp": 0}]})
            assert stock(pid, 131) == available - 3
            history = next(d for d in req(player, "BossRushFriendDetail").details if d.season_id == sid)
            assert history.score == sum(hp) and [s.best_score for s in history.stage] == hp
            assert [team.total_damage_hp for team in history.stage[0].teams] == [120000, hp[0]-120000]
            # On its opening day a player with zero points can also select hard mode.
            req(b, "ChangeSceneChannel", scene_id=9999, channel_label=1)
            settled(b, 0)
            assert boss(b, "StartChallenge", stage_index=1).stage_info.stage_index == 1
            boss(b, "TerminateChallenge")
            settled(b, 0)
            print("PASS Boss Rush win settlement, team history, replay, restart and all three difficulty scores")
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
