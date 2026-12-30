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
    from local_game_wire import encode, receive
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

        # Season 1008, dungeon 940101. A team can score without killing the boss.
        relay_season = next(v for v in cfg["boss_rush_season"]["datas"] if v["i_d"] == 1008)
        relay_season.update(start_time=date(-4), end_time=date(1), show_rank_time=date(-4))
        max_hp, threshold = 25_000_000, 1_350_000
        goals = range(18100171, 18100178)
        first_hit, both_hits = (516,), (516, threshold - 516)

        def relay(sock, name, code=1, **kw):
            return req(sock, "BossRush" + name, code, season_id=1008, **kw)

        def report(damage, remaining, *, trigger=2001, monster_id=1015):
            return pb.BossRushLeaveStageReq(season_id=1008, win=False, total_damage_hp=damage,
                battle_info={"stage_index": 0, "trigger_id": trigger,
                             "monsters": [{"monster_id": monster_id, "remain_hp": remaining}]})

        def leave(sock, request, best, improved=False):
            # The ordinary RPC helper discards the achievement notices preceding 2710.
            packet, progress = next(seq), []
            sock.sendall(encode(2709, request.SerializeToString(), packet))
            for _ in range(256):
                head, raw = receive(sock)
                if head.msg_id == 1720:
                    notice = pb.AchieveNotice.FromString(raw)
                    assert notice.status == 1, notice
                    progress.extend((v.achieve_id, v.count) for v in notice.achieves if v.achieve_id in goals)
                if head.msg_id == 2710 and head.packet_id == packet:
                    rsp = pb.BossRushLeaveStageRsp.FromString(raw)
                    assert (rsp.status, rsp.stage_best_score, rsp.best_total_score) == (1, best, best), rsp
                    assert sorted(progress) == ([(g, best) for g in goals] if improved else []), progress
                    return rsp
            raise AssertionError("Missing BossRushLeaveStageRsp")

        def teams(row):
            return [(list(t.characters), t.total_damage_hp) for t in row.teams]

        def check_board(viewer, record, owner=None, actors=(101001, 101002)):
            owner = runner_id if owner is None else owner
            board = relay(viewer, "FriendRank").rank_info
            assert [(r.rank_info.player_id, r.rank_info.score) for r in board] == [(owner, sum(record))], board
            details = req(viewer, "BossRushFriendDetail", player_id=owner).details
            history, = [d for d in details if d.season_id == 1008]
            assert history.score == history.stage[0].best_score == sum(record) and not history.stage[0].is_passed, history
            assert teams(history.stage[0]) == [([actors[i]], hit) for i, hit in enumerate(record)], history

        def check_relay(sock, current, record, owner=None, actors=(101001, 101002)):
            owner = runner_id if owner is None else owner
            info = relay(sock, "Info").info
            row = info.stage_infos[0]
            assert info.season_id == 1008 and not row.is_passed, info
            assert info.best_total_score == row.best_score == sum(record), info
            assert info.current_stage_index == (0 if current else -1) and bool(info.challenge_end_time) == bool(current), info
            assert row.total_score == row.total_damage_hp == sum(current), row
            assert teams(row) == [([actors[i]], hit) for i, hit in enumerate(current)], row
            assert tuple(info.used_characters) == actors[:len(current)], info
            progress = sql(f"SELECT count FROM of_native_econ_achievements WHERE uid={owner} "
                           f"AND achievement BETWEEN {goals[0]} AND {goals[-1]} ORDER BY achievement")
            assert progress == [str(sum(record))] * len(goals), progress
            check_board(sock, record, owner, actors)
            return info.challenge_end_time

        # Stock PC enters the dungeon between 2705 and 2707 and addresses the
        # single boss as trigger 1, slot 0. Protobuf omits that zero on the wire.
        pc_actors = (301002, 301003)
        def pc_team(sock, hits, *, dead):
            actor = pc_actors[len(hits) - 1]
            snap = relay(sock, "EnterStage", characters=[actor]).battle_info
            assert snap.stage_index == 0, snap
            if len(hits) > 1:
                assert snap.trigger_id == 1, snap
                assert [(m.monster_id, m.remain_hp) for m in snap.monsters] == [(0, max_hp - sum(hits[:-1]))], snap
            entry = req(sock, "DungeonEnter", dungeon_id=940101, char1=actor)
            assert (entry.dungeon_data.dungeon_id, entry.team.char1.char_id) == (940101, actor), entry
            assert relay(sock, "StartBattle").stage_index == 0
            if dead:
                req(sock, "CharacterDead", character_id=actor)
            request = report(hits[-1], max_hp - sum(hits), trigger=1, monster_id=0)
            result = leave(sock, request, sum(hits), improved=True)
            # The retail result page reads 2702 before leaving the dungeon.
            assert relay(sock, "Info").info.best_total_score == sum(hits)
            def life_rows():
                return (
                    sql(f"SELECT scope,visit,actor FROM of_native_downed WHERE uid={uid} ORDER BY 1,2,3"),
                    sql(f"SELECT did,visit,used FROM of_native_revivals WHERE uid={uid} ORDER BY did"),
                )
            assert sql(f"SELECT count(*) FROM of_native_downed WHERE uid={uid} AND scope=940101 "
                       f"AND visit={entry.dungeon_data.enter_times} AND actor={actor}") == [str(int(dead))]
            req(sock, "DungeonExit", is_force_exit=not dead)
            before = life_rows()
            if dead:
                packet = next(seq)
                for _ in range(2):
                    assert call(sock, "CharacterRevive", packet, character_id=actor).status == 1
                # Another party member's id is not a cleanup token.
                req(sock, "CharacterRevive", 3, character_id=pc_actors[1])
            # Fresh packet after consumption, or an early exit with no death.
            req(sock, "CharacterRevive", 3, character_id=actor)
            assert life_rows() == before
            assert leave(sock, request, sum(hits)) == result
            return check_relay(sock, hits, hits, uid, pc_actors)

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
            assert partial.stage_best_score == partial.best_total_score == 120000, partial
            next_team = party(player, 101002).battle_info
            assert next_team.monsters[0].remain_hp == hp[0] - 120000
            boss(player, "StartBattle")
            boss(player, "LeaveStage", 3, win=True, battle_info={"stage_index": 1})
            live = boss(player, "Info").info
            assert live.current_stage_index == 0 and not live.stage_infos[0].is_passed
            assert live.best_total_score == live.stage_infos[0].best_score == 120000
            assert live.stage_infos[0].total_score == 120000
            # Killing blow is one point short in the damage counter. The win must close the relay.
            next_team.monsters[0].remain_hp = 0
            victory(player, 0, total_damage_hp=hp[0]-120001, battle_info=next_team)
            boss(player, "StartChallenge", 310, stage_index=1)
            assert stock(pid, 131) == available - 1

            runner, runner_id, _ = character(3, True)
            stack.enter_context(runner)
            req(runner, "ChangeSceneChannel", scene_id=9999, channel_label=1)
            req(b, "FriendAdd", player_id=runner_id)
            req(runner, "FriendHandle", player_id=friend, is_agree=True)
            relay(runner, "Info")
            initial = stock(runner_id, 131)
            relay(runner, "StartChallenge", stage_index=0)
            relay(runner, "EnterStage", characters=[101001])
            relay(runner, "StartBattle")
            first_report = report(516, max_hp - 516)
            receipt = leave(runner, first_report, 516, improved=True)
            check_board(b, first_hit)  # Visible to friends before the runner reopens 2702.
            deadline = check_relay(runner, first_hit, first_hit)
            assert leave(runner, first_report, 516) == receipt
            relay(runner, "QuestReward", 2, achieve_id=goals[0])
            relay(runner, "StartChallenge", 470, stage_index=1)
            assert stock(runner_id, 131) == initial - 1

        # Recreate an older active save with known damage, no published best and a zero-score
        # receipt. Retain its real request signature, checkpoint, deadline and team data.
        key = f"uid={runner_id} AND season=1008"
        raw, = sql(f"SELECT encode(info,'hex') FROM of_native_boss_runs WHERE {key} AND best=516")
        old = pb.BossRushInfo.FromString(bytes.fromhex(raw))
        old.best_total_score = old.stage_infos[0].best_score = 0
        empty = pb.BossRushLeaveStageRsp(status=1).SerializeToString().hex()
        sql(f"UPDATE of_native_boss_runs SET best=0,info=decode('{old.SerializeToString().hex()}','hex'),"
            f"receipt=substring(receipt from 1 for 32)||decode('{empty}','hex') WHERE {key}")
        sql(f"DELETE FROM of_native_boss_best WHERE {key}")
        sql(f"DELETE FROM of_native_econ_achievements WHERE uid={runner_id} AND achievement BETWEEN {goals[0]} AND {goals[-1]}")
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
            # Calendar availability alone does not waive the prior Boss Rush clear.
            req(b, "ChangeSceneChannel", scene_id=9999, channel_label=1)
            settled(b, 0)
            boss(b, "StartChallenge", 302, stage_index=1)
            settled(b, 0)
            for trigger, enemy in ((2002, monster), (2001, monster+1)):
                boss(b, "StartChallenge", stage_index=0)
                party(b, 101001)
                boss(b, "StartBattle")
                boss(b, "LeaveStage", battle_info={"trigger_id": trigger,
                    "monsters": [{"monster_id": enemy, "remain_hp": hp[0]-516}]})
                assert boss(b, "Info").info.stage_infos[0].total_score == 0
                boss(b, "TerminateChallenge")
                settled(b, 0)

            runner, same, _ = character(3, False)
            stack.enter_context(runner)
            assert same == runner_id
            assert check_relay(runner, first_hit, first_hit) == deadline
            assert leave(runner, first_report, 516) == receipt
            relay(runner, "EnterStage", 1727, characters=[101001])
            snap = relay(runner, "EnterStage", characters=[101002]).battle_info
            assert snap.stage_index == 0 and snap.trigger_id == 2001, snap
            assert [(m.monster_id, m.remain_hp) for m in snap.monsters] == [(1015, max_hp - 516)], snap
            relay(runner, "StartBattle")
            second_report = report(threshold - 516, max_hp - threshold)
            second_receipt = leave(runner, second_report, threshold, improved=True)
            assert check_relay(runner, both_hits, both_hits) == deadline
            check_board(b, both_hits)
            assert relay(runner, "QuestReward", achieve_id=goals[0]).rewards
            relay(runner, "QuestReward", 207, achieve_id=goals[0])
            assert stock(runner_id, 131) == initial - 1
            print("PASS Boss Rush win settlement, team history, replay, restart and all three difficulty scores")
            req(a,"ChangeSceneChannel",scene_id=1,channel_label=1)
            assert req(a,"ChallengeFriendRank").self_challenge.challenge_infos[0].use_time==30000
            sql(f"INSERT INTO of_native_action_challenge VALUES({uid},319,extract(epoch FROM now())::bigint+300,0)")
        # Keep 1001 for the mail regression and make 1008 the only active season.
        season.update(end_time=date(-1))
        cfg["boss_rush_season"]["datas"] = [season, relay_season]
        schedule.write_text(json.dumps(cfg,ensure_ascii=False),encoding="utf-8")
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

            runner, same, _ = character(3, False)
            stack.enter_context(runner)
            assert same == runner_id
            assert check_relay(runner, both_hits, both_hits) == deadline
            assert leave(runner, second_report, threshold) == second_receipt
            relay(runner, "QuestReward", 207, achieve_id=goals[0])
            relay(runner, "TerminateChallenge")
            relay(runner, "TerminateChallenge")
            assert leave(runner, second_report, threshold) == second_receipt
            check_relay(runner, (), both_hits)
            # Only a fresh positive remainder can fill in missing first-team damage.
            # Neither a worse run nor protobuf's default zero HP can replace the record.
            for remaining, inferred in ((max_hp - 77, 77), (0, 0)):
                relay(runner, "StartChallenge", stage_index=0)
                relay(runner, "EnterStage", characters=[101001])
                relay(runner, "StartBattle")
                leave(runner, report(0, remaining), threshold)
                check_relay(runner, (inferred,), both_hits)
                relay(runner, "TerminateChallenge")
                check_relay(runner, (), both_hits)
            assert stock(runner_id, 131) == initial - 3
            print("PASS season 1008 live damage, friends, achievements, legacy receipt repair and relay preservation")

            req(a, "ChangeSceneChannel", scene_id=9999, channel_label=1)
            active = req(a, "BossRushInfo", season_id=0).info
            assert (active.season_id, active.current_stage_index, active.best_total_score) == (1008, -1, 0), active
            pc_tickets = stock(uid, 131)
            relay(a, "StartChallenge", stage_index=0)
            pc_deadline = pc_team(a, (40,), dead=True)

        with serving(res), ExitStack() as stack:
            a, same, _ = character(0, False)
            stack.enter_context(a)
            assert same == uid
            req(a, "CharacterRevive", 3, character_id=pc_actors[0])  # No token after reconnect.
            assert check_relay(a, (40,), (40,), uid, pc_actors) == pc_deadline
            relay(a, "EnterStage", 1727, characters=[pc_actors[0]])
            assert pc_team(a, (40, 17), dead=False) == pc_deadline
            assert stock(uid, 131) == pc_tickets - 1
            # Stock PC reads the settled record from 2702 without opening 2713.
            relay(a, "TerminateChallenge")
            key = f"uid={uid} AND season=1008"
            def stored_run():
                return sql(f"SELECT encode(info,'hex'),phase,battle,best,potential,ends,"
                           f"encode(checkpoint,'hex'),encode(receipt,'hex') FROM of_native_boss_runs WHERE {key}")
            original = stored_run()
            raw, = sql(f"SELECT encode(info,'hex') FROM of_native_boss_runs WHERE {key}")
            saved = pb.BossRushInfo.FromString(bytes.fromhex(raw))
            assert saved.best_total_score == 57 and not saved.stage_infos[0].teams, saved
            for requested in (1008, 0):
                view = req(a, "BossRushInfo", season_id=requested).info
                assert view.season_id == 1008 and view.current_stage_index == -1, view
                assert not view.challenge_end_time and not view.used_characters, view
                stage = view.stage_infos[0]
                assert stage.best_score == view.best_total_score == 57, view
                assert not (stage.total_score or stage.total_damage_hp or stage.total_consume_time), stage
                assert teams(stage) == [([301002], 40), ([301003], 17)], stage
                assert all(not s.teams for s in view.stage_infos[1:]), view
            assert stored_run() == original

            # A mismatched archive must not contaminate the view or stored run.
            record_key = key + " AND stage=0"
            record, = sql(f"SELECT encode(data,'hex') FROM of_native_boss_best WHERE {record_key}")
            bad = pb.BossRushStageInfo.FromString(bytes.fromhex(record))
            bad.teams[0].total_damage_hp += 1
            try:
                sql(f"UPDATE of_native_boss_best SET data=decode('{bad.SerializeToString().hex()}','hex') WHERE {record_key}")
                rejected = relay(a, "Info").info
                assert rejected.best_total_score == 57 and not rejected.stage_infos[0].teams, rejected
            finally:
                sql(f"UPDATE of_native_boss_best SET data=decode('{record}','hex') WHERE {record_key}")
            assert stored_run() == original

            # Historical heroes may be picked again and must not appear as the active team.
            assert not relay(a, "StartChallenge", stage_index=0).stage_info.teams
            opened = relay(a, "Info").info
            assert opened.current_stage_index == 0 and not opened.stage_infos[0].teams and not opened.used_characters
            relay(a, "EnterStage", characters=[301002])
            live = relay(a, "Info").info
            assert teams(live.stage_infos[0]) == [([301002], 0)] and list(live.used_characters) == [301002], live
            relay(a, "TerminateChallenge")
            print("PASS stock PC 2702 settled team record, corrupt archive isolation and fresh lineup")

            # A 2703/2705 authorization is needed, not regular dungeon 1339.
            # Day-gated difficulties must work even with zero normal clears.
            caps = (25_000_000, 50_000_000, 400_000_000)
            for i, cap in enumerate(caps):
                did = 940101 + i
                if i < 2:
                    before = stock(uid, 131)
                    relay(a, "StartChallenge", 302, stage_index=i + 1)
                    assert stock(uid, 131) == before
                    assert relay(a, "Info").info.current_stage_index == -1
                req(a, "DungeonEnter", 302, dungeon_id=did, char1=301002)
                relay(a, "StartChallenge", stage_index=i)
                req(a, "DungeonEnter", 302, dungeon_id=did, char1=301002)
                roster = [301002, 301003] if i == 1 else [301002]
                relay(a, "EnterStage", characters=roster)
                req(a, "DungeonEnter", 302, dungeon_id=did, char1=301003)
                req(a, "DungeonEnter", 302, dungeon_id=940101 + ((i + 1) % 3), char1=301002)
                entry = req(a, "DungeonEnter", dungeon_id=did, char1=301002,
                            char2=301003 if i == 1 else 0)
                assert entry.dungeon_data.dungeon_id == did
                assert relay(a, "StartBattle").stage_index == i
                result = relay(a, "LeaveStage", total_damage_hp=cap, win=True, battle_info={
                    "stage_index": i, "trigger_id": 1,
                    "monsters": [{"monster_id": 0, "remain_hp": 0}]})
                assert (result.stage_best_score, result.best_total_score) == (cap, sum(caps[:i + 1]))
                req(a, "DungeonExit", is_force_exit=False)
                done = relay(a, "Info").info
                assert done.current_stage_index == -1 and not done.used_characters
                assert [s.is_passed for s in done.stage_infos] == [j <= i for j in range(3)]
                assert [s.best_score for s in done.stage_infos[:i + 1]] == list(caps[:i + 1])
                assert [list(s.teams[0].characters) for s in done.stage_infos[:i + 1]] == [
                    [301002, 301003] if j == 1 else [301002] for j in range(i + 1)]
                req(a, "DungeonEnter", 302, dungeon_id=did, char1=301002)
            print("PASS S8 all three live dungeon entries without 1339, per-team authorization and bests")
            print("PASS stock PC Boss Rush slot zero, dungeon death, restart, relay HP and early exit")
    print("PASS timed field challenges, Boss Rush reconnect, exact settlement replay, room-scoped bests, private friend details, reward and season mail deduplication, GM action-code renewal")
