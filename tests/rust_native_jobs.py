"""Run daily jobs through ordinary sockets, including real dungeon kills and vitality spending."""
from contextlib import ExitStack
from itertools import count
import json


def verify(character,sql,serving,legacy):
    from test_game_realm import pb
    from test_native_gacha import call
    ids=(500103,500108,500110,500101,500114);seq=count(30000)
    def ask(sock,name,status=1,**kw):
        r=call(sock,name,next(seq),**kw);assert r.status==status,(name,status,r);return r
    def roster(detail):
        return [q for q in detail.quests if q.quest_id in ids]
    def saved(uid,id):
        raw=sql(f"SELECT encode(payload,'hex') FROM of_native_journal_quests WHERE uid={uid} AND quest={id}")
        return pb.Quest.FromString(bytes.fromhex(raw[0]))
    def items(uid,id):
        raw=sql(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory WHERE uid={uid} AND NOT instance AND item_key={id}")
        return pb.ItemDetail.FromString(bytes.fromhex(raw[0])).main_item.base_item.num if raw else 0
    def claim(a,uid,code=1):return ask(a,"ClaimQuestReward",code,quest_id=uid,quest_type=pb.EQuestType_DailyQuest)
    def left(d):return (d.bonus1_left,d.bonus2_left,d.bonus3_left)
    with serving(),ExitStack() as stack:
        a,uid,main=character(0,True);stack.enter_context(a);b,other,other_main=character(1,True);stack.enter_context(b)
        tasks=roster(main.quest_detail);assert [q.quest_id for q in tasks]==list(ids)
        assert [q.bonus_times for q in tasks]==[20,10,10,5,5]
        assert left(main.quest_detail.daily_quest_bonus_week_left)==(3,5,10)
        assert left(main.quest_detail.daily_quest_bonus_day_left)==(1,2,2)
        claim(a,500101,1450);claim(a,500199,3)
        raw=json.loads((legacy/"resources/data/ScenesConfigAsset.json").read_bytes())["Dungeons"]
        if isinstance(raw,dict):raw=raw["datas"]
        did=11101;stage=next(v for v in raw if v["ID"]==did);point=next(v for v in stage["MonsterInfos"] if v.get("Index"));unit=point["UnitID"]
        ask(a,"DungeonEnter",dungeon_id=did,char1=101001)
        for n in range(5):
            if n:ask(a,"DungeonRepeatEnter",char1=101001)
            for _ in range(2):ask(a,"MonsterDead",monster_id=unit,monster_index=point["Index"])
            assert saved(uid,500101).conditions[0].progress==n+1
        ask(a,"DungeonExit")
        ask(a,"ClaimQuestReward",3,quest_id=500101,quest_type=pb.EQuestType_MainQuest)
        cash=items(uid,109);payout=call(a,"ClaimQuestReward",60277,quest_id=500101,quest_type=pb.EQuestType_DailyQuest)
        assert payout.status==1 and payout.quest.status==3 and payout.quest.complete_count==1
        assert payout.items[0].main_item.base_item.num==500 and items(uid,109)==cash+500
        assert call(a,"ClaimQuestReward",60277,quest_id=500101,quest_type=pb.EQuestType_DailyQuest)==payout
        claim(a,500101,207)
        sql(f"UPDATE of_native_players SET level=1,exp=0 WHERE uid={uid}")
        ask(a,"ItemSweep",item_id=101,count=3600,is_sweep=True)
        assert saved(uid,500103).conditions[0].progress==30
        assert claim(a,500103).items[0].main_item.base_item.num==3000
        assert saved(other,500101).conditions[0].progress==0
    with serving(),ExitStack() as stack:
        a,_,main=character(0,False);stack.enter_context(a)
        assert left(main.quest_detail.daily_quest_bonus_week_left)==(2,5,9)
        assert saved(uid,500103).status==3 and saved(uid,500101).status==3
        sql(f"UPDATE of_native_part_day SET day=day-1 WHERE uid={uid}")
    with serving(),ExitStack() as stack:
        a,_,main=character(0,False);stack.enter_context(a)
        assert all(q.status==1 and q.conditions[0].progress==0 for q in roster(main.quest_detail))
        assert left(main.quest_detail.daily_quest_bonus_week_left)==(2,5,9)
    print("PASS daily jobs via real dungeon visits and 30 vitality, reusable receipt, weekly quotas, restart and day rollover")
