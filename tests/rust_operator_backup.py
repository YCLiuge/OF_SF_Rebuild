"""Create an isolated original operator state and reconcile IDs, ownership, bytes and receipts after import."""
from contextlib import closing
from hashlib import sha256
import io,json,pickle,sqlite3
from pathlib import Path
from uuid import uuid4
from zipfile import ZipFile,ZIP_DEFLATED


def prepare(args,state,identity,uid,viewer,public_uid=None):
    import realm_codes,realm_gm,realm_mail,realm_reports
    from realm_maintenance import Maintenance
    from realm_resource_versions import catalog_files,validate
    from test_native_photos import WEBP
    from test_realm_maintenance import Tests
    from local_game_service import pb
    from utils import db as old
    m=Maintenance(identity)
    image=state.parent/"bulletin.png";image.write_bytes(Tests.png(199))
    notice=m.announce("迁移样本","公告保持原貌",[image])
    release=state.parent/"migration-client.zip";release.write_bytes(b"publisher\x00"*113577)
    digest=sha256(release.read_bytes()).hexdigest()
    m.publish(release,"7.9.1",digest,"保留公告版本")
    gm=realm_gm.operator(state,"grant",uid=public_uid or uid)
    assert gm["granted"]
    realm_codes.manage(state,"codes.issue",dict(code="TRANSFER",kind="inherit",quota=3,rewards=[dict(item=101,quantity=5)]))
    batch=realm_mail.send(state,dict(request_id=str(uuid4()),scope="account",username="imported-role",title="旧服附件",sender="资料员",body="保留已读游标",days=30,rewards=[dict(item=102,quantity=7)]))
    packs={}
    with closing(sqlite3.connect(identity.path)) as a, a:
        a.execute("INSERT OR REPLACE INTO realm_rules VALUES(1,?)",(json.dumps(dict(world_max=12345,game_connections=207)),))
        a.execute("CREATE TABLE IF NOT EXISTS private_event_config(id INTEGER PRIMARY KEY,settings TEXT NOT NULL)")
        a.execute("INSERT OR REPLACE INTO private_event_config VALUES(1,?)",(json.dumps(dict(events=[],blessings=[dict(id=101,enabled=True,opens_at="2020-01-01 00:00:00",closes_at="2099-12-31 23:59:59")])),))
        if args.resource_root:
            for version in ("2026-11-07-22-39-35","2026-11-25-19-54-41"):
                buffer=io.BytesIO()
                with ZipFile(buffer,"w",ZIP_DEFLATED) as z:
                    for name,expected in catalog_files(version).items():
                        key=Path(name).stem
                        candidates=(p for root in args.resource_root for p in (root/".of-plaza-stock"/name,root/name,root/"launcher_Data/yoo/DefaultPackage/ManifestFiles"/name,root/"launcher_Data/yoo/DefaultPackage/CacheFiles"/key[:2]/key/"__data"))
                        raw=next((b for p in candidates if p.is_file() and sha256(b:=p.read_bytes()).hexdigest()==expected),None)
                        assert raw is not None,name
                        z.writestr(name,raw)
                data=buffer.getvalue();validate(version,data)
                packs[version]=sha256(data).hexdigest()
                a.execute("INSERT INTO resource_deltas VALUES(?,?)",(version,data))
            a.execute("INSERT OR REPLACE INTO resource_selection VALUES(1,?)",(version,))
    with closing(sqlite3.connect(state/"game.sqlite")) as g,g:
        g.execute("INSERT INTO pc_redeem_totals VALUES('TRANSFER',1)")
        g.executemany("INSERT OR IGNORE INTO claimed_rewards(player_id,system,key) VALUES(?,'reward_code',?)",[(uid,"TRANSFER"),(viewer,"OFALLITEMS")])
        g.execute("INSERT OR REPLACE INTO realm_mail_cursor VALUES(?,?)",(uid,batch["id"]))
        g.execute("INSERT OR REPLACE INTO bless_tree VALUES(?,?,?)",(uid,101,pickle.dumps([11,99999,11])))
        g.execute("INSERT OR REPLACE INTO player_kv VALUES(?,'blessing_cycle','5:101','[11,20]')",(uid,))
        snap=pb.PhotoDetailInfo(player_id=uid,player_name="旧服作者",player_label=uid,head=200,badge=5010,status=1)
        g.execute("INSERT INTO realm_photos(code,owner,activity,posted,name,title,tag1,tag2,tag3,snapshot,fingerprint,likes,saves,downloads) VALUES(72,?,'8000@5',1234567890,'旧服作者','合影','照片','','',?,?,1,1,4)",(uid,snap.SerializeToString(),sha256(b"snapshot").digest()))
        g.execute("INSERT INTO realm_photo_media VALUES(72,?)",(WEBP,))
        g.execute("INSERT INTO realm_photo_marks VALUES(72,?,1,1)",(viewer,))
        g.execute("INSERT INTO realm_photo_quotas VALUES(?,5,'2026-03-01',2)",(uid,))
        realm_reports.setup(g)
        g.execute("INSERT INTO realm_reports VALUES(90,?,?,1,0,'','旧举报',72,12345,1)",(viewer,uid))
        permanent=[r[0] for r in g.execute("SELECT key FROM claimed_rewards WHERE player_id=? AND system='reward_code' AND key IN ('OFALLITEMS','OFFULLSAVE') ORDER BY key",(viewer,))]
    return dict(notice=notice,digest=digest,release=release.read_bytes(),image=image.read_bytes(),photo=WEBP,packs=packs,batch=batch["id"],permanent=permanent)


