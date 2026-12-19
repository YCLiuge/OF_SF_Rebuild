"""Read personal field/world history from the staged offline source database."""
from base64 import b64encode


def field_history(db, player):
    from investigation_projection import project as investigation
    def rows(sql):
        return db.execute(sql, (player,))

    def has(table):
        return db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?", (table,)).fetchone()

    claims = set()
    receipts = []
    systems = {"collection", "collection_pickup", "collected_moons", "emotion_moons", "treasure_achieve",
               "badge_achieve", "badge_page", "area_first_unlock"}
    for kind, key in rows("SELECT system,key FROM claimed_rewards WHERE player_id=?"):
        if kind in systems and str(key).isascii() and str(key).isdecimal():
            claims.add((kind,int(key)))
        elif kind in {"chr_badge", "chr_achieve", "treasure_illustration"}:
            receipts.append([kind,str(key)])
    for kind,raw in rows("SELECT ns,v FROM player_kv WHERE player_id=? AND ns IN ('collected_moons','emotion_moons') AND k='ids'"):
        raw=raw.decode("ascii",errors="ignore") if isinstance(raw,bytes) else str(raw)
        claims.update((kind,int(k)) for k in raw.split(",") if k.isascii() and k.isdecimal() and len(k)<=10)
    counters=[]
    for ns,k,v in rows("SELECT ns,k,v FROM player_kv WHERE player_id=? AND (ns LIKE 'scenic_spots:%' OR ns LIKE 'flag_wins:%')"):
        kind,_,scene=ns.partition(":")
        if scene.isdecimal() and k.isdecimal():
            counters.append([int(scene),kind,int(k),int(v)])
    def blob(data):
        return b64encode(data).decode("ascii") if data is not None else None
    return {
        "investigation":investigation(db,player),
        "chest_fragment_checks":list(rows("SELECT zone,dynamic,idx,coalesce(refresh,0) FROM private_boxes WHERE player_id=? AND zone>0 AND moon_checked<>0")) if any(r[1]=="moon_checked" for r in db.execute("PRAGMA table_info(private_boxes)")) else [],
        "beacons":[[i,s,c,e,blob(b)] for i,s,c,e,b in rows("SELECT instance,scene,channel,expires,details FROM private_moon_spots WHERE owner=?")] if has("private_moon_spots") else [],
        "sweep":[[int(k),int(v)] for k,v in rows("SELECT k,v FROM player_kv WHERE player_id=? AND ns='dungeon_multi'") if k.isdigit() and str(v).isdigit() and 1<=int(v)<=3],
        "claims":sorted(claims),"receipts":receipts,"counters":counters,
        "collections":[[k,t,blob(d)] for k,t,d in rows("SELECT item_id,collection_type,item_blob FROM collections WHERE player_id=?")],
        "challenges":[[s,k,blob(d)] for s,k,d in rows("SELECT scene_id,challenge_id,challenge_blob FROM challenges WHERE player_id=?")],
        "boxes":[[z,bool(kind),i,t,blob(d),bool(c),refresh or 0] for z,kind,i,t,d,c,refresh in rows(
            "SELECT zone,dynamic,idx,template,data,claimed,refresh FROM private_boxes WHERE player_id=? AND zone>0")] if has("private_boxes") else [],
        "activity":list(rows("SELECT scene,kind,id,state,wins,started,available,chest FROM realm_field_activities WHERE player=?")) if has("realm_field_activities") else [],
        "riddle":rows("SELECT day,count FROM realm_riddle_daily WHERE player=?").fetchone() if has("realm_riddle_daily") else None,
    }
