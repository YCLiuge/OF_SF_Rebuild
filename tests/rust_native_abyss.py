"""Abyss, revival and history assertions driven through the normal native game connection."""
import json


def exercise(a,other,uid,call,sql,legacy,notices):
    from local_game_wire import encode
    from test_game_realm import pb, MsgId

    sid,did,goal=9000001,99030001,17010001
    three_stars, six_stars, fifteen_stars = 17020001, 17020002, 17020005
    realm=lambda *a,**k:call(other,*a,**k)
    ask=lambda *v,**k:call(a,*v,**k)
    def progress(since):
        return {achievement.achieve_id: achievement.count
                for notice in notices[since:] for achievement in notice.achieves}

    info=ask("AbyssInfo")
    assert info.abyss_info.player_id==uid and sid in info.abyss_info.season_info
    ask("DungeonOperate",305)
    ask("AbyssQuestReward",308,season_id=sid,condition_id=goal)
    ask("AbyssQuestReward",308,season_id=sid,condition_id=three_stars)
    ask("AbyssTeamUpdate",3,dungeon_id=did,abyss_team={"char1":99999})
    ask("AbyssTeamUpdate",3,dungeon_id=did,team_index=1,abyss_team={"char1":101001})
    ask("AbyssTeamUpdate",dungeon_id=did,abyss_team={"char1":101001})
    planned=ask("AbyssInfo").abyss_info.season_info[sid].dungeon_info[did]
    assert not planned.finish_time and planned.abyss_teams[0].char1==101001
    ask("DungeonEnter",dungeon_id=did,char1=101001)
    ask("DungeonOperate",3,operate_type=1)
    ask("DungeonOperate")
    timed=ask("DungeonOperate",operate_type=1)
    assert 0<timed.consume_time<120000 and timed.star==3
    assert ask("DungeonOperate",operate_type=1)==timed
    assert not ask("AbyssInfo").abyss_info.season_info[sid].dungeon_info[did].finish_time
    start=len(notices)
    ask("DungeonFinish")
    assert progress(start)[three_stars]==3 and progress(start)[six_stars]==3
    start=len(notices)
    ask("DungeonFinish")
    assert three_stars not in progress(start)
    ask("DungeonExit")
    reward=ask("AbyssQuestReward",season_id=sid,condition_id=goal)
    assert reward.rewards
    ask("AbyssQuestReward",207,season_id=sid,condition_id=goal)
    start=len(notices)
    assert ask("AbyssInfo").abyss_info.season_info[sid].dungeon_info[did].finish_time==timed.consume_time
    assert progress(start)[three_stars]==3 and progress(start)[six_stars]==3
    assert ask("AbyssQuestReward",season_id=sid,condition_id=three_stars).rewards
    ask("AbyssQuestReward",207,season_id=sid,condition_id=three_stars)
    assert [r.player_info.player_id for r in ask("AbyssFriendRank",season_id=sid).rank_list]==[uid]
    assert not realm("AbyssFriendRank",season_id=sid).rank_list
    assert not realm("AbyssAllServerRank",season_id=sid).rank_list
    ask("AbyssAllServerRank",3,season_id=12345)
    # A second authored team must own disjoint characters. The half-time response stays stable
    # until the client switches the active team, then the second clock closes the score.
    previous=pb.DungeonData(dungeon_id=99030008,finish_times=1).SerializeToString().hex()
    sql(f"INSERT INTO of_native_dungeons VALUES({uid},99030008,decode('{previous}','hex')) ON CONFLICT(uid,did) DO UPDATE SET data=excluded.data")
    for character_id in (101002, 101003):
        payload=pb.Character(character_id=character_id,level=1,max_level=10).SerializeToString().hex()
        sql(f"INSERT INTO of_native_econ_characters VALUES({uid},{character_id},decode('{payload}','hex')) ON CONFLICT(uid,character_id) DO NOTHING")
    authored={row["ID"]:row["Born"] for row in
              json.loads((legacy/"resources/data/ScenesConfigAsset.json").read_bytes())["Dungeons"]
              if 99030009 <= row["ID"] <= 99030012}
    for double in range(99030009,99030013):
        if double == 99030009:
            # With only the lower team saved, the upper one comes from DungeonEnter.
            ask("AbyssTeamUpdate", dungeon_id=double, team_index=1, abyss_team={"char1": 101001})
            ask("DungeonEnter", dungeon_id=double, char1=101001)
            ask("DungeonOperate", 3)
            ask("DungeonExit")
        else:
            ask("AbyssTeamUpdate",dungeon_id=double,abyss_team={"char1":101001})
            ask("AbyssTeamUpdate",3,dungeon_id=double,team_index=1,abyss_team={"char1":101001})
        ask("AbyssTeamUpdate",dungeon_id=double,team_index=1,abyss_team={"char1":101002,"char2":101003})
        opening=ask("DungeonEnter",dungeon_id=double,char1=101001)
        ask("AbyssTeamSwitch",3)
        ask("DungeonOperate")
        half=ask("DungeonOperate",operate_type=1)
        assert ask("DungeonOperate",operate_type=1)==half and half.star==0
        team=ask("AbyssTeamSwitch").team
        for index,character in enumerate((team.char1,team.char2)):
            assert character.char_id==101002+index
            for field,key in (("pos","Position"),("rot","Rotation")):
                expected=pb.Vector3(**{axis:round(value * 100)
                                      for axis,value in authored[double][index][key].items()})
                assert getattr(character,field)==expected,(double,index,field,character,expected)
        if double==99030010:
            moved=pb.Vector3(x=799,y=899,z=23)
            update=pb.PlayerSceneRecordReq()
            update.data.char_recorder_data_lst.add(char_id=101002,pos=moved)
            a.sendall(encode(MsgId.PlayerSceneRecordReq,update.SerializeToString(),65))
            assert ask("AbyssTeamSwitch").team.char1.pos==moved
        ask("DungeonFinish")
        assert ask("DungeonOperate",operate_type=1).star==3
        if double==99030010:
            # Repeating the same entry preserves the active half and lead pose.
            repeated=ask("DungeonEnter",dungeon_id=double,char1=101001)
            assert repeated.dungeon_data.enter_times==opening.dungeon_data.enter_times
            assert repeated.team.char1.char_id==101002 and repeated.team.char1.pos==moved
            # Explicit restart begins a fresh visit at the authored upper pose.
            restarted=ask("DungeonRepeatEnter",char1=101001)
            assert restarted.dungeon_data.enter_times==opening.dungeon_data.enter_times+1
            assert restarted.team.char1.char_id==101001
            assert restarted.team.char1.pos==opening.team.char1.pos
            assert restarted.team.char1.rot==opening.team.char1.rot
            ask("AbyssTeamSwitch",3)
        ask("DungeonExit")
        score=ask("AbyssInfo").abyss_info.season_info[sid].dungeon_info[double]
        assert [t.char1 for t in score.abyss_teams] == [101001, 101002], score
        assert score.finish_time>=half.consume_time
    imported_team(ask, sql, uid, pb)
    # A second difficulty's record for one floor must never add another three stars.
    ask("DungeonEnter",dungeon_id=did,char1=101001)
    ask("DungeonOperate",bonus_type=1)
    ask("DungeonFinish")
    ask("DungeonOperate",operate_type=1,bonus_type=1)
    ask("DungeonExit")
    start=len(notices)
    assert ask("AbyssInfo").abyss_info.season_info[sid].dungeon_info50[did].finish_time
    assert progress(start)[fifteen_stars]==15 and progress(start)[17020006]==15
    ask("AbyssQuestReward",308,season_id=sid,condition_id=17020006)
    assert ask("AbyssQuestReward",season_id=sid,condition_id=fifteen_stars).rewards
    # Under the original 3-use limit only the first three revivals consume a use this visit.
    training=11101
    ask("DungeonEnter",dungeon_id=training,char1=101001)
    cfg=json.loads((legacy/"resources/data/Dungeon.json").read_bytes())
    stage=next(x for x in cfg["dungeon"]["datas"] if x["i_d"]==training)
    for _ in range(stage.get("respawn_times",0)):
        ask("CharacterDead",character_id=101001);ask("CharacterDead",character_id=101001)
        ask("CharacterRevive",character_id=101001)
    ask("CharacterDead",character_id=101001);ask("CharacterRevive",2,character_id=101001)
    assert ask("DungeonEnter",dungeon_id=training,char1=101001).team.char1.is_dead
    ask("DungeonExit")
    assert not ask("DungeonEnter",dungeon_id=training,char1=101001).team.char1.is_dead
    ask("DungeonExit")
    print("PASS native Abyss timers, star notices and one-time claims, mode deduplication, authored lower-half poses on floors 9–12, private leaderboard and revival limits")
    rotating(a, other, uid, call, sql, legacy, notices, progress)


