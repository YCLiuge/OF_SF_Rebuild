"""Import a stopped original realm twice and sign in to the independent Rust binary."""
import argparse
import io
from base64 import b64encode
from contextlib import closing, ExitStack
from hashlib import sha256
import http.client
import json
import os
from pathlib import Path
import secrets
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import monotonic, sleep
from urllib.parse import urlsplit, urlunsplit
from uuid import uuid4
sys.path.insert(0,str(Path(__file__).resolve().parent))
from archive_retirement import ROOT, connection
from archive_roundtrip import test_ports, of_rebuild


def interrupt_import_owner(command, environment, query, lines):
    """Disconnect the lease owner while the importer is waiting for the next archive row."""
    with subprocess.Popen(command, env=environment, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL) as importer:
        try:
            importer.stdin.write(lines[0])
            importer.stdin.flush()
            deadline = monotonic() + 30
            while monotonic() < deadline:
                owners = query("""SELECT a.pid FROM pg_stat_activity a JOIN pg_locks l USING (pid)
                    WHERE a.datname=current_database() AND a.application_name='ofsf-realm-control'
                      AND l.locktype='advisory' AND l.granted AND l.mode='ExclusiveLock'
                      AND l.classid=(6177445104::bigint >> 32)::oid
                      AND l.objid=(6177445104::bigint % 4294967296)::oid AND l.objsubid=1
                      AND a.state='idle in transaction' AND EXISTS (SELECT FROM pg_locks snapshot
                        WHERE snapshot.pid=a.pid AND snapshot.locktype='relation' AND snapshot.granted
                        AND snapshot.relation=to_regclass('public.of_native_players'))""")
                if owners:
                    break
                sleep(0.05)
            assert len(owners) == 1, "Archive writer must own the realm lease on its own SQL connection"
            assert query(f"SELECT pg_terminate_backend({int(owners[0])},3000)") == ["t"]
            importer.communicate(input=b"".join(lines[1:]), timeout=30)
            assert importer.returncode != 0, "Disconnected import unexpectedly committed"
        finally:
            if importer.poll() is None:
                importer.kill()
                importer.wait(timeout=10)
    assert query("SELECT count(*) FROM of_native_players") == ["0"]
    assert query("SELECT count(*) FROM of_native_imports") == ["0"]


