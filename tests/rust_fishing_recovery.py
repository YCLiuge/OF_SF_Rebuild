"""Compare stopped-realm Rust fishing recovery to r13.33 using only synthetic fixtures."""
import argparse
from contextlib import closing, ExitStack
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory
from urllib.parse import urlsplit, urlunsplit
from uuid import uuid4
from zipfile import ZipFile

from archive_retirement import connection
from archive_roundtrip import of_rebuild


def run(binary, legacy):
    of_rebuild.load_legacy(legacy)
    sys.path.insert(0,str(legacy/"tests"))
    sys.path.insert(0,str(Path(__file__).resolve().parents[1]/"tools"))
    from proto import net_pb2 as pb
    import migrate
    from test_native_save_import import synthetic
    from save_import_rod_wear import export_proof, recover_offline
    from personal_import_projection import project
    from save_import_fishing import quest_floor
    from utils.res_loader import res
    resources=legacy/"resources"
    res.load(resources)
    templates=[1006001,1006005,1006006,1006010]
    def item(iid, template, wear):
        detail=pb.ItemDetail()
        main=detail.main_item
        main.item_id=main.weapon.weapon_id=template
        main.weapon.instance_id=iid
        main.weapon.level=main.weapon.star=1
        main.weapon.durability=wear
        return detail.SerializeToString()+b"\xa0\x06\x01"  # opaque client/mod tag
    # Find an authored elevated requirement directly in the reference catalogue.
    from save_import_fishing import catch_requirements
    levels,authored,_=catch_requirements()
    qid,ids=next((q,ids) for q,ids in authored.items() if max(levels.get(i,1) for i in ids)==10)
    quest=pb.Quest(quest_id=qid,status=3)
    for cid in ids:quest.conditions.add(condition_id=cid,status=3,progress=1)
    assert quest_floor(qid,3,[(cid,3,1) for cid in ids])==10
    rawquest=quest.SerializeToString()
    base=os.environ["OFSF_DATABASE_URL"]
    dbname="fishing_test_"+uuid4().hex
    dsn=urlunsplit(urlsplit(base)._replace(path="/"+dbname))
    env=dict(os.environ,OFSF_DATABASE_URL=dsn,OFSF_RESOURCES=str(resources))
    def cmd(*args,rejected=False):
        r=subprocess.run([str(binary),*map(str,args)],env=env,capture_output=True,timeout=40)
        if rejected:
            assert r.returncode,(args,r.stdout)
            return
        assert r.returncode==0,(args,r.stderr.decode(errors="replace"))
        return json.loads(r.stdout)
    with ExitStack() as stack:
        root=Path(stack.enter_context(TemporaryDirectory()))
        realm=root/"realm"
        realm.mkdir()
        snap=synthetic()
        main=snap["decoded"]["main"]["frames"][0]["decoded"]
        main["player_label"]=123456
        # Complete authenticated weapon page contains a worn bound rod and spare rods.
        main["characters"][0]["character_appearance"]={"fishing_rod_instance_id":"200001"}
        snap["decoded"].pop("pack")
        snap["decoded"]["weapons"]={"name":"GetWeaponRsp","frames":[{"ok":True,"decoded":{"status":1,"weapons":[
            {"weapon_id":template,"instance_id":str(200001+i),"level":1,"star":1,"durability":wear}
            for i,(template,wear) in enumerate(zip(templates,[900,1250,1450,1350]))]}}]}
        snapshot=root/"snapshot.json"
        snapshot.write_text(json.dumps(snap),encoding="utf8")
        proof_path=root/"proof.json"
        evidence=export_proof(snapshot,resources)
        assert len(evidence["rods"])==4
        assert cmd("fishing-rod-proof","--source",root,"--out",proof_path)=={"rods":4}
        assert json.loads(proof_path.read_bytes())==evidence
        cmd("fishing-rod-proof","--source",root,"--out",proof_path,rejected=True)
        zipped=root/"single.zip"
        with ZipFile(zipped,"w") as z:z.write(snapshot,"nested/snapshot.json")
        second=root/"proof2.json"
        cmd("fishing-rod-proof","--source",zipped,"--out",second)
        assert json.loads(second.read_bytes())==evidence
        from private_dungeons import _table
        # Proof generation fingerprints starter tools even if a modern live
        # import would deduct pristine gear already granted by this realm.
        complete=snap["decoded"]["weapons"]["frames"][0]["decoded"]["weapons"][0]
        complete["durability"]=_table("Weapon","weapon")[templates[0]]["durability"]
        snapshot.write_text(json.dumps(snap),encoding="utf8")
        pristine=root/"pristine.json"
        cmd("fishing-rod-proof","--source",snapshot,"--out",pristine)
        assert json.loads(pristine.read_bytes())==export_proof(snapshot,resources)
        with closing(sqlite3.connect(realm/"identity.sqlite3")) as old:
            old.execute("CREATE TABLE synthetic_identity(slot TEXT)")
        with closing(sqlite3.connect(realm/"game.sqlite")) as old,old:
            old.executescript("""
                CREATE TABLE realm_public_uids(player_id INTEGER,uid INTEGER);
                CREATE TABLE private_slots(slot TEXT,player_id INTEGER);
                CREATE TABLE private_import_receipt(slot TEXT,player INTEGER,id TEXT,counts TEXT,state TEXT,sealed INTEGER);
                CREATE TABLE items_s(player_id INTEGER,instance_id INTEGER,item_detail_blob BLOB);
                CREATE TABLE player_kv(player_id INTEGER,ns TEXT,k TEXT,v BLOB,PRIMARY KEY(player_id,ns,k));
                CREATE TABLE quests(player_id INTEGER,quest_id INTEGER,quest_blob BLOB);
                INSERT INTO realm_public_uids VALUES(9,123456);
                INSERT INTO private_slots VALUES('s',9);
                INSERT INTO private_import_receipt VALUES('s',9,'r','{"装备":4}','applied',1);
            """)
            old.execute("INSERT INTO quests VALUES(9,?,?)",(qid,rawquest))
            old.executemany("INSERT INTO items_s VALUES(9,?,?)",[(i,item(i,t,100)) for i,t in enumerate(templates,11)])
        before=root/"before.zip"
        migrate.backup(realm,before)
        with closing(sqlite3.connect(realm/"game.sqlite")) as old,old:
            old.execute("DELETE FROM items_s WHERE instance_id=12")
            old.execute("UPDATE items_s SET item_detail_blob=? WHERE instance_id=14",(item(14,templates[-1],0),))
            old.execute("INSERT INTO items_s VALUES(9,15,?)",(item(15,templates[1],50),))
            old.execute("INSERT INTO player_kv VALUES(9,'import_rod_wear_v1','r:13','1350')")
            projection=project(None,old,"s")
            assert projection["fishing_recovery"]=={"floor":10,"rods":[[13,1350]]}
            assert not old.execute("SELECT 1 FROM player_kv WHERE ns='import_fishing'").fetchall()
            current=list(old.execute("SELECT instance_id,item_detail_blob FROM items_s"))
        preview=recover_offline(realm,resources,proof_path,before)
        assert len(preview["changes"])==2 and preview["skipped"]==preview["already_applied"]==1
        admin=stack.enter_context(connection(base))
        admin("CREATE DATABASE "+dbname)
        stack.callback(admin,"DROP DATABASE "+dbname)
        sql=stack.enter_context(connection(dsn))
        # Mirror the production column types and PKs. This fixture also exercises
        # a previous Rust schema with no fishing maintenance metadata installed.
        sql("""
          CREATE TABLE of_native_players(uid bigint PRIMARY KEY,slot text,source_local_uid bigint,public_label bigint,main_snapshot bytea);
          CREATE TABLE of_native_personal_receipts(uid bigint PRIMARY KEY,id text,counts jsonb,state text,sealed boolean);
          CREATE TABLE of_native_econ_items(uid bigint,instance boolean,item_key bigint,payload bytea,PRIMARY KEY(uid,instance,item_key));
          CREATE TABLE of_native_journal_quests(uid bigint,quest bigint,payload bytea);
          CREATE TABLE of_native_import_quest_history(uid bigint,quest bigint,payload bytea);
          CREATE TABLE of_native_life_base(uid bigint,kind integer,level bigint,proficiency bigint,PRIMARY KEY(uid,kind));
          INSERT INTO of_native_players VALUES(90,'s',9,123456,NULL);
          INSERT INTO of_native_personal_receipts VALUES(90,'r','{"装备":4}','applied',true);
          INSERT INTO of_native_life_base VALUES(90,2,1,735),(90,1,2,200);
        """)
        sql(f"INSERT INTO of_native_import_quest_history VALUES(90,{qid},decode('{rawquest.hex()}','hex'))")
        for i,raw in current:sql(f"INSERT INTO of_native_econ_items VALUES(90,true,{i},decode('{raw.hex()}','hex'))")
        level=["recover-fishing-level","--uid","123456"]
        rods=["recover-fishing-rods","--proof",proof_path,"--before",before]
        sql("SELECT pg_advisory_lock(6177445104)")
        cmd(*level,"--apply",rejected=True)
        sql("SELECT pg_advisory_unlock(6177445104)")
        assert cmd(*level)=={"previous":1,"confirmed_minimum":10,"result":1}
        assert cmd(*level,"--apply")=={"previous":1,"confirmed_minimum":10,"result":10}
        assert cmd(*level,"--apply")=={"previous":10,"confirmed_minimum":10,"result":10}
        assert sql("SELECT proficiency FROM of_native_life_base WHERE uid=90 AND kind=2")==["735"]
        cmd(*rods,"--apply",rejected=True)
        sql("UPDATE of_native_fishing_receipts SET source_checked=true WHERE uid=90; INSERT INTO of_native_fishing_rod_repairs VALUES(90,'r',13,1350)")
        assert cmd(*rods)==cmd(*rods)==preview
        wrong=dict(evidence,digest="0"*64)
        proof_path.write_text(json.dumps(wrong),encoding="utf8")
        cmd(*rods,"--apply",rejected=True)
        proof_path.write_text(json.dumps(evidence),encoding="utf8")
        sql("""CREATE FUNCTION reject_14() RETURNS trigger AS $$ BEGIN IF OLD.item_key=14 THEN RAISE EXCEPTION 'synthetic'; END IF; RETURN NEW; END $$ LANGUAGE plpgsql;
               CREATE TRIGGER reject_partial BEFORE UPDATE ON of_native_econ_items FOR EACH ROW EXECUTE FUNCTION reject_14();""")
        cmd(*rods,"--apply",rejected=True)
        sql("DROP TRIGGER reject_partial ON of_native_econ_items")
        assert cmd(*rods)==preview
        assert cmd(*rods,"--apply")==recover_offline(realm,resources,proof_path,before,apply=True)
        assert cmd(*rods,"--apply")==recover_offline(realm,resources,proof_path,before,apply=True)
        raws=[bytes.fromhex(raw) for raw in sql("SELECT encode(payload,'hex') FROM of_native_econ_items ORDER BY item_key")]
        assert all(b"\xa0\x06\x01" in raw for raw in raws)
        assert [pb.ItemDetail.FromString(raw).main_item.weapon.durability for raw in raws]==[900,100,1250,50]
    print("PASS original proof parity, archive receipt and fingerprint, elevated historical quests, preview, exclusive lease, atomic rollback, prior and repeated repair, retained mod fields and discarded gear")


if __name__=="__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("--binary",type=Path,required=True)
    parser.add_argument("--legacy",type=Path,required=True)
    args=parser.parse_args()
    run(args.binary.resolve(),args.legacy.resolve())
