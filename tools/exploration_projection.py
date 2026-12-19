"""Project original exploration slots and static dungeon chest rolls without changing UUIDs."""
from base64 import b64encode


def project(db, player):
    def rows(name, sql):
        if not db.execute("SELECT 1 FROM sqlite_schema WHERE name=?", (name,)).fetchone():
            return []
        return [list(row[:-1]) + [b64encode(row[-1]).decode("ascii")] for row in db.execute(sql, (player,))]
    def stored(name,fields):
        if not db.execute("SELECT 1 FROM sqlite_schema WHERE name=?", (name,)).fetchone():
            return []
        return [list(row) for row in db.execute("SELECT "+fields+" FROM "+name+" WHERE player=?", (player,))]
    boss = []
    if db.execute("SELECT 1 FROM sqlite_schema WHERE name='boss_rush_info'").fetchone():
        for sid, blob in db.execute("SELECT season_id,info_blob FROM boss_rush_info WHERE player_id=? ORDER BY season_id",(player,)):
            extra = dict(db.execute("SELECT substr(k,?) AS field,v FROM player_kv WHERE player_id=? AND ns='boss_rush' AND k LIKE ?",(len(str(sid))+2,player,f"{sid}:%")))
            binary = lambda key: b64encode(extra.get(key) or b"").decode("ascii")
            boss.append([sid,b64encode(blob).decode("ascii"),extra.get("phase") or "",int(extra.get("battle-start") or 0),
                         binary("checkpoint"),binary("settlement"),[[int(key[5:]),binary(key)] for key in sorted(extra) if key.startswith("best-") and key[5:].isdecimal()]])
    systems={"boss_rush_ticket_day":"ticket","boss_rush_quest":"quest","boss_rush_rank":"rank","player_level":"level"}
    columns={r[1] for r in db.execute("PRAGMA table_info(private_boxes)")}
    material=list(db.execute("SELECT -zone,idx,dungeon_visit,material_multiple,material_paid FROM private_boxes WHERE player_id=? AND zone<0 AND dynamic=0 AND data IS NOT NULL",(player,))) if {"dungeon_visit","material_multiple","material_paid"}<=columns else []
    return {
        "material_chests": material,
        "part_cards": rows("quests","SELECT quest_id,quest_blob FROM quests WHERE player_id=? AND quest_id IN(500103,500108,500110,500101,500114) ORDER BY quest_id"),
        "part_day": next((str(v) for v, in db.execute("SELECT v FROM player_kv WHERE player_id=? AND ns='part_time' AND k='day'",(player,))),None),
        "part_week": list(db.execute("SELECT k,CAST(v AS INTEGER) FROM player_kv WHERE player_id=? AND ns='part_time_week'",(player,))),
        "visit_kills": [[int(ns.split(':')[1]),int(k.split(':')[0]),int(k.split(':')[1]),int(v)] for ns,k,v in db.execute("SELECT ns,k,v FROM player_kv WHERE player_id=? AND ns LIKE 'dungeon_visit_kill:%'",(player,))],
        "encounter_gifts": stored("realm_encounter_gifts","scene,encounter,cycle,template"),
        "gift_channels": stored("realm_encounter_chest_channels","idx,channel,expires") if "expires" in {r[1] for r in db.execute("PRAGMA table_info(realm_encounter_chest_channels)")} else [r+[0] for r in stored("realm_encounter_chest_channels","idx,channel")],
        "boss": boss,
        "boss_claims": [[systems[system],str(key)] for system,key in db.execute("SELECT system,key FROM claimed_rewards WHERE player_id=?",(player,)) if system in systems],
        "action_challenge": stored("private_action_challenges","code,expires,attempts"),
        "abyss_teams": [[did,mode,slot,b64encode(blob).decode("ascii")] for did,mode,slot,blob in stored("pc_abyss_teams","dungeon,mode,slot,team")],
        "clock": stored("pc_dungeon_clock","dungeon,visit,mode,started,first_half,elapsed"),
        "scores": [[sid,mode,did,ms,stars,b64encode(first).decode("ascii"),b64encode(second).decode("ascii") if second is not None else None] for sid,mode,did,ms,stars,first,second in stored("pc_abyss_scores","season,mode,dungeon,elapsed,stars,first_team,second_team")],
        "abyss_claims": [[int(sid),int(goal)] for key, in db.execute("SELECT key FROM claimed_rewards WHERE player_id=? AND system='abyss_quest'",(player,)) for sid,goal in [str(key).split(':',1)] if sid.isdecimal() and goal.isdecimal()],
        "downed": [row for row in stored("pc_downed_characters","scope,visit,actor") if row[0]>=0],
        "revivals": stored("pc_dungeon_revivals","dungeon,visit,used"),
        "timed": list(db.execute("SELECT dungeon,min(elapsed) FROM pc_abyss_scores WHERE player=? AND elapsed>0 GROUP BY dungeon",(player,))) if db.execute("SELECT 1 FROM sqlite_schema WHERE name='pc_abyss_scores'").fetchone() else [],
        "slots": rows("private_temp_pack", "SELECT slot,detail FROM private_temp_pack WHERE player_id=? ORDER BY slot"),
        "chests": rows("private_boxes", "SELECT -zone,idx,refresh,data FROM private_boxes WHERE player_id=? AND zone<0 AND dynamic=0 AND data IS NOT NULL ORDER BY zone,idx"),
    }
