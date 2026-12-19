"""A stopped original account with a pending preview or unsealed personal save can still apply/undo after migration."""
from contextlib import closing
from copy import deepcopy
from hashlib import sha256
from http.client import HTTPConnection
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory


def verify(port,game,sql,serving,legacy,server,env):
    import migrate
    from archive_retirement import ROOT
    from save_import_data import project
    from test_native_save_import import synthetic,world
    from test_game_realm import login,join
    from test_native_gacha import call
    from test_online_identity import attempt
    from rust_personal_assets import enrich
    data=project(synthetic());data["identity"]["public_label"]=data["identity"].pop("uid")
    enrich(data)
    def account(i):return {"username":"cold_person_"+str(i),"password":"temporary-test-password","nickname":"旧服账户"+str(i)}
    def post(port,name,payload,code=200):
        with closing(HTTPConnection("127.0.0.1",port,timeout=90)) as c:
            c.request("POST","/local/v1/accounts/"+name,json.dumps(payload).encode(),{"Content-Type":"application/json"})
            r=c.getresponse();v=json.loads(r.read());assert r.status==code,(name,r.status,code,v);return v
    with TemporaryDirectory(prefix="personal-recovery-") as tmp:
        root=Path(tmp);state=root/"old";state.mkdir()
        with world(state,legacy/"resources") as (original,_):
            regs=[];previews=[]
            for i in range(3):
                reg=post(original,"register",account(i),201);regs.append(reg)
                d=deepcopy(data);d["identity"]={"public_label":4000000000+i,"nickname":"续写存档"+str(i)}
                pre=post(original,"import-preview",{"import_ticket":reg["import_ticket"],"data":d});assert pre["eligible"];previews.append(pre)
                if i!=1:post(original,"import-apply",{"import_ticket":reg["import_ticket"],"preview_id":pre["preview_id"]})
        with closing(sqlite3.connect(state/"game.sqlite")) as edited:
            with edited:
                edited.execute("UPDATE players SET level=29 WHERE player_id=(SELECT player_id FROM private_slots WHERE slot=?)",(regs[2]["slot"],))
        # Bind a synthetic SDK identity through the original operator and carry its opaque salt/hash through cold storage.
        from local_identity import LocalIdentity
        from online_identity import bind
        profile=root/"operator-profile.json";key="ofk_"+"A"*43;subject="synthetic-cold-owner"
        profile.write_text(json.dumps(dict(realm="overfield-local-v1",slot=regs[0]["slot"],profile_key=key)),encoding="utf8")
        with closing(sqlite3.connect(state/"identity.sqlite3")) as authdb, authdb:
            authdb.execute("UPDATE profiles SET secret_hash=? WHERE slot=?",(sha256(key.encode()).digest(),regs[0]["slot"]))
            authdb.execute("CREATE TABLE IF NOT EXISTS issued_game_keys(key_hash BLOB PRIMARY KEY,slot TEXT NOT NULL REFERENCES profiles(slot)) WITHOUT ROWID")
            authdb.execute("INSERT INTO issued_game_keys VALUES(?,?)",(sha256(("ofk_"+"B"*43).encode()).digest(),regs[0]["slot"]))
        bind(LocalIdentity(state/"identity.sqlite3"),profile,subject)
        with closing(sqlite3.connect(state/"identity.sqlite3")) as authdb:
            old_salt=authdb.execute("SELECT salt FROM online_salt").fetchone()[0].hex()
            old_hash=authdb.execute("SELECT subject_hash FROM online_bindings").fetchone()[0].hex()
        def operator(action,subject,success,path=profile):
            p=subprocess.run([str(server),action,str(path)],input=subject+"\n",capture_output=True,text=True,env=env,timeout=20)
            assert (p.returncode==0)==success,(action,p.returncode,p.stderr)
            assert subject not in p.stdout+p.stderr
        archive=root/"source.zip";migrate.backup(state,archive)
        sha=sha256(archive.read_bytes()).digest()
        args=[sys.executable,"-B",str(ROOT/"tools/import_native_backup.py"),"--backup",str(archive),"--legacy",str(legacy),"--binary",str(server)]
        subprocess.run(args,env=env,timeout=150,check=True);assert sha256(archive.read_bytes()).digest()==sha
        with serving():
            assert sql("SELECT encode(salt,'hex') FROM of_native_sdk_salt")==[old_salt]
            assert sql("SELECT encode(subject,'hex') FROM of_native_sdk_bindings")==[old_hash]
            operator("--unbind-sdk",subject,False)
            # A raw issuer token must remain disabled in the ordinary production configuration.
            attempt(game,subject,"synthetic-disabled-token")
            post(port,"import-undo",{"import_ticket":regs[0]["import_ticket"]},401)
            first=post(port,"login",account(0));auth={"import_ticket":first["import_ticket"]}
            fetch=lambda:sql(f"SELECT uid FROM of_native_players WHERE slot='{first['slot']}'")[0]
            uid=int(fetch());assert sql(f"SELECT state||':'||sealed FROM of_native_personal_receipts WHERE uid={uid}")==["applied:false"]
            assert sql(f"SELECT level FROM of_native_players WHERE uid={uid}")==["20"]
            undo=post(port,"import-undo",auth);assert undo["identity"]["nickname"]==account(0)["nickname"]
            assert post(port,"import-undo",auth)==undo
            assert sql(f"SELECT level FROM of_native_players WHERE uid={uid}")==["10"]
            dirty=post(port,"login",account(2));blocked={"import_ticket":dirty["import_ticket"]}
            assert post(port,"import-undo",blocked,409)["error"]=="import_progress_changed"
            sql(f"UPDATE of_native_players SET level=20 WHERE slot='{dirty['slot']}'")
            assert post(port,"import-undo",blocked)["identity"]["nickname"]==account(2)["nickname"]
            two=post(port,"login",account(1));authority={"import_ticket":two["import_ticket"]}
            applied=post(port,"import-apply",{**authority,"preview_id":previews[1]["preview_id"]})
            assert applied["identity"]["uid"]==4000000001 and applied["counts"]==previews[1]["counts"]
            game_ticket=post(port,"launch",{"ticket":two["ticket"],"slot":two["slot"]})
            sock,_,_=login(game,game_ticket["ticket"])
            with closing(sock):
                m,_=join(sock);assert (m.level,m.exp,m.player_label,m.player_name)==(20,322,4000000001,"续写存档1")
                post(port,"import-undo",authority,409)
                unrecruited={401001,302002,403001,101002,402003}
                assert unrecruited.isdisjoint(c.character_id for c in m.characters)
                assert unrecruited.isdisjoint(call(sock,"GetCollectItemIds",773).item_ids)
        operator("--bind-sdk",subject,True)
        operator("--bind-sdk","unrelated-subject",False)
        wrong=root/"wrong.json";body=json.loads(profile.read_text(encoding="utf8"));body["profile_key"]="ofk_"+"B"*43;wrong.write_text(json.dumps(body),encoding="utf8")
        operator("--unbind-sdk",subject,False,wrong)
        operator("--unbind-sdk",subject,True);assert not sql("SELECT uid FROM of_native_sdk_bindings")
        operator("--bind-sdk",subject,True);assert sql("SELECT encode(subject,'hex') FROM of_native_sdk_bindings")==[old_hash]
    print("PASS original unsealed journal, pending preview and roster, dirty undo refusal, cold SDK mapping, offline-only proof-checked bind and unbind")
