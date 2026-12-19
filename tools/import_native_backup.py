"""Project a stopped OF_SF backup into a separate, empty Rust realm database."""
import argparse
from base64 import b64encode
from contextlib import closing, contextmanager
from hashlib import sha256
import json
import os
from pathlib import Path
import socket
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory, TemporaryFile
from time import monotonic, sleep, time
from zipfile import ZipFile
import unicodedata
sys.path.insert(0, str(Path(__file__).resolve().parent))


def b64(value):
    return b64encode(value).decode("ascii")


def exists(db, table):
    return db.execute("SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?", (table,)).fetchone()


@contextmanager
def staging_panel_access(db, slot):
    # A restored operation challenge blocks the panel queries used for projection.
    # Preserve the original code, deadline and attempts in the isolated backup copy.
    row = db.execute("""SELECT c.player,c.code,c.expires,c.attempts
        FROM private_action_challenges c JOIN private_slots s ON s.player_id=c.player
        WHERE s.slot=?""", (slot,)).fetchone() if exists(db, "private_action_challenges") else None
    if row is None:
        yield
        return
    with db:
        db.execute("DELETE FROM private_action_challenges WHERE player=?", (row[0],))
    try:
        yield
    finally:
        with db:
            db.execute("INSERT OR REPLACE INTO private_action_challenges(player,code,expires,attempts) VALUES(?,?,?,?)", row)


def capture(game, ticket):
    from local_game_service import MsgId, pb
    from local_game_wire import encode, receive
    from profile_login_projection import retain
    notices = bytearray()
    scene_sent = False
    collecting_login = True

    def exchange(sock, request, response, number):
        nonlocal scene_sent
        sock.sendall(encode(getattr(MsgId, request.DESCRIPTOR.name), request.SerializeToString(), number))
        for _ in range(256):
            header, raw = receive(sock)
            scene_sent |= header.msg_id == MsgId.SceneDataNotice
            if collecting_login:
                notices.extend(retain(header.msg_id, raw, scene_sent))
            if header.msg_id == getattr(MsgId, response.__name__):
                reply = response.FromString(raw)
                if reply.status != pb.StatusCode_OK:
                    raise ValueError(f"Backup projection {request.DESCRIPTOR.name} returned status {reply.status}")
                return reply
        raise ValueError("Missing original game response")

    with socket.create_connection(("127.0.0.1", game.port), timeout=15) as stream:
        exchange(stream, pb.VerifyLoginTokenReq(login_token=ticket), pb.VerifyLoginTokenRsp, 1)
        login = exchange(stream, pb.PlayerLoginReq(is_reconnect=True, resource_version="5000-01-01-00-00-00"), pb.PlayerLoginRsp, 2)
        main = exchange(stream, pb.PlayerMainDataReq(), pb.PlayerMainDataRsp, 3)
        exchange(stream, pb.PlayerPingReq(), pb.PlayerPingRsp, 4)
        collecting_login = False
        panels = {}
        for number, name in enumerate(("PlayerAbilityList","PosterIllustrationList","WorldLevelAchieveList","WishListByFriendId","AbilityBadgeList"),5):
            req = getattr(pb,name+"Req")()
            if name=="WishListByFriendId":
                req.player_id=main.player_id
            rsp = exchange(stream,req,getattr(pb,name+"Rsp"),number)
            panels[name] = b64(rsp.SerializeToString())
    return main, login, bytes(notices), panels