def run(args):
    of_rebuild.load_legacy(args.legacy)
    sys.path.insert(0, str(args.legacy/"tests"))
    import migrate
    import player_gateway_peer
    import realm_accounts
    from local_game_service import LocalGameService
    from local_identity import LocalIdentity
    from test_game_archive import get, put
    from test_game_realm import login, join, pb, MsgId, next_msg
    from test_native_gacha import call
    base=os.environ["OFSF_DATABASE_URL"]
    name="native_import_"+uuid4().hex
    dsn=urlunsplit(urlsplit(base)._replace(path="/"+name))
    with ExitStack() as stack:
        admin=stack.enter_context(connection(base))
        admin("CREATE DATABASE "+name)
        stack.callback(admin,"DROP DATABASE "+name+" WITH (FORCE)")
        query=stack.enter_context(connection(dsn))
        tmp=Path(stack.enter_context(TemporaryDirectory(prefix="native-import-check-")))
        state=tmp/"source"
        state.mkdir()
        identity=LocalIdentity(state/"identity.sqlite3")
        from private_profiles import _public_realm_id
        public_realm = _public_realm_id(identity)
        from of_contracts import CONTENT_FILE, CONTENT_PATH, REALM_PATH, encode_catalog
        original_catalog=json.dumps({"items":[{"title":"旧服指引","kind":"guide","id":"realm.guide","text":"冷迁移后仍可见"}],"contract_version":"0.1.0"},indent=2).encode()
        (state/CONTENT_FILE).write_bytes(original_catalog)
        gateway_fingerprint=sha256(player_gateway_peer.prepare(identity)).hexdigest()
        service=LocalGameService(identity,state,args.legacy/"resources",port=0)
        service.start()
        creds={"username":"imported-role","password":secrets.token_urlsafe(24)}
        try:
            initial=realm_accounts.register(identity,{**creds,"nickname":"保存样本"},False)
            sock,_,uid=login(service.port,initial["ticket"])
            with closing(sock):
                profile,_=join(sock)
                assert put(sock,"mod.setting","含\x00值").value=="含\x00值"
                assert call(sock,"Collecting",41,item_id=10800001).status==1
                assert call(sock,"CharacterDead",254,character_id=101001).status==1
                mp=call(sock,"MPTeamCreate",252,team_name="归档队",mode_id=1001,sub_mode_id=100101,character_id=101001)
                assert mp.status==1
                saved_team=mp.team_detail.base.team_id
                assert call(sock,"TreasureBoxOpen",42,treasure_box_index=0,box_type=0,loc_type=0).items
                assert call(sock,"TreasureBoxPickup",43,box_index=0,pick_index=-1,box_type=0,loc_type=0).items
                assert call(sock,"AreaUnlock",44,area_id=101).status==1
                assert call(sock,"Tutorial",45,tutorial_id=9).status==1
                entry=call(sock,"DungeonEnter",46,dungeon_id=9600104,char1=101001)
                assert entry.status==1
                first_box,unclaimed_box=(box.index for box in entry.treasure_boxes[:2])
                assert call(sock,"TreasureBoxOpen",47,treasure_box_index=first_box,loc_type=1).items
                assert call(sock,"TreasureBoxPickup",48,box_index=first_box,loc_type=1,pick_index=-1).status==1
                pending=call(sock,"TreasureBoxOpen",49,treasure_box_index=unclaimed_box,loc_type=1)
                old_bag=call(sock,"TempPackSort",50)
                assert pending.items and old_bag.temp_pack.item_infos
            slot,legacy_key=identity.create_profile("离线存档")
            bare,_,local_uid=login(service.port,identity.issue_ticket(slot,legacy_key))
            with closing(bare):
                join(bare)
                assert put(bare,"legacy.mod","original").status==1
                if args.permanent:
                    from test_native_permanent_codes import redeem
                    bare.settimeout(45);assert redeem(bare,"OFFULLSAVE",807)[0].status==1
                if args.world:
                    from utils import db as native_db
                    from utils.pb_create import make_item
                    assert call(bare,"ChangeSceneChannel",298,scene_id=9999,channel_label=1).status==1
                    next_msg(bare,MsgId.SceneDataNotice,pb.SceneDataNotice)
                    with service.lock,native_db.conn:
                        native_db.set_item_detail(local_uid,make_item(2050,1,local_uid).SerializeToString(),2050)
                    created=call(bare,"PlaceCampFire",299,action_id=1050,pos=pb.Vector3(x=300)).camp_fire
                    assert created.id and created.player_id==local_uid
                    assert call(bare,"SPOperate",301,operate_type=1,password="035790").status==1
                    assert call(bare,"SPOperate",302,operate_type=3,password="975310").status==2
                    assert call(bare,"Explore",303,explore_id=10101).status==1
                    assert call(bare,"SelfIntervalInit",304).interval_id==101
                    assert call(bare,"IntervalStart",305).status==1
                    old_run=call(bare,"SelfIntervalInit",306).interval
                    due=call(bare,"SupplyBoxInfo",307).next_reward_time
        finally:
            service.stop()
        public_uid=3_900_000_014 if args.identity else uid
        with closing(sqlite3.connect(state/"game.sqlite")) as db:
            if args.economy_history:
                for ns in ("collection_rewards","field_collection_achievements"):
                    db.execute("DELETE FROM player_kv WHERE player_id=? AND ns=?",(local_uid,ns))
                for item in (10100001,10100002):
                    b=pb.PBCollectionRewardData(item_id=item,status=pb.Reward).SerializeToString()
                    db.execute("INSERT OR REPLACE INTO collections(player_id,item_id,collection_type,item_blob) VALUES(?,?,1,?)",(local_uid,item,b))
                db.execute("INSERT OR IGNORE INTO claimed_rewards(player_id,system,key) VALUES(?,'collection','10100002')",(local_uid,))
                from time import time
                db.execute("INSERT OR REPLACE INTO player_kv VALUES(?,'global_buff','471',?)",(local_uid,int(time())+10000))
            if args.identity:
                # Keep the archived timestamp distinct from registration and
                # from the temporary projector's later protocol login.
                db.execute("UPDATE players SET last_login_time=register_time+1 WHERE player_id=?", (local_uid,))
                db.execute("INSERT INTO realm_public_uids(player_id,uid) VALUES(?,?)",(uid,public_uid))
                db.execute("INSERT INTO realm_native_role_ids(player_id) VALUES(?)",(uid,))
            if args.battles:
                import rust_battle_backup
                battle_state=rust_battle_backup.prepare(db,local_uid,pb)
            if args.world:
                salt,verifier=db.execute("SELECT salt,verifier FROM private_secondary_password WHERE player_id=?",(local_uid,)).fetchone()
                db.execute("INSERT INTO private_interval_members VALUES(?,?,?,?,0)",(local_uid,old_run.create_time,uid,old_run.create_time+1))
            db.execute("INSERT OR REPLACE INTO player_kv VALUES(?,'pet_bag','capacity',?)",(uid,123))
            home_item=json.loads((args.legacy/"resources/data/PlazaMusic.json").read_bytes())["instruments"][0]
            detail=pb.FurnitureDetailsInfo(furniture_id=349999,furniture_item_id=home_item,pos=pb.Vector3(x=88))
            item_stack=pb.ItemDetail.FromString(db.execute("SELECT item_detail_blob FROM items WHERE player_id=? AND item_id=?",(uid,home_item)).fetchone()[0])
            item_stack.main_item.base_item.num-=1
            db.execute("UPDATE items SET item_detail_blob=? WHERE player_id=? AND item_id=?",(item_stack.SerializeToString(),uid,home_item))
            db.execute("INSERT INTO furnitures(scene_id,channel_id,player_id,furniture_id,furniture_detail_blob) VALUES(9999,?,?,?,?)",(public_uid,uid,detail.furniture_id,detail.SerializeToString()))
            lamp=next(r["i_d"] for r in json.loads((args.legacy/"resources/data/HomeItem.json").read_bytes())["room_decor"]["datas"] if any(v["pos_i_d"]==1 for v in r.get("pos_decor_info",[])))
            decor=pb.RoomDecorData(pos_id=1,decor_id=lamp,item_id=lamp)
            db.execute("INSERT OR REPLACE INTO player_kv VALUES(?,'room_decor','1',?)",(uid,decor.SerializeToString()))
            poster=pb.ItemDetail()
            poster.main_item.item_id=10010
            poster.main_item.item_tag=pb.EBagItemTag_Poster
            poster.main_item.poster.poster_id=10010
            poster.main_item.poster.instance_id=321123
            db.execute("INSERT INTO items_s(player_id,instance_id,item_detail_blob) VALUES(?,?,?)",(uid,321123,poster.SerializeToString()))
            db.execute("INSERT OR REPLACE INTO player_kv VALUES(?,'world_level','highest',2)",(uid,))
            db.execute("INSERT OR REPLACE INTO private_wishes VALUES(?,?,?,?,?)",(uid,5,4,3,2))
            if args.fishing_history:
                target_slot=db.execute("SELECT slot FROM private_slots WHERE player_id=?",(uid,)).fetchone()[0]
                db.execute("INSERT INTO private_import_receipt VALUES(?,?,?,'{}','applied',1)",(target_slot,uid,"historic-fishing"))
                db.execute("INSERT OR REPLACE INTO player_kv VALUES(?,'import_fishing','floor_v1','8')",(uid,))
                db.execute("INSERT INTO player_kv VALUES(?,'import_rod_wear_v1','historic-fishing:17','300')",(uid,))
            db.commit()
            item_count=db.execute("SELECT count(*) FROM items").fetchone()[0]+db.execute("SELECT count(*) FROM items_s").fetchone()[0]
        if args.operators:
            import rust_operator_backup
            operators=rust_operator_backup.prepare(args,state,identity,uid,local_uid,public_uid)
        if args.fishing_history:
            from realm_rules import configure
            configure(state,{"fishing_min_level":4})
        # A historical profile may have a different launcher nickname from its game role.
        with identity._write() as auth:
            auth.execute("UPDATE profiles SET nickname=?,name_key=? WHERE slot=?",("历史身份名","历史身份名",slot))
        backup=tmp/"cold.zip"
        migrate.backup(state,backup)
        fingerprint=sha256(backup.read_bytes()).hexdigest()
        env=dict(os.environ,OFSF_DATABASE_URL=dsn)
        tool_dir=ROOT/"tools"
        if args.kit:
            import rust_migration_kit as kit
            assert not tmp.resolve().is_relative_to(ROOT)
            tool_dir=kit.extract(args.kit,tmp/"offline-ops")
        sys.path.insert(0,str(tool_dir))
        from import_native_backup import project
        with TemporaryDirectory() as isolated,io.BytesIO() as output:
            project(argparse.Namespace(legacy=args.legacy,backup=backup),Path(isolated),output)
            lines=output.getvalue().splitlines(keepends=True)
            header=lines[0]
            assert sum("uid" in json.loads(line) for line in lines)==2
        direct=[str(args.binary),"--import-snapshot","--resources",str(args.legacy/"resources")]
        if args.kit:kit.target_guards(direct,env,query,header)
        incomplete=lines[:-1]
        if args.legacy_receipt_stream:
            overlap=0
            for i,line in enumerate(incomplete):
                row=json.loads(line)
                receipts=row.get("field_history",{}).get("receipts",[])
                illustrations=[key for kind,key in receipts if kind=="treasure_illustration"]
                if illustrations:
                    row["economy"]["treasure_illustrations"]=illustrations
                    incomplete[i]=(json.dumps(row,separators=(",",":"))+"\n").encode()
                    overlap+=len(illustrations)
            assert overlap>0,"expected a historic full-save archive with archaeology receipts"
        rejected=subprocess.run(direct,input=b"".join(incomplete),env=env,capture_output=True,timeout=90)
        assert rejected.returncode and b"incomplete snapshot stream" in rejected.stderr,rejected.stderr[-600:]
        assert query("SELECT count(*) FROM of_native_players")==["0"] and query("SELECT count(*) FROM of_native_imports")==["0"]
        interrupt_import_owner(direct, env, query, lines)
        if args.kit:
            kit.refused([str(args.binary),"--resources",str(args.legacy/"resources")],env,None,b"unfinished offline import")
            kit.refused(direct,env,json.dumps(dict(json.loads(header),source="0"*64)).encode()+b"\n",b"unfinished import belongs to a different backup")
        cmd=[sys.executable,"-I","-B",str(tool_dir/"import_native_backup.py"),"--backup",str(backup),"--legacy",str(args.legacy),"--binary",str(args.binary)]
        subprocess.run(cmd,env=env,cwd=tmp,check=True,timeout=90)
        gateway_fingerprint_query="SELECT encode(sha256(key),'hex') FROM public.of_native_gateway_key WHERE from_backup"
        assert query(gateway_fingerprint_query)==[gateway_fingerprint]
        realm_id_query="SELECT encode(value,'hex') FROM public.of_native_realm_id WHERE singleton"
        assert query(realm_id_query)==[public_realm]
        assert query("SELECT encode(sha256(body),'hex') FROM public.of_native_archived_catalog WHERE singleton")==[sha256(original_catalog).hexdigest()]
        # Older native imports did not store the launcher's durable realm identity.
        query("DROP TABLE public.of_native_realm_id")
        # Simulate a database already serving players after an import by a build
        # that omitted the gateway key. Replaying the same backup repairs its key.
        query("UPDATE public.of_native_gateway_key SET key=sha256(key),from_backup=false")
        query(f"UPDATE of_native_players SET profile_played=NULL,legacy_identity_name_key=NULL WHERE uid={local_uid}")
        if args.identity:
            assert query(f"SELECT last_join-registered_at FROM of_native_players WHERE uid={local_uid}") == ["1"]
            query(f"UPDATE of_native_players SET last_join=registered_at WHERE uid={local_uid}")
        if args.fishing_history:
            assert query("SELECT floor FROM of_native_fishing_receipts WHERE source_checked AND receipt='historic-fishing'")==["8"]
            assert query("SELECT delta FROM of_native_fishing_rod_repairs WHERE instance=17")==["300"]
            query("DELETE FROM of_native_fishing_receipts")
            # A native login between upgrade and replay may have derived a lower
            # minimum from its partial archive. Restore the authoritative cache.
            query("INSERT INTO of_native_fishing_receipts(uid,receipt,floor) SELECT uid,id,1 FROM of_native_personal_receipts WHERE id='historic-fishing'")
        subprocess.run(cmd,env=env,cwd=tmp,check=True,timeout=90)
        assert query(f"SELECT legacy_identity_name_key FROM of_native_players WHERE uid={local_uid} AND profile_played")==["历史身份名"]
        if args.identity:
            assert query(f"SELECT last_join-registered_at FROM of_native_players WHERE uid={local_uid}") == ["1"]
            # An admitted Rust session can legitimately have joined in the
            # registration second. An archive replay must leave that history alone.
            query(f"UPDATE of_native_players SET epoch=1,last_join=registered_at WHERE uid={local_uid}")
        assert query(realm_id_query)==[public_realm]
        assert query(gateway_fingerprint_query)==[gateway_fingerprint]
        if args.fishing_history:
            assert query("SELECT floor FROM of_native_fishing_receipts WHERE source_checked AND receipt='historic-fishing'")==["8"]
            assert query("SELECT delta FROM of_native_fishing_rod_repairs WHERE instance=17")==["300"]
            query("INSERT INTO of_native_life_base SELECT uid,2,2,732 FROM of_native_fishing_receipts WHERE receipt='historic-fishing' ON CONFLICT(uid,kind) DO UPDATE SET level=2,proficiency=732")
            query(f"INSERT INTO of_native_life_base VALUES({local_uid},2,1,95) ON CONFLICT(uid,kind) DO UPDATE SET level=1,proficiency=95")
        revision=query("SELECT xmin::text FROM public.of_native_gateway_key")
        subprocess.run(direct,input=b"".join(lines),env=env,stdout=subprocess.DEVNULL,check=True,timeout=90)
        assert query("SELECT xmin::text FROM public.of_native_gateway_key")==revision
        if args.identity:
            assert query(f"SELECT last_join-registered_at FROM of_native_players WHERE uid={local_uid}") == ["0"]
        conflicting=dict(json.loads(header),public_realm_id=secrets.token_hex(16))
        conflict=subprocess.run(direct,input=json.dumps(conflicting).encode()+b"\n"+b"".join(lines[1:]),
                                env=env,capture_output=True,timeout=90)
        assert conflict.returncode and b"another advertised realm identity" in conflict.stderr
        assert query(realm_id_query)==[public_realm]
        changed_header=dict(json.loads(header),gateway_key=b64encode(secrets.token_bytes(32)).decode())
        conflict=subprocess.run(direct,input=json.dumps(changed_header).encode()+b"\n"+b"".join(lines[1:]),
                                env=env,capture_output=True,timeout=90)
        assert conflict.returncode and b"gateway key differs" in conflict.stderr
        assert query(gateway_fingerprint_query)==[gateway_fingerprint]
        assert sha256(backup.read_bytes()).hexdigest()==fingerprint
        assert query("SELECT count(*) FROM of_native_players")==["2"]
        second=dict(json.loads(header),source="9"*64)
        rejected=subprocess.run(direct,input=json.dumps(second).encode()+b"\n",env=env,capture_output=True,timeout=90)
        assert rejected.returncode and b"import requires an empty native realm" in rejected.stderr,rejected.stderr[-600:]
        assert query("SELECT count(*) FROM of_native_econ_inventory")==[str(item_count)]
        assert query("SELECT count(*) FROM of_native_imports")==["1"]
        issued_file=tmp/"issued-player.json"
        issue_cmd=[str(args.binary),"issue-profile","--nickname","历史身份名","--out",str(issued_file)]
        outcome=subprocess.run(issue_cmd,env=env,capture_output=True,check=True,timeout=15)
        issued=json.loads(issued_file.read_bytes())
        assert issued["realm"]=="overfield-local-v1" and issued["slot"]==slot
        assert "ofk_" not in outcome.stdout.decode(errors="replace") and issued["profile_key"]!=legacy_key
        if os.name=="nt":
            assert b"(I)" not in subprocess.check_output(["icacls",str(issued_file)])
        before=query(f"SELECT cardinality(key_hashes) FROM of_native_legacy_profiles WHERE uid={local_uid}")
        assert subprocess.run(issue_cmd,env=env,capture_output=True,timeout=15).returncode
        assert query(f"SELECT cardinality(key_hashes) FROM of_native_legacy_profiles WHERE uid={local_uid}")==before
        if args.battles:rust_battle_backup.verify(query,local_uid,battle_state)
        if args.operators:rust_operator_backup.verify(query,uid,local_uid,operators)
        if args.world:
            assert query(f"SELECT expires FROM of_native_campfires WHERE owner={local_uid} AND id={created.id}")==[str(created.place_time+180000)]
            # Start the restored server with one real deadline 35 seconds away.
            query(f"UPDATE of_native_campfires SET expires=(extract(epoch from now())*1000)::bigint+35000 WHERE owner={local_uid}")
            assert query(f"SELECT salt=decode('{salt.hex()}','hex') AND verifier=decode('{verifier.hex()}','hex') AND failures=1 AND verified_epoch IS NULL FROM of_native_secondary_pin WHERE uid={local_uid}")==["t"]
            assert query(f"SELECT uid FROM of_native_interval_members WHERE owner={local_uid} AND created={old_run.create_time}")==[str(uid)]
            assert query(f"SELECT supply_next FROM of_native_players WHERE uid={local_uid}")==[str(due)]
        if args.permanent:
            with closing(sqlite3.connect(state/"game.sqlite")) as old_db:
                from permanent_projection import field_history
                source=field_history(old_db,local_uid)
            def projected(table,*columns):
                return sorted(tuple(json.loads(r)) for r in query("SELECT json_build_array("+",".join(columns)+f")::text FROM of_native_{table} WHERE uid={local_uid}"))
            from base64 import b64decode
            assert projected("world_collections","item","kind","encode(payload,'hex')")==sorted((k,t,b64decode(raw).hex()) for k,t,raw in source["collections"])
            assert projected("challenges","scene","point","encode(payload,'hex')")==sorted((s,k,b64decode(raw).hex()) for s,k,raw in source["challenges"])
            assert projected("world_receipts","kind","key")==sorted(map(tuple,source["receipts"]))
            assert projected("field_counters","scene","kind","point","count")==sorted(map(tuple,source["counters"]))
            assert projected("field_activity","scene","kind","point","state","wins","started","available","chest")==sorted(map(tuple,source["activity"]))
            assert query(f"SELECT count(*) FROM of_native_permanent_codes WHERE uid={local_uid} AND code='OFFULLSAVE'")==["1"]
            for dynamic,table in [(False,"field_boxes"),(True,"field_prizes")]:
                assert projected(table,"scene","idx","template","encode(payload,'hex')","claimed","refresh")==sorted(
                    (s,k,t,b64decode(raw).hex() if raw else raw,c,n) for s,d,k,t,raw,c,n in source["boxes"] if d==dynamic)
            print("PASS migrated OFFULLSAVE collections, challenge protobufs, field activities/boxes, scoped receipts and replay guard")
        http_port,game=test_ports()
        env["OF_PLAYER_PUBLIC_ENDPOINTS"]="https://Example.TEST,https://[2001:db8::1]:8443/"
        cmd=[str(args.binary),"--resources",str(args.legacy/"resources"),"--game",f"127.0.0.1:{game}","--http",f"127.0.0.1:{http_port}"]
        with subprocess.Popen(cmd,env=env) as native:
            try:
                def local(path,body,expected):
                    with closing(http.client.HTTPConnection("127.0.0.1",http_port,timeout=20)) as h:
                        h.request("POST","/local/v1/"+path,json.dumps(body).encode(),{"Content-Type":"application/json"})
                        r=h.getresponse()
                        assert r.status==expected,(path,r.status)
                        return json.loads(r.read())
                def account(action,body):
                    return local("accounts/"+action,body,200)
                until=monotonic()+90
                while True:
                    try:
                        grant=account("login",creds)
                        break
                    except OSError:
                        if native.poll() is not None or monotonic()>until: raise
                        sleep(.08)
                bare_credentials={"slot":slot,"profile_key":legacy_key}
                with closing(http.client.HTTPConnection("127.0.0.1",http_port,timeout=10)) as h:
                    h.request("GET","/local/v1/region")
                    region=json.load(h.getresponse())
                    assert region["realm_id"]==public_realm
                    assert region["public_endpoints"]==["https://example.test:443","https://[2001:db8::1]:8443"]
                for route in (CONTENT_PATH,REALM_PATH):
                    with closing(http.client.HTTPConnection("127.0.0.1",http_port,timeout=10)) as h:
                        h.request("GET",route)
                        response=h.getresponse()
                        assert response.status==200
                        body=response.read()
                        if route==CONTENT_PATH:
                            assert body==encode_catalog(original_catalog)
                        else:
                            assert json.loads(body)["content_manifest"]==sha256(encode_catalog(original_catalog)).hexdigest()
                blocked_file=tmp/"blocked.json"
                busy=subprocess.run([str(args.binary),"export-player","--slot",slot,"--out",str(blocked_file)],env=env,capture_output=True,timeout=10)
                assert busy.returncode and b"stop the realm" in busy.stderr and not blocked_file.exists()
                assert local("sessions",issued,200)["ticket"]
                legacy_session=local("sessions",bare_credentials,200)
                bare,_,same_uid=login(game,legacy_session["ticket"])
                with closing(bare):
                    restored,view=join(bare)
                    if args.fishing_history:
                        info=call(bare,"GetLifeInfo",348,life_type=pb.LIFE_TYPE_Fishing).life_base_info
                        assert (info.level,info.proficiency_value)==(4,95)
                    if args.battles:
                        rust_battle_backup.native(bare,restored,call,battle_state)
                    if args.economy_history:
                        assert any(g.system_type==1 and any(v.buff_id==471 for v in g.buff_lst) for g in restored.player_buffs)
                        if view.data.scene_id!=100:
                            assert call(bare,"ChangeSceneChannel",787,scene_id=100,channel_label=1).status==1
                            view=next_msg(bare,MsgId.SceneDataNotice,pb.SceneDataNotice)
                        by_kind={g.type:g for g in view.data.collections}
                        assert 10100001 in by_kind[1].item_map and by_kind[1].item_map[10100001].status==pb.NotReward,(restored.scene_id,list(by_kind[1].item_map),query(f"SELECT item||':'||kind||':'||encode(payload,'hex') FROM of_native_world_collections WHERE uid={local_uid} AND item IN (10100001,10100002)"))
                        assert 10100002 in by_kind[1].item_map and by_kind[1].item_map[10100002].status==pb.Reward
                        assert call(bare,"CollectionReward",789,item_id=10100001).status==pb.StatusCode_OK
                        assert call(bare,"CollectionReward",790,item_id=10100002).status==pb.StatusCode_COLLECTION_ALREADY_REWARDED
                        assert call(bare,"CollectionReward",791,item_id=10100001).status==pb.StatusCode_COLLECTION_ALREADY_REWARDED
                        print("PASS preserved timed consumable, historical outdoor receipt, restored unpaid collection and native scene overlay")
                    if args.identity:
                        search=call(bare,"FriendSearch",401,search_args=str(public_uid))
                        assert search.status==1 and search.data.player_id==uid,search
                        assert call(bare,"FriendSearch",402,search_args=str(uid)).status!=1
                        target=call(bare,"OtherPlayerInfo",403,player_id=uid).other_info
                        assert (target.player_id,target.player_label)==(uid,public_uid),target
                        assert call(bare,"OtherPlayerInfo",404,player_id=public_uid).status!=1
                    if args.kit:
                        kit.refused(direct,env,header,b"another game server owns this realm database")
                        assert call(bare,"PlayerPing",355).status==1
                    if args.world:
                        fire_room=query(f"SELECT scene||':'||channel FROM of_native_campfires WHERE owner={local_uid} AND id={created.id}")
                        assert len(fire_room)==1,fire_room
                        map_id,channel=map(int,fire_room[0].split(':'))
                        if (view.data.scene_id,view.data.channel_label)!=(map_id,channel):
                            moved=call(bare,"ChangeSceneChannel",291,scene_id=map_id,channel_label=channel)
                            assert moved.status==1,(moved,view.data.scene_id,view.data.channel_label,map_id,channel)
                            view=next_msg(bare,MsgId.SceneDataNotice,pb.SceneDataNotice)
                        assert list(view.data.camp_fires)==[created],(view.data.scene_id,view.data.channel_label,list(view.data.camp_fires),created)
                        assert restored.sp_open_status and not restored.sp_check_status
                        assert call(bare,"SPOperate",310,operate_type=3,password="035790").sp_check_status
                        self_run=call(bare,"SelfIntervalInit",311).interval
                        assert self_run.create_time==old_run.create_time and [v.player_id for v in self_run.member]==[local_uid,uid]
                        assert call(bare,"SupplyBoxInfo",312).next_reward_time==due
                        assert next(v for v in call(bare,"ExploreInit",313).explore if v.explore_id==10101).start_time>0
                        bare.settimeout(55)
                        expired=next_msg(bare,MsgId.RemoveCampFireNotice,pb.RemoveCampFireNotice)
                        assert list(expired.camp_fire_id)==[created.id]
                        assert query(f"SELECT count(*) FROM of_native_campfires WHERE id={created.id}")==["0"]
                    assert same_uid==local_uid and get(bare,"legacy.mod").value=="original"
                binding={**bare_credentials,"username":"bound-later","password":secrets.token_urlsafe(20),"nickname":"已绑定"}
                assert local("accounts/bind",{**binding,"profile_key":"ofk_"+"a"*43},401)["error"]=="invalid_credentials"
                signed=local("accounts/bind",binding,201)
                assert signed["created"] and not signed["first_profile_required"] and signed["slot"]==slot
                assert local("accounts/bind",binding,409)["error"]=="profile_already_bound"
                bound=account("login",{k:binding[k] for k in ("username","password")})
                assert bound["slot"]==slot and not bound["first_profile_required"]
                assert query(f"SELECT name FROM of_native_players WHERE uid={local_uid}")==["已绑定"]
                ticket=account("launch",{"slot":grant["slot"],"ticket":grant["ticket"]})
                client,_,actual=login(game,ticket["ticket"],reconnect=True)
                with closing(client):
                    snapshot,scene=join(client)
                    assert (snapshot.player_id,snapshot.player_label)==(uid,public_uid)
                    assert next_msg(client, MsgId.PetWarehouseLimitNotice, pb.PetWarehouseLimitNotice).warehouse_limit==123
                    if args.fishing_history:
                        info=call(client,"GetLifeInfo",348,life_type=pb.LIFE_TYPE_Fishing).life_base_info
                        assert (info.level,info.proficiency_value)==(8,732)
                        print("PASS current cold converter, replay of pre-recovery PostgreSQL metadata, and fishing level/proficiency on normal game login")
                    assert query(f"SELECT actor FROM of_native_downed WHERE uid={actual} AND scope=0")==["101001"]
                    assert call(client,"CharacterRevive",255,character_id=101001).status==1
                    assert query(f"SELECT count(*) FROM of_native_downed WHERE uid={actual} AND scope=0")==["0"]
                    roster=call(client,"MPTeamInfo",253).team_detail
                    assert (roster.base.team_id,roster.base.team_name,roster.members.leader)==(saved_team,"归档队",actual)
                    assert set(roster.members.members)=={actual}
                    assert call(client,"TempPackSort",72)==old_bag
                    assert call(client,"DungeonEnter",73,dungeon_id=9600104,char1=101001).status==1
                    assert call(client,"TreasureBoxOpen",74,treasure_box_index=unclaimed_box,loc_type=1)==pending
                    assert call(client,"DungeonExit",75).status==1
                    gallery=call(client,"PosterIllustrationList",61)
                    assert [(v.poster_illustration_id,v.status) for v in gallery.poster_illustrations]==[(10010,pb.NotReward)]
                    assert list(call(client,"WorldLevelAchieveList",62).unlock_world_levels)==[0,1,2]
                    assert call(client,"ChangeWorldLevel",64,world_level=2).world_level==2
                    assert call(client,"ChangeWorldLevel",65,world_level=2).status==pb.StatusCode_WORLD_LEVEL_NOW_IN
                    assert call(client,"ChangeWorldLevel",66,world_level=3).status==pb.StatusCode_WORLD_LEVEL_LOCKED
                    assert call(client,"ChangeWorldLevel",67,world_level=0).status==1
                    assert list(call(client,"WorldLevelAchieveList",68).unlock_world_levels)==[0,1,2]
                    wish=call(client,"WishListByFriendId",63,player_id=uid).wish_list[0]
                    assert (wish.shop_id,wish.grid_id,wish.pool_id,wish.create_time)==(5,4,3,2)
                    assert actual==uid and snapshot.player_name==profile.player_name
                    assert [c.character_id for c in snapshot.characters]==[c.character_id for c in profile.characters]
                    assert get(client,"mod.setting").value=="含\x00值"
                    assert any(q.quest_id==100011 and q.status==1 for q in snapshot.quest_detail.quests)
                    assert any(a.area_id==101 and a.area_state==1 for a in scene.data.areas)
                    assert any(b.index==0 and not b.rewards for b in scene.data.treasure_boxes)
                    assert call(client,"Collecting",51,item_id=10800001).status==1441
                    assert not call(client,"TreasureBoxPickup",52,box_index=0,pick_index=-1,box_type=0,loc_type=0).items
                    assert call(client,"ChangeSceneChannel",53,scene_id=9999).status==1
                    assert not call(client,"GamePlayReward",54,reward_id=1003,num=1).items
                    assert call(client,"ChangeSceneChannel",70,scene_id=9999,channel_label=public_uid).status==1
                    house=next_msg(client,MsgId.SceneDataNotice,pb.SceneDataNotice).data
                    assert (house.channel_id,house.channel_label)==(uid,public_uid)
                    assert list(house.room_decor_list)==[decor]
                    assert house.scene_garden_data.garden_furniture_info_map[detail.furniture_id]==detail
                if args.identity:
                    again=account("login",creds)
                    again=account("launch",{"slot":again["slot"],"ticket":again["ticket"]})
                    owner,entry,wire=login(game,again["ticket"],reconnect=True)
                    with closing(owner):
                        main,home=join(owner)
                        assert (wire,entry.channel_id,main.player_id,main.channel_id,home.data.channel_id)==(uid,)*5
                        assert (main.player_label,main.channel_label,home.data.channel_label)==(public_uid,)*3
                    new=local("accounts/register",{"username":"post-migration","password":secrets.token_urlsafe(24),"nickname":"新成员"},201)
                    assert query("SELECT uid FROM of_native_players WHERE slot='"+new["slot"]+"'")==[str(max(local_uid,uid)+1)]
                    new_game=account("launch",{"slot":new["slot"],"ticket":new["ticket"]})
                    observer,_,observer_id=login(game,new_game["ticket"])
                    with closing(observer):
                        join(observer)
                        assert query(f"SELECT count(*) FROM of_native_identity_changes WHERE uid={observer_id}")==["0"]
                        found=call(observer,"FriendSearch",407,search_args=f" \u3000{public_uid} ")
                        assert (found.status,found.data.player_id,found.data.player_label)==(1,uid,public_uid)
                        miss=call(observer,"FriendSearch",412,search_args=f" {uid} ")
                        assert miss.status==pb.StatusCode_PLAYER_NOT_FOUND and not miss.HasField("data")
                        # A committed owner transfer with no API callback exercises the
                        # durable journal and the independent publication recovery task.
                        query("BEGIN")
                        query(f"UPDATE of_native_players SET public_label=NULL WHERE uid={uid}")
                        query(f"UPDATE of_native_players SET public_label={public_uid} WHERE uid={local_uid}")
                        query("COMMIT")
                        deadline=monotonic()+8
                        while True:
                            result=call(observer,"FriendSearch",408,search_args=str(public_uid))
                            if result.status==1 and result.data.player_id==local_uid:break
                            assert monotonic()<deadline,(result,uid,local_uid)
                            sleep(.05)
                        assert call(observer,"FriendSearch",409,search_args=str(uid)).data.player_id==uid
                        assert call(observer,"OtherPlayerInfo",410,player_id=local_uid).other_info.player_label==public_uid
                        assert query(f"SELECT count(DISTINCT revision) FROM of_native_identity_changes WHERE uid IN ({uid},{local_uid})")==["2"]
                        query("BEGIN")
                        query(f"UPDATE of_native_players SET public_label=NULL WHERE uid={local_uid}")
                        query("ROLLBACK")
                        assert call(observer,"FriendSearch",411,search_args=str(public_uid)).data.player_id==local_uid
                        assert observer_id not in (local_uid,uid)
                    print("PASS split original identities, sequential allocation, atomic public-label transfer and independent journal recovery")
            finally:
                native.terminate()
                native.wait(timeout=15)
        if args.kit:
            target="native_recovery_"+uuid4().hex
            admin("CREATE DATABASE "+target)
            stack.callback(admin,"DROP DATABASE "+target+" WITH (FORCE)")
            other=urlunsplit(urlsplit(base)._replace(path="/"+target))
            with connection(other) as recovered:
                kit.snapshot_cycle(args.binary,env,dict(env,OFSF_DATABASE_URL=other),tmp,query,recovered)
            print("PASS extracted offline kit, wrong-target guard, interrupted-import guard, repeat import, online lease isolation and PG archive restore")
    print("PASS original backup integrity, repeatable import, prior password and UID, roster, inventory, NUL-bearing preference")
    if args.identity:
        from rust_historic_uid import verify
        verify(args)


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--legacy-receipt-stream",action="store_true",help="Exercise an older intermediate snapshot that emitted archaeology receipts twice (use with --permanent)")
    parser.add_argument("--economy-history",action="store_true",help="Restore timed consumables and pre-receipt collection records from the stopped original realm")
    parser.add_argument("--fishing-history",action="store_true",help="Round-trip sealed fishing floors and repair markers, backfill a previous Rust import, and verify normal game login")
    parser.add_argument("--battles",action="store_true",help="Exercise native Boss Rush, field rewards, action codes and daily job migration")
    parser.add_argument("--binary",type=Path,default=ROOT/"target/release/of-game-server.exe")
    parser.add_argument("--legacy",type=Path,default=ROOT.parent/"OverField-Server")
    parser.add_argument("--operators",action="store_true",help="Round-trip original campaign, photo, rules, release and moderation data")
    parser.add_argument("--identity",action="store_true",help="Round-trip an original native role whose public UID differs from its wire identity")
    parser.add_argument("--permanent",action="store_true",help="Migrate a second real role after original OFFULLSAVE, comparing every field record")
    parser.add_argument("--world",action="store_true",help="Restore rift participants, live investigation timer, supply and scrypt PIN")
    parser.add_argument("--kit",type=Path,help="Run the independently extracted migration ZIP, target guards and PG restore rehearsal")
    parser.add_argument("--resource-root",action="append",type=Path,default=[])
    args=parser.parse_args()
    args.binary=args.binary.resolve()
    args.legacy=args.legacy.resolve()
    run(args)
