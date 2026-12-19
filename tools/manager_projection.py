"""Project operator records from copies of the original SQLite stores."""
from base64 import b64encode
from collections import defaultdict
from dataclasses import asdict
from hashlib import sha256
import json
from zipfile import ZipFile


def rows(db,table,columns,where="",args=()):
    if db.execute("SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?",(table,)).fetchone():
        yield from db.execute(f"SELECT {columns} FROM {table} {where}",args)


def binary(b):
    return b64encode(b).decode("ascii")


def entries(auth,game,archive):
    from realm_rules import RealmRules
    from realm_resource_versions import validate
    for raw, in rows(auth,"realm_rules","settings","WHERE id=1"):
        yield "rules",asdict(RealmRules(**json.loads(raw)).validated())
    totals=dict(rows(game,"pc_redeem_totals","code,uses"))
    columns={r[1] for r in auth.execute("PRAGMA table_info(realm_reward_codes)")}
    kind="kind" if "kind" in columns else "'redemption'"
    for c,k,q,e,r,on in rows(auth,"realm_reward_codes","code,"+kind+",quota,expiry,rewards,enabled"):
        yield "code",[c,k,q,e,r,bool(on),totals.get(c,0)]
    for i,key,scope,raw,issued,n in rows(auth,"realm_mail_batches","id,request_id,scope,payload,issued,recipients","ORDER BY id"):
        payload=json.loads(raw)
        payload["rewards"]=[dict(item=t,quantity=n) for t,n in payload["rewards"]]
        yield "mail",[i,key,scope,payload,issued,n]
    for k,b in rows(auth,"resource_deltas","release,delta"):
        validate(k,b)
        yield "delta",[k,binary(b)]
    for k, in rows(auth,"resource_selection","release","WHERE id=1"):
        yield "resource",k
    for row in rows(game,"realm_reports","id,reporter,target,category,channel,content,reason,photo,created,resolved","ORDER BY id"):
        yield "report",row
    for row in rows(auth,"realm_notices","id,title,content,published,active","ORDER BY id"):
        yield "notice",row
    for i,p,d,w,h,b in rows(auth,"realm_notice_images","i.notice_id,i.position,i.digest,a.width,a.height,a.data",
                              "i JOIN realm_notice_assets a USING(digest) ORDER BY i.notice_id,i.position"):
        if sha256(b).hexdigest()!=d:
            raise ValueError("Notice image content does not match its recorded digest")
        yield "image",[i,p,d,w,h,binary(b)]
    for row in rows(game,"gm_audit","stamp,actor,via,verb,outcome,detail","ORDER BY seq"):
        yield "audit",row
    for version,digest,name,size,notes,stamp in rows(auth,"realm_release","version,sha256,filename,size,notes,published","WHERE id=1"):
        visibility=next(rows(auth,"realm_release_visibility","visible","WHERE id=1"),(True,))[0]
        with ZipFile(archive) as z:
            member="data/release-files/"+digest
            if member not in z.namelist():
                if visibility:
                    raise ValueError("Active client package is missing from this backup. Bundle its original file or withdraw it in a stopped source copy.")
                continue
            hash_=sha256();total=0
            with z.open(member) as src:
                for seq,chunk in enumerate(iter(lambda:src.read(1024*1024),b"")):
                    hash_.update(chunk);total+=len(chunk)
                    yield "release_chunk",[digest,seq,binary(chunk)]
            if total!=size or hash_.hexdigest()!=digest:
                raise ValueError("Published client package content differs from its release record")
        yield "release",[digest,name,version,notes,size,stamp,bool(visibility)]


def role(auth,game,slot,pid):
    from utils import db as olddb
    from private_bless_tree import layout
    claims=defaultdict(list)
    for tree,raw in rows(game,"bless_tree","def_id,tree_blob","WHERE player_id=?",(pid,)):
        claims[(0,tree)]=olddb._load_saved_data(raw)
    for key,raw in rows(game,"player_kv","k,v","WHERE player_id=? AND ns='blessing_cycle'",(pid,)):
        cycle,tree=map(int,key.split(":"))
        claims[(cycle,tree)]=json.loads(raw)
    return {
        "codes":[k for k, in rows(game,"claimed_rewards","key","WHERE player_id=? AND system='reward_code'",(pid,))],
        "recipients":[b for b, in rows(auth,"realm_mail_recipients","batch","WHERE slot=?",(slot,))],
        "cursor":next(rows(game,"realm_mail_cursor","last_batch","WHERE player_id=?",(pid,)),(None,))[0],
        "blessings":[[t,c,n] for (c,t),nodes in claims.items() for n in dict.fromkeys(nodes) if n in layout(t)],
        "gm":bool(next(rows(game,"gm_grants","generation","WHERE slot=?",(slot,)),None)),
        "denials":list(rows(game,"gm_denials","day,via,attempts","WHERE player=?",(pid,))),
        "photo_quota":next(rows(game,"realm_photo_quotas","extra,day,used","WHERE player=?",(pid,)),None),
    }


def photos(game,pid,uid):
    from proto import net_pb2 as pb
    from photo_media import dimensions
    for code,scope,posted,name,title,t1,t2,t3,snapshot,fp,likes,saves,downloads,image in rows(
            game,"realm_photos","p.code,p.activity,p.posted,p.name,p.title,p.tag1,p.tag2,p.tag3,p.snapshot,p.fingerprint,p.likes,p.saves,p.downloads,m.file",
            "p LEFT JOIN realm_photo_media m USING(code) WHERE p.owner=? ORDER BY p.code",(pid,)):
        activity,_,cycle=str(scope).partition("@")
        view=pb.PhotoDetailInfo.FromString(snapshot)
        view.player_id=view.player_label=uid
        if image is None:
            raise ValueError("Published photo record has no corresponding image")
        dimensions(image)
        yield "photo",[code,uid,int(activity),int(cycle or 0),posted,name,title,t1,t2,t3,binary(view.SerializeToString()),binary(fp),likes,saves,downloads,binary(image)]
    for code,liked,saved in rows(game,"realm_photo_marks","code,liked,saved","WHERE player=?",(pid,)):
        yield "photo_mark",[code,uid,bool(liked),bool(saved)]