def economy(db, pid, main):
    from proto import net_pb2 as pb
    from utils.db import _load_saved_data

    def rows(sql):
        return db.execute(sql, (pid,)).fetchall()

    def blobs(sql):
        return [[key, b64(raw)] for key, raw in rows(sql)]

    external = {int(v) for v, in rows("SELECT v FROM player_kv WHERE player_id=? AND ns='offer_mail'")}
    mail = [[key, b64(raw), key in external and pb.MailBriefData.FromString(raw).sender == "区服免费商店"]
            for key, raw in rows("SELECT mail_id,mail_blob FROM mail WHERE player_id=? ORDER BY mail_id")]
    history = rows("""SELECT r.id,r.gacha_id,r.item_id,r.gacha_time,m.origin,m.is_new,m.extras
        FROM gacha_record r LEFT JOIN private_gacha_rewards m ON m.record_id=r.id WHERE r.player_id=? ORDER BY r.id""")
    choices = [[9000, v] for v, in rows("SELECT selected FROM private_gacha_choices WHERE player=?")] if exists(db,"private_gacha_choices") else []
    choices.extend([[9001, int(v)] for v, in rows("SELECT v FROM player_kv WHERE player_id=? AND ns='recruit_choice' AND k='9001'")])
    characters = dict(blobs("SELECT character_id,character_blob FROM characters WHERE player_id=? ORDER BY character_id"))
    characters.update((c.character_id,b64(c.SerializeToString())) for c in main.characters)
    month=rows("SELECT over_due_time,reward_days FROM month_card WHERE player_id=?")
    mail_high=rows("SELECT v FROM player_kv WHERE player_id=? AND ns='wish_mail' AND k='last'")
    life_row=rows("SELECT life_blob FROM life_info WHERE player_id=?")
    saved_life=_load_saved_data(life_row[0][0]) if life_row else {}
    life_base=[]
    from private_life_skills import tiers
    life_study={(kind,skill):[kind,skill,level,start,due] for kind,skill,level,start,due in
                (rows("SELECT kind,skill,level,start,due FROM realm_life_study WHERE player=?") if exists(db,"realm_life_study") else [])}
    for key,raw in rows("SELECT k,v FROM player_kv WHERE player_id=? AND ns='life_skill'"):
        if not str(key).isdecimal() or int(key) not in range(1,7) or not isinstance(raw,bytes) or len(raw)>65536:
            continue
        import pickle
        try:
            legacy_skills=_load_saved_data(raw)
        except (EOFError,ValueError,TypeError,pickle.UnpicklingError,OverflowError):
            continue
        if isinstance(legacy_skills,dict):
            for skill,state in legacy_skills.items():
                if type(skill) is int and isinstance(state,(list,tuple)) and len(state)==2 and type(state[0]) is int and 1<=state[0]<=len(tiers(int(key),skill)):
                    life_study.setdefault((int(key),skill),[int(key),skill,state[0],0,0])
    for kind in range(1,7):
        if kind not in saved_life:
            life_base.append([kind,0,0])
        else:
            info=pb.LifeBaseInfo.FromString(saved_life[kind])
            if info.life_type!=kind or not info.level:
                raise ValueError("archive has invalid profession level or type")
            life_base.append([kind,info.level,info.proficiency_value])
    social_wishes={(s,g):[s,g,pool,created,True] for s,g,pool,created in rows("SELECT shop,grid,pool,created FROM private_wishes WHERE player_id=?")} if exists(db,"private_wishes") else {}
    for k,stamp in rows("SELECT k,v FROM player_kv WHERE player_id=? AND ns='wish_stamp'"):
        if k.count('/')==1 and all(i.isdecimal() for i in k.split('/')):
            shop,grid=map(int,k.split('/'))
            social_wishes.setdefault((shop,grid),[shop,grid,0,int(stamp),False])
    return {
        "social_wishes":list(social_wishes.values()),
        "friend_since":rows("SELECT b,since FROM private_friend_since WHERE a=?") if exists(db,"private_friend_since") else [],
        "wish_orders":rows("SELECT giver,shop,grid,pool,created,item,units,extra,extra_units,replacement,price,unique_goods,closing,sent,count_at_send,mail FROM private_wish_orders WHERE recipient=? ORDER BY id") if exists(db,"private_wish_orders") else [],
        "life_base":life_base,
        "ground_items":[[s,c,i,b64(b)] for s,c,i,b in rows("SELECT scene,channel,idx,items FROM realm_ground_items WHERE player=?")] if exists(db,"realm_ground_items") else [],
        "ground_kills":rows("SELECT scene,encounter,unit,idx,next_roll FROM realm_encounter_kills WHERE player=?") if exists(db,"realm_encounter_kills") else [],
        "ground_sequence":next((int(v) for v, in rows("SELECT v FROM player_kv WHERE player_id=? AND ns='ground' AND k='seq'")),0),
        "gather_counts":rows("SELECT scope,place,kind,total,day,used,lucky FROM field_gather_counts WHERE player=?") if exists(db,"field_gather_counts") else [],
        "collection_origin":[[int(k),int(v)] for k,v in rows("SELECT k,v FROM player_kv WHERE player_id=? AND ns='collection_scene'") if str(k).isdecimal()],
        "consumables":[[2 if ns=="food_buff" else 1,int(k),int(v)] for ns,k,v in rows("SELECT ns,k,v FROM player_kv WHERE player_id=? AND ns IN ('food_buff','global_buff')")],
        "profile_appearance":list(rows("SELECT avatar_frame,pendant,phone_background,team_leader_badge FROM players WHERE player_id=?")[0]),
        "original_phone_case":(rows("SELECT v FROM player_kv WHERE player_id=? AND ns='player' AND k='phone_case'") or [(None,)])[0][0],
        "collection_counts":[[*map(int,k.split(':')),int(v)] for k,v in rows("SELECT k,v FROM player_kv WHERE player_id=? AND ns='field_collection_achievements'") if k.count(':')==1 and all(x.isdecimal() for x in k.split(':'))],
        "life_study":list(life_study.values()),
        "restaurant":[[int(k),json.loads(v)] for k,v in rows("SELECT k,v FROM player_kv WHERE player_id=? AND ns='restaurant_v1'") if str(k).isascii() and str(k).isdecimal()],
        "life_rod_wear":[[int(k),int(v)] for k,v in rows("SELECT k,v FROM player_kv WHERE player_id=? AND ns='fishing_rod_wear' AND k<>'1006001'") if str(k).isdecimal() and int(v)>0],
        "life_book":[[int(k.split(':')[0]),int(k.split(':')[1]),int(n)] for k,n in rows("SELECT k,v FROM player_kv WHERE player_id=? AND ns='life_book'") if k.count(':')==1 and all(p.isdecimal() for p in k.split(':')) and 1<=int(k.split(':')[0])<=6 and 0<int(k.split(':')[1])<=0xffffffff and int(n)>0],
        "life_claims":[int(k) for k, in rows("SELECT key FROM claimed_rewards WHERE player_id=? AND system='life_achieve'") if str(k).isdecimal()],
        "life_daily":[[k.rsplit(':',1)[0],int(k.rsplit(':',1)[1]),int(v)] for k,v in rows("SELECT k,v FROM player_kv WHERE player_id=? AND ns='life_proficiency_base'") if ':' in k and k.rsplit(':',1)[1].isdecimal()],
        "items": blobs("SELECT item_id,item_detail_blob FROM items WHERE player_id=? ORDER BY item_id"),
        "instances": blobs("SELECT instance_id,item_detail_blob FROM items_s WHERE player_id=? ORDER BY instance_id"),
        "characters": list(characters.items()),
        "mails": mail, "instance_high": rows("SELECT coalesce(max(instance_id),0) FROM instance WHERE player_id=?")[0][0],
        "got_ids": [int(k) for k, in rows("SELECT key FROM claimed_rewards WHERE player_id=? AND system='got_ids'") if str(k).isdecimal()],
        "gacha_records": [[key, pool, item, stamp, origin, None if new is None else bool(new),
                           None if extras is None else json.loads(extras)] for key, pool, item, stamp, origin, new, extras in history],
        "gacha_guarantees": rows("SELECT gacha_id,guarantee FROM gacha_guarantee WHERE player_id=?"),
        "gacha_picks": rows("SELECT pool,item FROM private_gacha_picks WHERE player=?") if exists(db, "private_gacha_picks") else [],
        "gacha_choices": choices,
        "fashion_wishes": rows("SELECT pool,item,misses FROM private_fashion_wishes WHERE player=?") if exists(db,"private_fashion_wishes") else [],
        "shop_counts": [[k,int(v)] for k,v in rows("SELECT k,v FROM player_kv WHERE player_id=? AND ns='shop_buy'")],
        "offer_links": [[k,int(v)] for k,v in rows("SELECT k,v FROM player_kv WHERE player_id=? AND ns='offer_mail'")],
        "month_card": month[0] if month else None,
        "month_days": [k for k, in rows("SELECT k FROM player_kv WHERE player_id=? AND ns='private_month_day'")],
        "gift_claims": [[request,shop,grid,b64(result)] for request,shop,grid,result in rows(
            "SELECT request,shop,grid,result FROM private_gift_claims WHERE player=?")] if exists(db,"private_gift_claims") else [],
        "mail_high": int(mail_high[0][0]) if mail_high else 0,
        "koi_accounts": rows("SELECT event,paid_cents,issued,expires,settled FROM koi_accounts WHERE player=?") if exists(db,"koi_accounts") else [],
        "koi_codes": rows("SELECT event,seq,code FROM koi_codes WHERE player=?") if exists(db,"koi_codes") else [],
        "gift_modes": rows("SELECT gift,staged FROM private_activity_gift_modes WHERE player=?") if exists(db,"private_activity_gift_modes") else [],
        "login_days": rows("SELECT activity,last_day,days,first_ms FROM private_login_days WHERE player=?") if exists(db,"private_login_days") else [],
        "activity_gift_claims": [k for k, in rows("SELECT key FROM claimed_rewards WHERE player_id=? AND system='activity_gift'")],
        "activity_sign_claims": [k for k, in rows("SELECT key FROM claimed_rewards WHERE player_id=? AND system='activity_sign'")],
        "dessert_claims": [k for k, in rows("SELECT key FROM claimed_rewards WHERE player_id=? AND system='daily_dessert'")],
        "wheel_draws": rows("SELECT event,sequence,slot,item,quantity,drawn_at,discounted FROM private_wheel_draws WHERE player=? ORDER BY event,sequence") if exists(db,"private_wheel_draws") else [],
        "sandbag_days": rows("SELECT event,day,hits FROM sandbag_days WHERE player=?") if exists(db,"sandbag_days") else [],
        "sandbag_boxes": rows("SELECT event,seq,day,slot,pool,item,qty,created,used FROM sandbag_boxes WHERE player=?") if exists(db,"sandbag_boxes") else [],
        "sandbag_claims":[k for k, in rows("SELECT key FROM claimed_rewards WHERE player_id=? AND system='sandbag_milestone'")],
        "regular_counts": rows("SELECT edition,period,kind,param,count FROM regular_event_counts WHERE player=?") if exists(db,"regular_event_counts") else [],
        "regular_finished":[q.quest_id for q in main.quest_detail.quests if q.status==pb.QuestStatus_Finish],
        "regular_claims": [k for k, in rows("SELECT key FROM claimed_rewards WHERE player_id=? AND system='regular_event'")],
        "wish_claims": [k for k, in rows("SELECT key FROM claimed_rewards WHERE player_id=? AND system='wish_days'")],
        "wish_text": [[k,v.decode() if isinstance(v,bytes) else str(v)] for k,v in rows("SELECT k,v FROM player_kv WHERE player_id=? AND ns='wish_txt'")],
        "prayer_daily": [[day,json.loads(value)] for day,value in rows("SELECT k,v FROM player_kv WHERE player_id=? AND ns='prayer_daily' LIMIT 1")],
        "prayer_quests": [b64(q.SerializeToString()) for q in main.quest_detail.quests if 520000 <= q.quest_id < 530000],
        "free_store_help": bool(rows("SELECT 1 FROM player_kv WHERE player_id=? AND ns='mail_delivery' AND k='free_store_help'")),
        "achievement_counts": [[key,pb.Achieve.FromString(raw).count] for key,raw in rows("SELECT achieve_id,achieve_blob FROM achieve WHERE player_id=?")],
        "starter_rod_wear": int((rows("SELECT v FROM player_kv WHERE player_id=? AND ns='fishing_rod_wear' AND k='1006001'") or [(0,)])[0][0]),
        "pet_capacity": next((int(v) for v, in rows("SELECT v FROM player_kv WHERE player_id=? AND ns='pet_bag' AND k='capacity'")),None),
        "treasure_fields": [s for s, in rows("SELECT scene FROM private_poses WHERE player_id=? AND scene BETWEEN 2 AND 5")] if exists(db,"private_poses") else [],
        "recovery": [[ns,k,v.decode() if isinstance(v,bytes) else str(v)] for ns,k,v in rows(
            "SELECT ns,k,v FROM player_kv WHERE player_id=? AND ns IN ('recovery_clock','recovery_buy','pc_daily_wallet')")],
        "goal_claims": [[s,int(k)] for s,k in rows("SELECT system,key FROM claimed_rewards WHERE player_id=? AND system IN ('achieve_one','achieve_group','newcomer_goal','newcomer_tier','poster_illustration','treasure_achieve')") if str(k).isascii() and str(k).isdecimal()],
        # Archaeology illustration claims are emitted once in the field-history receipts.
        "archaeology_counts":[[int(k),int(v)] for k,v in rows("SELECT k,v FROM player_kv WHERE player_id=? AND ns='archaeology'") if str(k).isascii() and str(k).isdecimal()],
        "map_points": [[int(k[4:]),int(v)] for k,v in rows("SELECT k,v FROM player_kv WHERE player_id=? AND ns='ach' AND k LIKE 'exp:%'") if str(k[4:]).isdecimal()],
        "achievement_dates": [[ns,int(k),int(v)] for ns,k,v in rows("SELECT ns,k,v FROM player_kv WHERE player_id=? AND ns IN ('achieve_finish','achieve_first_observed')")
                              if str(k).isdecimal() and str(v.decode() if isinstance(v,bytes) else v).isdecimal() and 1672531200 <= int(v) <= time()+86400],
        "pass_kv": [[ns,k,v.decode() if isinstance(v,bytes) else str(v)] for ns,k,v in rows(
            "SELECT ns,k,v FROM player_kv WHERE player_id=? AND ns IN ('pass_card','private_pass','pass_xp','pass_week_xp','pass_period_count','pass_goal_base')")],
        "pass_claims": rows("SELECT system,key FROM claimed_rewards WHERE player_id=? AND system IN ('pass_level','pass_goal')"),
    }


