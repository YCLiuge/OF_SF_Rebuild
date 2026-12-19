"""Compile the national permanent-completion catalogue from the original game rules and authored tables."""
from argparse import ArgumentParser
from base64 import b64encode
from collections import defaultdict
import json
from pathlib import Path
import sys

ROOT=Path(__file__).resolve().parents[1]
sys.path.insert(0,str(ROOT))
from of_rebuild import load_legacy


def compile_catalog(legacy):
    load_legacy(legacy)
    from utils.res_loader import res
    res.load(legacy/"resources")
    from proto import net_pb2 as pb
    from handlers.Tutorial import EVENTS
    from private_archaeology import CATALOG,conditions,entries
    from private_boxes import refresh_seconds
    from private_collection_queries import moon_scene
    from private_crafts import GROUP,rewards
    from private_entitlements import playable_characters
    from private_field_activities import map_of_riddle
    from private_flag_battle import battle_flags,scenic_spots
    from private_initial_queries import badge_catalog
    from private_map_progress import AREA,catalog as map_catalog
    from private_region_devices import catalog as region_catalog
    from private_story_entry import SMALL_PLAZA_DEVICE
    from private_world_levels import tiers
    from utils.achievement_dates import definitions
    cfg=lambda f,t:res.index(f,t)
    out={}
    funcs=cfg("PlayerUnlock","player_unlock")
    out["functions"]=sorted(funcs)
    items=cfg("Item","item")
    settings=res.index("GlobalConfig","config","key")
    out["unlock_items"]=sorted({r["item_i_d"] for r in funcs.values() if items[r["item_i_d"]]["new_bag_item_tag"]==pb.EBagItemTag_UnlockItem}
                             |{int(settings[f"UnLockHomeSet{i}_Item"]["values"][0]) for i in range(1,4)})
    out["tiers"]=sorted(tiers());out["phases"]=sorted(EVENTS);out["first_area"]=SMALL_PLAZA_DEVICE
    caps,markers,areas=map_catalog()
    out["map_points"]=sorted([scene,sum(groups.values())] for scene,groups in caps.items())
    out["markers"]=sorted({(s,k,i) for i,where in markers.items() for s,k in where.items()}|{(s,AREA,i) for s,i in areas})
    out["devices"]=sorted([s,i,max(levels)] for (s,i),(_,levels) in region_catalog()[0].items())
    out["collections"]=sorted([i,k] for i,r in cfg("CollectionItem","collection_item").items() if 1<=(k:=r["new_collection_type"])<=9 or k in (10,11) and moon_scene(i,k) is not None)
    boxes=cfg("TreasureBox","treasure_box")
    out["boxes"]=[];out["scenic"]=[];out["flags"]=[];out["stages"]=[];out["facts"]=[]
    def place(zone,stage):
        secret=False
        for n,p in enumerate(stage.get("CollectionTreasureInfos",[])):
            template=p["ID"];idx=p.get("Index",n if zone>0 else 0)
            if template not in boxes or refresh_seconds(template):continue
            model=boxes[template]
            out["boxes"].append([zone,idx,template,model.get("new_treasure_box_type",0)])
            if zone<0:out["facts"].append([-zone,"box",idx,0])
            secret|=model.get("new_treasure_box_reward_type")==4
        return secret
    for scene,stage in res.index("ScenesConfigAsset","Scenes","ID").items():
        out["scenic"].extend([[scene,i] for i in sorted(scenic_spots(scene))])
        out["flags"].extend([[scene,i] for i in sorted(battle_flags(scene))]);place(scene,stage)
    out["riddles"]=sorted([map_of_riddle(r),i] for i,r in cfg("Riddle","riddle").items())
    out["challenges"]=sorted([r["scene_i_d"],i] for i,r in cfg("Challenge","challenge").items() if r.get("scene_i_d"))
    stages=res.index("ScenesConfigAsset","Dungeons","ID");quests=cfg("Dungeon","dungeon_quest");monsters=cfg("DungeonMonsterTags","monster_character_data")
    goals=set();claims=defaultdict(set)
    for did,r in cfg("Dungeon","dungeon").items():
        if r.get("new_mission_type")!=pb.EMissionType_Dungeon or did not in stages:continue
        stage=stages[did];obj=quests.get(r.get("dengeon_quest_i_d"),{}).get("dungeon_quest_group_info",[])
        goals.update(q["achieve_condition_i_d"] for q in obj if q.get("achieve_condition_i_d"))
        data=pb.DungeonData(dungeon_id=did,enter_times=1,finish_times=1)
        if obj:
            data.all_task_finished=True
            if r.get("reward_i_d"):data.task_finish_reward=pb.Reward
        data.coins.extend(sorted({p.get("Index",0) for p in stage.get("CoinInfos",[])}))
        units={(p.get("Index",0),p["UnitID"]) for p in stage.get("MonsterInfos",[]) if p.get("UnitID")}
        data.monsters.extend(sorted({i for i,k in units}))
        out["facts"].extend([did,"monster",i,k] for i,k in sorted(units))
        out["facts"].extend([did,"boss",i,k] for i,k in sorted(units) if monsters.get(k,{}).get("new_tag")==3)
        data.is_open_secret_box=place(-did,stage)
        out["stages"].append([did,b64encode(data.SerializeToString()).decode()])
    book,_=definitions()
    goals.update(book);claims["achieve_one"].update(book)
    claims["achieve_group"].update(r["achieve_group_i_d"] for r in cfg("AchieveQuest","achieve_quest").values() if r.get("reward_i_d"))
    out["actors"]={}
    out["actor_tracks"]={}
    for i in sorted(playable_characters()):
        r=cfg("Character","character")[i]
        badges={p["achieve_i_d"] for p in cfg("Character","character_achieve").get(r.get("character_achieve_i_d"),{}).get("achieve_info",[])}
        levels={p["num"] for p in cfg("Character","character_achieve_reward").get(r.get("achieve_reward_i_d"),{}).get("achieve_reward_info",[]) if p.get("reward_item_i_d") and not p.get("new_reward_price_type")}
        out["actors"][i]=[sorted(badges),sorted(levels)];goals.update(badges)
        records=cfg("Character","character_achieve").get(r.get("character_achieve_i_d"),{}).get("achieve_info",[])
        tiers=cfg("Character","character_achieve_reward").get(r.get("achieve_reward_i_d"),{}).get("achieve_reward_info",[])
        out["actor_tracks"][i]=dict(
            breaks=[v["top_max_level"] for v in cfg("Character","level_rule").get(r.get("rule_i_d"),{}).get("level_rule_info",[])],
            medals=[[v["achieve_i_d"],cfg("Achieve","achieve")[v["achieve_i_d"]]["count_param"],cfg("Achieve","achieve")[v["achieve_i_d"]].get("new_achieve_condition",0) if cfg("Achieve","achieve")[v["achieve_i_d"]].get("param")==[i] else 0,v["item_i_d"],v["item_count"]] for v in records],
            tiers=[[v["num"],v.get("new_reward_price_type",0),v["unlock_item_i_d"],v["unlock_item_count"],v.get("reward_item_i_d",0),v.get("reward_item_count",0)] for v in tiers])
    for kind in (*GROUP,pb.LIFE_TYPE_Gathering):goals.update(rewards(kind));claims["life_achieve"].update(rewards(kind))
    out["exhibits"]=[]
    for kind in CATALOG:
        for row in entries(kind).values():
            if row.get("collection_i_d"):out["exhibits"].append([kind,row["i_d"],row.get("item_i_d",row["i_d"])])
        goals.update(r["achieve_i_d"] for r in conditions(kind))
        claims["treasure_achieve"].update(r["achieve_i_d"] for r in conditions(kind))
    goals.update(badge_catalog().achievement_ids)
    claims["badge_achieve"].update(r["achieve_condition_i_d"] for group in cfg("MoonStone","stone_reward_quest_data").values() for r in group.get("stone_reward_quest_data_group_info",[]) if r.get("achieve_condition_i_d"))
    claims["badge_page"].update(r["scene_i_d"] for r in cfg("MoonStone","stone_area_data").values() if r.get("reward_text_i_d") in {1001,1002,1003,1004,1005,1051,1052,1053})
    out["claims"]={k:sorted(v) for k,v in claims.items()}
    ach=cfg("Achieve","achieve")
    out["counts"]=sorted([g,n] for g in goals if (n:=ach.get(g,{}).get("count_param",0))>0)
    return out


if __name__=="__main__":
    p=ArgumentParser(description=__doc__);p.add_argument("--legacy",type=Path,default=ROOT.parent/"OverField-Server")
    data=compile_catalog(p.parse_args().legacy)
    (ROOT/"crates/game-server/content/permanent-progress.json").write_bytes(json.dumps(data,separators=(",",":"),sort_keys=True).encode())