def imported_team(ask, sql, uid, pb):
    # Imported roles can have a root row without a starter inventory version.
    did = 99030009
    snapshot = pb.PlayerMainDataRsp(characters=[
        pb.Character(character_id=101001, level=1), pb.Character(character_id=101004, level=17)])
    sql(f"CREATE TEMP TABLE abyss_original AS SELECT main_snapshot,version "
        f"FROM of_native_players JOIN of_native_econ_roots USING(uid) WHERE uid={uid}")
    try:
        sql(f"UPDATE of_native_players SET main_snapshot=decode('{snapshot.SerializeToString().hex()}','hex') WHERE uid={uid}")
        sql(f"UPDATE of_native_econ_roots SET version=NULL WHERE uid={uid}")
        second = dict(dungeon_id=did, team_index=1, bonus_type=1)
        ask("AbyssTeamUpdate", 3, **second, abyss_team={"char1": 102004})
        ask("AbyssTeamUpdate", **second, abyss_team={"char1": 101004})
        ask("DungeonEnter", dungeon_id=did, char1=101001)
        ask("DungeonOperate", bonus_type=1)
        ask("DungeonOperate", operate_type=1, bonus_type=1)
        lead = ask("AbyssTeamSwitch", bonus_type=1).team.char1
        assert (lead.char_id, lead.char_lv) == (101004, 17), lead
        ask("DungeonExit")
    finally:
        sql(f"UPDATE of_native_players SET main_snapshot=(SELECT main_snapshot FROM abyss_original) WHERE uid={uid}")
        sql(f"UPDATE of_native_econ_roots SET version=(SELECT version FROM abyss_original) WHERE uid={uid}")


