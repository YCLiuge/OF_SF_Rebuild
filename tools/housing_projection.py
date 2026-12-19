"""Extract each stopped original role's private home, layout, visitors and furniture escrow."""
from base64 import b64encode

def project(db, pid):
    from private_garden_residents import character_message, resident_seat
    from private_home_capacity import maximum, points
    from private_life_skills import clock, tiers
    from proto import net_pb2 as pb
    from realm_uids import local_uid, public_uid, wire_uid
    from utils.res_loader import res
    cfg=res.index("GlobalConfig","config","key")
    b64=lambda raw:b64encode(raw).decode("ascii")
    rows=lambda q: db.execute(q,(pid,)).fetchall()
    basic=rows("SELECT is_open,like_num,access_num FROM garden_info WHERE player_id=?")
    dec=rows("SELECT v FROM player_kv WHERE player_id=? AND ns='room_decor' ORDER BY k")
    owner_channel=public_uid(pid)
    residents=[]
    for cid,fid,seat,raw in db.execute("""SELECT r.character,r.furniture,r.seat,f.furniture_detail_blob FROM garden_residents r
        JOIN furnitures f ON f.scene_id=9999 AND f.channel_id=? AND f.player_id=r.owner AND f.furniture_id=r.furniture WHERE r.owner=?""",(owner_channel,pid)):
        item=pb.FurnitureDetailsInfo.FromString(raw).furniture_item_id
        resolved=resident_seat(fid,item,seat)
        if resolved:residents.append([cid,fid,seat,b64(character_message(pid,cid,*resolved).SerializeToString())])
    furniture=[]
    for ch,fid,raw in rows("SELECT channel_id,furniture_id,furniture_detail_blob FROM furnitures WHERE player_id=? AND scene_id=9999 AND channel_id>99999 ORDER BY channel_id,furniture_id"):
        item=pb.FurnitureDetailsInfo.FromString(raw).furniture_item_id
        furniture.append([wire_uid(local_uid(ch)),fid,item,points(item),b64(raw)])
    study=db.execute("SELECT level,due FROM realm_life_study WHERE player=? AND kind=? AND skill=34300",(pid,pb.LIFE_TYPE_Making)).fetchone()
    n=(study[0]+int(0<study[1]<=clock())) if study else 0
    levels=tiers(pb.LIFE_TYPE_Making,34300)
    bonus=int(levels[min(n,len(levels))-1]["spell_param1"]) if n and levels else 0
    return {"basic":basic[0] if basic else [1,0,0],"bonus_points":maximum(pid)-int(cfg["PrivateHomeItemPointMax"]["values"][0]),
            "bonus_likes":bonus,"decor":[b64(v) for v, in dec],
             "arcade_score":rows("SELECT k,CAST(v AS INTEGER) FROM player_kv WHERE player_id=? AND ns='arcade_score'"),
            "gomoku":[[b64(d),b64(r)] for d,r in rows("SELECT digest,receipt FROM realm_gomoku_solo WHERE player=?")],
            "daily":rows("SELECT day,count FROM realm_like_daily WHERE player=?"),
            "visitors":[[wire_uid(visitor),count] for visitor,count in rows("SELECT visitor,count FROM realm_home_likes WHERE owner=?")],
            "furniture":furniture,"residents":residents,
            "schemes":[[slot,name,b64(raw) if raw is not None else None] for slot,name,raw in rows("SELECT slot,name,layout FROM realm_garden_schemes WHERE player=?")]}