def referral_state(db, slot):
    old = db.execute("SELECT player_id FROM private_slots WHERE slot=?", (slot,)).fetchone()
    if old is None:
        return {}
    pid = old[0]
    def read(table, sql):
        return db.execute(sql, (pid,)).fetchall() if exists(db, table) else []
    presence = read("referral_presence", "SELECT last_seen,return_until FROM referral_presence WHERE player=?")
    from realm_uids import wire_uid
    return {
        "referral_presence": presence[0] if presence else None,
        "referral_codes": read("referral_codes", "SELECT activity,code FROM referral_codes WHERE owner=?"),
        "referral_links": [[a,wire_uid(owner),n] for a,owner,n in read("referral_links", "SELECT activity,owner,prior_orders FROM referral_links WHERE guest=?")],
        "referral_login_days": read("referral_login_days", "SELECT activity,day FROM referral_login_days WHERE guest=?"),
        "referral_claims": read("claimed_rewards", "SELECT system,key FROM claimed_rewards WHERE player_id=? AND (system='referral_bind' OR substr(system,1,14)='referral_task_')"),
    }


def introduction(db,pid):
    from proto import net_pb2 as pb
    from intro_field_projection import project
    def one(sql):
        r=db.execute(sql,(pid,)).fetchone()
        return r[0] if r else None
    phases=set()
    for ns,key,value in db.execute("SELECT ns,k,v FROM player_kv WHERE player_id=? AND ns IN ('tutorial','tutorial_stars')",(pid,)):
        if key=="ids":
            text=value.decode("ascii","ignore") if isinstance(value,bytes) else str(value)
            phases.update(int(x) for x in text.split(",") if x.isascii() and x.isdecimal())
        elif str(key).isdecimal() and (ns=="tutorial_stars" or int(value)>0):
            phases.add(int(key))
    item=one("SELECT item_detail_blob FROM items WHERE player_id=? AND item_id=100000021")
    earned=bool(one("SELECT 1 FROM claimed_rewards WHERE player_id=? AND system='story_start' AND key='1003'"))
    device=one("SELECT area_blob FROM areas WHERE player_id=? AND scene_id=100 AND area_id=101")
    chapter=one("SELECT chapter_blob FROM chapters WHERE player_id=? AND chapter_id=10000")
    return {**project(db,pid),"enrollment":one("SELECT v FROM player_kv WHERE player_id=? AND ns='profile' AND k='bottle_intro'"),
            "awarded":earned or bool(item and pb.ItemDetail.FromString(item).main_item.base_item.num),
            "device":None if device is None else pb.AreaData.FromString(device).area_state,
            "phases":sorted(phases),"chapter":b64(chapter) if chapter else None,
            "all_quests":[b64(v) for v, in db.execute("SELECT quest_blob FROM quests WHERE player_id=? ORDER BY quest_id",(pid,))],
            "all_chapters":[b64(v) for v, in db.execute("SELECT chapter_blob FROM chapters WHERE player_id=? ORDER BY chapter_id",(pid,))],
            "story_claims":[[s,int(k)] for s,k in db.execute("SELECT system,key FROM claimed_rewards WHERE player_id=? AND system IN ('extra_story','commission','story_step_reward','area_first_unlock','badge_starter','manual_flag')",(pid,)) if str(k).isdecimal()]+[
                ["manual_found",int(k)] for v, in db.execute("SELECT v FROM player_kv WHERE player_id=? AND ns='manual_flags' AND k='ids'",(pid,)) for k in (v.decode("ascii","ignore") if isinstance(v,bytes) else str(v)).split(",") if k.isascii() and k.isdecimal() and len(k)<=10],
            "area_goals":[[int(ns.split(":",1)[1]),int(k),int(v)] for ns,k,v in db.execute("SELECT ns,k,v FROM player_kv WHERE player_id=? AND ns LIKE 'import_area_goals:%'",(pid,)) if ns.split(":",1)[1].isdecimal() and str(k).isdecimal()],
            "region_areas":[[s,b64(v)] for s,v in db.execute("SELECT scene_id,area_blob FROM areas WHERE player_id=? AND scene_id<>100",(pid,))],
            "map_markers":[[int(ns[11:]),int(k.split(':')[0]),int(k.split(':')[1])] for ns,k in db.execute("SELECT ns,k FROM player_kv WHERE player_id=? AND ns LIKE 'map_points:%'",(pid,)) if ns[11:].isdecimal() and len(k.split(':'))==2 and all(part.isdecimal() for part in k.split(':'))],
            "imported_save":bool(one("SELECT 1 FROM private_slots s JOIN private_import_receipt r USING(slot) WHERE s.player_id=? AND r.player=s.player_id AND r.state='applied'")) if db.execute("SELECT 1 FROM sqlite_master WHERE name='private_import_receipt'").fetchone() else False,
            "story_repaired":bool(one("SELECT 1 FROM claimed_rewards WHERE player_id=? AND ((system='story_step_repair' AND key='v1') OR (system='reward_code' AND key='OFFULLSAVE')) LIMIT 1")),
            "quests":[b64(v) for v, in db.execute("SELECT quest_blob FROM quests WHERE player_id=? AND quest_id IN (100011,100012,100013)",(pid,))]}


