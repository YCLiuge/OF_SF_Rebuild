"""Additional authoritative original rows for rust_backup.py --battles."""
from time import time
from datetime import datetime,timedelta,timezone


def prepare(db,uid,pb):
    now=int(time())
    today=(datetime.now(timezone(timedelta(hours=8)))-timedelta(hours=5)).date()
    monday=(today-timedelta(days=today.weekday())).isoformat()
    db.execute("INSERT OR REPLACE INTO player_kv VALUES(?,'part_time','day',?)",(uid,today.isoformat()))
    db.execute("INSERT OR REPLACE INTO player_kv VALUES(?,'part_time_week',?,1)",(uid,monday+":5"))
    task=pb.Quest(quest_id=500101,status=1,bonus_times=5,conditions=[pb.Condition(condition_id=15001011,status=1,progress=3)])
    db.execute("INSERT OR REPLACE INTO quests VALUES(?,?,?)",(uid,500101,task.SerializeToString()))
    db.execute("INSERT OR REPLACE INTO player_kv VALUES(?,'dungeon_visit_kill:11101','1:1010',4)",(uid,))
    db.execute("INSERT OR REPLACE INTO private_action_challenges VALUES(?,?,?,1)",(uid,638,now+600))
    db.execute("INSERT OR REPLACE INTO realm_encounter_gifts VALUES(?,1,1073,0,300000)",(uid,))
    db.execute("INSERT OR REPLACE INTO realm_encounter_chest_channels VALUES(?,37,8,?)",(uid,now+600))
    info=pb.BossRushInfo(season_id=1001,current_stage_index=-1,best_total_score=135791,
                          stage_infos=[pb.BossRushStageInfo(stage_index=0,best_score=135791)])
    best=pb.BossRushStageInfo(stage_index=0,best_score=135791,teams=[pb.BossRushSeasonDetailStageTeam(characters=[101001])])
    db.execute("INSERT OR REPLACE INTO boss_rush_info VALUES(?,?,?)",(uid,1001,info.SerializeToString()))
    db.execute("INSERT OR REPLACE INTO player_kv VALUES(?,'boss_rush','1001:phase','idle')",(uid,))
    db.execute("INSERT OR REPLACE INTO player_kv VALUES(?,'boss_rush','1001:best-0',?)",(uid,best.SerializeToString()))
    db.execute("INSERT OR REPLACE INTO claimed_rewards(player_id,system,key) VALUES(?,'boss_rush_rank','1001')",(uid,))
    return (today.isoformat(),info.SerializeToString().hex(),best.SerializeToString().hex(),task.SerializeToString().hex())


def verify(q,uid,v):
    day,info,best,task=v
    assert q(f"SELECT encode(info,'hex') FROM of_native_boss_runs WHERE uid={uid} AND season=1001")==[info]
    assert q(f"SELECT encode(data,'hex') FROM of_native_boss_best WHERE uid={uid} AND season=1001 AND stage=0")==[best]
    assert q(f"SELECT system FROM of_native_boss_claims WHERE uid={uid} AND key='1001' AND system='rank'")==["rank"]
    assert q(f"SELECT encode(payload,'hex') FROM of_native_journal_quests WHERE uid={uid} AND quest=500101")==[task]
    assert q(f"SELECT (date '1970-01-01'+day::integer)::text FROM of_native_part_day WHERE uid={uid}")==[day]
    assert q(f"SELECT code||':'||attempts FROM of_native_action_challenge WHERE uid={uid}")==["638:1"]
    assert q(f"SELECT template FROM of_native_encounter_gifts WHERE uid={uid} AND point=1073")==["300000"]
    assert q(f"SELECT channel FROM of_native_encounter_chest_channels WHERE uid={uid} AND idx=37")==["8"]
    assert q(f"SELECT visit FROM of_native_dungeon_visit_kills WHERE uid={uid} AND did=11101 AND unit=1010")==["4"]


def native(sock,main,call,v):
    assert call(sock,"BossRushInfo",791,season_id=1001).status==1660
    assert call(sock,"UnfreezePlayerAction",792,verification_code=638).status==1
    assert call(sock,"BossRushInfo",793,season_id=1001).info.best_total_score==135791
    history=call(sock,"BossRushFriendDetail",794)
    assert list(next(i for i in history.details if i.season_id==1001).stage[0].teams[0].characters)==[101001]
    assert next(q for q in main.quest_detail.quests if q.quest_id==500101).conditions[0].progress==3
    assert main.quest_detail.daily_quest_bonus_week_left.bonus3_left==9
    print("PASS original SQLite battle best team, rank receipt, field rewards, action-code attempts and earned part-time progress restored over native TCP")