def rotating(player, viewer, uid, call, sql, legacy, notices, progress):
    """Check completion, current run time and best rank through the stock wire."""
    opened = len(notices)
    info = call(player, "AbyssInfo")
    season_id = info.in_progress_season_id
    if not season_id:
        print("SKIP rotating Abyss checks during a gap between configured seasons")
        return

    catalog = json.loads((legacy / "resources/data/Abyss.json").read_bytes())
    season = next(row for row in catalog["abyss_season"]["datas"] if row.get("i_d") == season_id)
    group = next(row for row in catalog["abyss_stage"]["datas"] if row.get("i_d") == season["season_stage"])
    stages = group["abyss_stage_group_info"]
    normal = [stage for stage in stages if not stage.get("is_challenge_dungeon")]
    challenges = [stage for stage in stages if stage.get("is_challenge_dungeon")]
    counts = (17100101, 17100102, 17100103)
    timers = range(17100104, 17100109)

    def check_goals(start, cleared):
        updates = progress(start)
        assert [updates.get(key) for key in counts] == [min(cleared, n) for n in (1, 2, 3)], updates
        assert all(updates.get(key) == int(cleared == len(normal)) for key in timers), updates

    def clear(stage, mode, delay=0):
        did = stage["dungeon_i_d"]
        call(player, "AbyssTeamUpdate", dungeon_id=did, bonus_type=mode, abyss_team={"char1": 101001})
        if stage.get("is_double_team"):
            call(player, "AbyssTeamUpdate", dungeon_id=did, bonus_type=mode,
                 team_index=1, abyss_team={"char1": 101002})
        call(player, "DungeonEnter", dungeon_id=did, char1=101001)
        call(player, "DungeonOperate", bonus_type=mode)
        if delay:
            sql(f"UPDATE of_native_dungeon_clock SET started=started-{delay} WHERE uid={uid} AND did={did}")
        if stage.get("is_double_team"):
            upper = call(player, "DungeonOperate", operate_type=1, bonus_type=mode)
            assert upper.consume_time > 0 and upper.star == 0
            second = call(player, "AbyssTeamSwitch", bonus_type=mode)
            assert second.team.char1.char_id == 101002
        result = call(player, "DungeonOperate", operate_type=1, bonus_type=mode)
        assert result.consume_time >= delay and result.consume_time > 0
        call(player, "DungeonFinish")
        call(player, "DungeonExit")
        return result.consume_time

    def score(did):
        record = call(player, "AbyssInfo").abyss_info.season_info[season_id]
        return record.dungeon_info[did]

    def rank(mode):
        board = call(viewer, "AbyssAllServerRank", season_id=season_id, bonus_type=mode)
        return {entry.player_info.player_id: entry.total_time for entry in board.rank_list}

    opening = normal[0]
    opening_id = opening["dungeon_i_d"]
    check_goals(opened, 0)  # Reused seasonal achievement IDs must clear the old client's counts.
    assert uid not in rank(0)
    start = len(notices)
    first = clear(opening, 0, delay=30_000)
    check_goals(start, 1)
    call(player, "AbyssQuestReward", 308, season_id=season_id, condition_id=counts[-1])
    start = len(notices)
    remaining = sum(clear(stage, 0) for stage in normal[1:])
    assert first + remaining < 500_000
    check_goals(start, len(normal))
    start = len(notices)
    assert score(opening_id).finish_time == first
    check_goals(start, len(normal))
    for key in (counts[-1], timers[-1]):
        assert call(player, "AbyssQuestReward", season_id=season_id, condition_id=key).rewards
        call(player, "AbyssQuestReward", 207, season_id=season_id, condition_id=key)
    assert rank(0)[uid] == first + remaining

    slower = clear(opening, 0, delay=50_000)
    assert slower > first and score(opening_id).finish_time == first
    assert rank(0)[uid] == first + remaining
    faster = clear(opening, 0, delay=2_000)
    assert faster < first and score(opening_id).finish_time == faster
    assert rank(0)[uid] == faster + remaining

    if challenges:
        assert uid not in rank(3)
        challenge_total = 0
        for stage in challenges:
            elapsed = clear(stage, 3)
            start = len(notices)
            challenge = score(stage["dungeon_i_d"])
            assert challenge.is_challenge and challenge.finish_time == elapsed
            goals = next(row for row in catalog["season_achieve"]["datas"] if row["i_d"] == season["season_achieve"])
            challenge_id, = (g["achieve_i_d"] for g in goals["season_achieve_group_info"]
                             if g["achieve_i_d"] not in counts and g["achieve_i_d"] not in timers)
            assert progress(start).get(challenge_id) == 1, progress(start)
            challenge_total += elapsed
        assert rank(3)[uid] == challenge_total
        assert rank(0)[uid] == faster + remaining
    print("PASS rotating Abyss live and reopened goals, one-time claims, best times and separate challenge ranking")