def project(args, folder, sink):
    lib = args.legacy.resolve()
    platform = "win64" if sys.platform == "win32" else "linux-x86_64"
    sys.path[:0] = [str(lib / d) for d in ("app", "app/upstream", "vendor/common", "vendor/" + platform)]
    from local_game_service import LocalGameService
    from local_identity import LocalIdentity
    from postgres_report import databases
    import private_archive
    import realm_accounts
    import manager_projection
    from permanent_projection import field_history

    def send(value):
        sink.write((json.dumps(value, ensure_ascii=False, separators=(",", ":")) + "\n").encode())

    files = databases(args.backup, folder)
    stamp = sha256(json.dumps(files, sort_keys=True).encode()).hexdigest()
    content_name = "of-contracts-content.json"
    catalog = None
    if content_name in files:
        with ZipFile(args.backup) as source, source.open("data/"+content_name) as member:
            # The original route reads at most 64 KiB + 1. A malformed operator file must
            # retain its original 503 behavior without preventing the rest of the realm from importing.
            prefix = member.read(65537)
            digest = sha256(prefix)
            size = len(prefix)
            for block in iter(lambda: member.read(1024*1024), b""):
                digest.update(block)
                size += len(block)
            if files[content_name] != {"size":size,"sha256":digest.hexdigest()}:
                raise ValueError("Backup digest mismatch for the public Mod catalog")
            catalog = b64(prefix)
    # Run the original notice JPEG upgrade only in the isolated staging copy.
    from realm_maintenance import Maintenance
    from types import SimpleNamespace
    Maintenance(SimpleNamespace(path=folder/"identity.sqlite3"))
    with closing(sqlite3.connect(folder / "identity.sqlite3")) as auth:
        def setting(table):
            if exists(auth, table):
                row = auth.execute("SELECT settings FROM " + table + " WHERE id=1").fetchone()
                if row and row[0]:
                    return row[0]
            return None
        active = setting("private_event_config")
        reserved = [code for code, in auth.execute("SELECT code FROM realm_reward_codes WHERE code IN ('OFGEMS','OFSALE','OFMONTH','OFPASS')")] if exists(auth,"realm_reward_codes") else []
        with closing(sqlite3.connect(folder/"game.sqlite")) as old_game:
            sandbag_totals=old_game.execute("SELECT event,hits FROM sandbag_totals").fetchall() if exists(old_game,"sandbag_totals") else []
            world_boot=old_game.execute("SELECT node,epoch FROM world_boot ORDER BY node").fetchall() if exists(old_game,"world_boot") else []
        sdk_salt=auth.execute("SELECT salt FROM online_salt WHERE id=1").fetchone() if exists(auth,"online_salt") else None
        gateway_key=auth.execute("SELECT key FROM realm_gateway_key WHERE id=1").fetchone() if exists(auth,"realm_gateway_key") else None
        public_id=auth.execute("SELECT value FROM realm_public_id WHERE id=1").fetchone() if exists(auth,"realm_public_id") else None
        send({"format": "ofsf.native.import/1", "source": stamp, "sdk_salt":b64(sdk_salt[0]) if sdk_salt else None, "recruit_policy": setting("private_gacha_config"),"sandbag_totals":sandbag_totals,
              "gateway_key": b64(gateway_key[0]) if gateway_key else None,
              "world_boot": world_boot,
              "public_realm_id": public_id[0].hex() if public_id else None,
              "public_mod_catalog": catalog,
              "event_policy":active,"reserved_offer_codes":reserved,
              "permanent": bool(active and json.loads(active).get("mode") == "permanent")})
    with closing(sqlite3.connect(folder / "game.sqlite")) as db:
        if exists(db, "rebuild_archive") and db.execute("SELECT 1 FROM rebuild_archive").fetchone():
            raise ValueError("This backup refers to external PostgreSQL data. Export that archive on a stopped copy before projecting it.")
    identity = LocalIdentity(folder / "identity.sqlite3")
    # Staging logins must never join a live world or advance its generation.
    world_config = os.environ.pop("OF_FEDERATION_CONFIG", None)
    try:
        game = LocalGameService(identity, folder, lib / "resources", port=0)
    finally:
        if world_config is not None:
            os.environ["OF_FEDERATION_CONFIG"] = world_config
    game.start()
    try:
        # A role can import a personal save before ever requesting client settings.
        from utils import db as source_db
        with game.lock, source_db.conn:
            private_archive._ensure_table()
        with (closing(sqlite3.connect(identity.path)) as auth,
              closing(sqlite3.connect(folder / "game.sqlite")) as db,
              TemporaryFile(mode="w+t",encoding="utf-8",dir=folder) as personal):
            from realm_uids import wire_uid,outgoing,next_uid
            for kind,entry in manager_projection.entries(auth,db,args.backup):
                send({"managed_entry":kind,"data":entry})
            accounts = auth.execute("""SELECT profile.slot,a.username,a.salt,a.verifier,a.n,a.r,a.p,profile.nickname,profile.secret_hash
                FROM profiles profile LEFT JOIN realm_accounts a ON a.slot=profile.slot ORDER BY profile.slot""").fetchall()
            # A staged login can seal an outstanding import and release its name and UID.
            # Preserve the stopped source state before logging into any role.
            from personal_import_projection import project as personal_projection
            for account in accounts:
                personal.write(json.dumps(personal_projection(auth,db,account[0]),ensure_ascii=False)+"\n")
            personal.seek(0)
            held_ids=[(label,wire_uid(pid)) for label,pid in manager_projection.rows(db,"private_import_uid_reservations","uid,player_id")]
            held_names=list(manager_projection.rows(auth,"realm_import_name_reservations","name_key,slot"))
            slots = {a[0] for a in accounts}
            original_logins = dict(db.execute("SELECT s.slot,coalesce(p.last_login_time,0) FROM private_slots s LEFT JOIN players p USING(player_id)"))
            played_slots = original_logins.keys()
            unbound = played_slots - slots
            if unbound:
                raise ValueError(f"{len(unbound)} game roles have no matching identity profile in this backup")
            for slot, username, salt, verifier, n, r, p, nickname, secret_hash in accounts:
                # Project the archived presence before the temporary compatibility login touches it.
                archived_referrals = referral_state(db, slot)
                local_only=username is None
                if not local_only and (n, r, p) != (32768, 8, 1):
                    raise ValueError("Unsupported source password algorithm parameters")
                key_hashes=[secret_hash]
                if exists(auth,"issued_game_keys"):
                    key_hashes.extend(h for h, in auth.execute("SELECT key_hash FROM issued_game_keys WHERE slot=?",(slot,)))
                with identity._write() as writer:
                    ticket = realm_accounts.ticket(identity, writer, slot, nickname)["ticket"]
                with staging_panel_access(db, slot):
                    main, login, notices, panels = capture(game, ticket)
                deadline = monotonic() + 15
                while slot in game.online_slots():
                    if monotonic() > deadline:
                        raise TimeoutError("Source role did not finish disconnecting")
                    sleep(.01)
                pid, = db.execute("SELECT player_id FROM private_slots WHERE slot=?", (slot,)).fetchone()
                # Pre-normalization saves stored the captain's run as a single blob.
                import private_intervals
                import private_collection_rewards, private_collection_achievements
                from utils import db as source_db
                with game.lock, source_db.conn:
                    private_intervals.migrate(pid)
                    private_collection_rewards.reopen_legacy(pid)
                    private_collection_achievements.recover(pid)
                wish_week = db.execute("SELECT v FROM player_kv WHERE player_id=? AND ns='wish_week' AND k='sent'",(pid,)).fetchone()
                panels["wish_week"] = str(wish_week[0]).partition("/")[0] if wish_week else ""
                from housing_projection import project as home_projection
                from exploration_projection import project as exploration_projection
                home=home_projection(db,pid)
                keys = {key for key, in db.execute("SELECT k FROM player_kv WHERE player_id=? AND ns='archive'", (pid,))}
                if exists(db, "private_archive"):
                    keys.update(key for key, in db.execute("SELECT key FROM private_archive WHERE player_id=?", (pid,)))
                settings = {k: private_archive.get_value(pid, k, db) for k in keys}
                derived = {}
                for key in (private_archive.FUNCTION_GUIDES | {private_archive.BEGINNER_GUIDE, "BlessingTreeTutotal"}) - keys:
                    value = private_archive.get_value(pid, key, db)
                    if value != ("1" if key == "BlessingTreeTutotal" else ""):
                        derived[key] = value
                pose = db.execute("SELECT pos,rot FROM private_poses WHERE player_id=? AND scene=?", (pid, main.scene_id)).fetchone()
                from utils.pb_create import make_PlayerBriefInfo
                brief = outgoing(make_PlayerBriefInfo(pid, viewer_id=pid))
                # Keep raw privacy-sensitive values in the database. Apply their current
                # exposure rules for each viewer when serving the profile.
                brief.account_type = main.account_type
                friends = db.execute("""SELECT friend_id,friend_status,alias,friend_tag,friend_intimacy,friend_background
                    FROM friend WHERE player_id=? AND friend_status<>0 ORDER BY friend_id""",(pid,)).fetchall()
                friends=[[wire_uid(other),*edge] for other,*edge in friends]
                gift=db.execute("SELECT v FROM player_kv WHERE player_id=? AND ns='friend_gifts' AND k='daily'",(pid,)).fetchone()
                gift_day=(gift[0].decode() if isinstance(gift[0],bytes) else str(gift[0])).partition("/") if gift else None
                subject=auth.execute("SELECT subject_hash FROM online_bindings WHERE slot=?",(slot,)).fetchone() if exists(auth,"online_bindings") else None
                send({"uid": main.player_id, "source_local_uid":pid, "sdk_subject":b64(subject[0]) if subject else None, "username": username if not local_only else "~"+slot, "name_key": unicodedata.normalize("NFKC", main.player_name).casefold(),
                      "source_played":slot in played_slots,"source_last_login":original_logins.get(slot,0),
                      "identity_name_key":unicodedata.normalize("NFKC", nickname.strip()).casefold(),
                      "local_only":local_only,"personal_import":json.loads(personal.readline()),"profile_key_hashes":[b64(x) for x in dict.fromkeys(key_hashes)],
                      "slot": slot, "registered_at": login.register_time, "salt": b64(salt or b""), "verifier": b64(verifier or b""),
                      "position": b64(pose[0]) if pose else "", "rotation": b64(pose[1]) if pose else "",
                      "main": b64(main.SerializeToString()), "login_notices": b64(notices), "panels": panels, "home":home,"exploration":exploration_projection(db,pid),"dungeons":[b64(v) for v, in db.execute("SELECT dungeon_blob FROM dungeons WHERE player_id=?",(pid,))],
                      "dungeon_facts":list(db.execute("SELECT dungeon,kind,point,template FROM private_dungeon_facts WHERE player=?",(pid,))) if db.execute("SELECT 1 FROM sqlite_master WHERE name='private_dungeon_facts'").fetchone() else [], "wardrobe_starter":[int(k) for k, in db.execute("SELECT key FROM claimed_rewards WHERE player_id=? AND system='appearance_starter'",(pid,))],"economy": {**economy(db, pid, main), **archived_referrals}, "intro":introduction(db,pid),
                      "managed":manager_projection.role(auth,db,slot,pid),"field_history":field_history(db,pid),"brief": b64(brief.SerializeToString()), "friends":friends,
                      "friend_gifts": [gift_day[0],int(gift_day[2])] if gift_day and gift_day[2].isdigit() else None,
                      "preferences": settings, "derived_guides": derived})
                for kind,entry in manager_projection.photos(db,pid,main.player_id):
                    send({"managed_entry":kind,"data":entry})
            from team_projection import project as teams_projection
            send({"source": stamp, "end": len(accounts), "teams":teams_projection(db),"next_uid":next_uid(db),
                  "held_ids":held_ids,"held_names":held_names})
    finally:
        game.stop()


def run():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--backup", type=Path, required=True)
    parser.add_argument("--legacy", type=Path, default=Path(__file__).resolve().parents[2]/"OverField-Server")
    parser.add_argument("--binary", type=Path, required=True)
    args = parser.parse_args()
    with TemporaryDirectory(prefix="of-native-import-") as tmp, subprocess.Popen(
        [str(args.binary.resolve()), "--import-snapshot", "--resources", str(args.legacy.resolve() / "resources")],
        stdin=subprocess.PIPE,
    ) as child:
        try:
            with child.stdin as sink:
                project(args, Path(tmp), sink)
        except BrokenPipeError:
            # The Rust importer already reported its precise refusal on stderr.
            raise SystemExit(child.wait() or "Native importer closed the input pipe")
        finally:
            code = child.wait()
        if code:
            raise SystemExit(code)


if __name__ == "__main__":
    run()