def verify(query,uid,viewer,s):
    assert query("SELECT used||':'||kind FROM of_native_codes WHERE code='TRANSFER'")==["1:inherit"]
    assert query(f"SELECT code FROM of_native_code_claim WHERE uid={uid}")==["TRANSFER"]
    assert query(f"SELECT code FROM of_native_permanent_codes WHERE uid={viewer} ORDER BY code")==s["permanent"]
    assert query(f"SELECT (SELECT batch FROM of_native_mail_recipients WHERE uid={uid})=(SELECT last_batch FROM of_native_mail_cursor WHERE uid={uid})")==["t"]
    assert query(f"SELECT payload::json->'rewards'->0->>'quantity' FROM of_native_mail_batches WHERE id={s['batch']}")==["7"]
    assert query(f"SELECT string_agg(cycle||':'||node,',' ORDER BY cycle,seq) FROM of_native_bless_nodes WHERE uid={uid}")==["0:11,5:11,5:20"]
    assert query(f"SELECT EXISTS(SELECT FROM of_native_gm WHERE uid={uid})")==["t"]
    assert query("SELECT (settings::json->>'world_max') FROM of_native_rules")==["12345"]
    assert query("SELECT lim FROM of_native_capacity")==["207"]
    assert query(f"SELECT owner||':'||cycle||':'||likes||':'||saves||':'||downloads FROM of_native_photos WHERE code=72")==[f"{uid}:5:1:1:4"]
    assert query(f"SELECT uid FROM of_native_photo_marks WHERE code=72 AND liked AND saved")==[str(viewer)]
    assert query(f"SELECT extra||':'||used FROM of_native_photo_quota WHERE uid={uid}")==["5:2"]
    assert query(f"SELECT encode(image,'hex') FROM of_native_photo_media WHERE code=72")==[s["photo"].hex()]
    assert query(f"SELECT photo FROM of_native_reports WHERE id=90 AND resolved")==["72"]
    assert query("SELECT digest FROM of_native_release WHERE visible")==[s["digest"]]
    assert sha256(b''.join(bytes.fromhex(row) for row in query("SELECT encode(data,'hex') FROM of_native_release_chunks ORDER BY chunk"))).hexdigest()==s["digest"]
    assert query(f"SELECT digest FROM of_native_notice_images WHERE notice_id={s['notice']}")==[sha256(s["image"]).hexdigest()]
    for release,digest in s["packs"].items():
        assert query(f"SELECT encode(sha256(archive),'hex') FROM of_native_resource_deltas WHERE release='{release}'")==[digest]
    print("PASS original operator archive: issued codes and claims, mail audience/cursor, old/cycled blessing nodes, photo bytes and foreign marks, release chunks, notices, GM and rules; original resource delta count",len(s["packs"]))
