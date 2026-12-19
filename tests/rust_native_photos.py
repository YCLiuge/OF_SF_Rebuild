"""Seven stock photo requests, two real TLS players, public media, operator moderation, and PostgreSQL."""
from contextlib import closing
from http.client import HTTPConnection
import struct
from rust_native_tls import ROOT,connection,http_json


def exercise(op,owner,worker,player,other,password,tls,http,old,entered,pb,encode,receive,dsn):
    from test_native_photos import WEBP
    def call(peer,msg,req,rsp,seq):
        peer.stream.sendall(encode(msg,req.SerializeToString(),seq))
        for _ in range(256):
            h,b=receive(peer.stream)
            if h.msg_id==msg+1:return rsp.FromString(b)
        raise AssertionError(msg)
    def media(code,method="GET",prefix=""):
        with tls.open(http) as sock,closing(HTTPConnection("localhost",timeout=12)) as c:
            c.sock=sock;c.request(method,"/private/photos/"+prefix+str(code))
            r=c.getresponse();return r.status,r.read(),r.getheader("Content-Type"),r.getheader("Content-Length")
    def search(peer,tab,seq,**kw):
        return call(peer,2555,pb.PhotoShareSearchReq(search_type=tab,**kw),pb.PhotoShareSearchRsp,seq)
    def upload(title,seq,**kw):
        return call(player,2551,pb.UploadPhotoShareReq(title=title,**kw),pb.UploadPhotoShareRsp,seq)
    def detail(peer,code):
        return call(peer,2557,pb.PhotoShareDetailReq(code=code),pb.PhotoShareDetailRsp,4075)
    def mark(peer,code,kind,seq):
        return call(peer,2559,pb.OperatePhotoShareReq(code=code,operate_type=kind),pb.OperatePhotoShareRsp,seq)
    def grid(seq):
        return call(player,2563,pb.PhotoSharePaymentAddUploadGridReq(),pb.PhotoSharePaymentAddUploadGridRsp,seq)
    outfit=4011023
    color=pb.PosColor(pos=1,red=251,green=37,blue=98)
    def item(peer,id):
        with connection(dsn) as query:
            raw=query(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory WHERE uid={peer.player_id} AND NOT instance AND item_key={id}")
        return pb.ItemDetail.FromString(bytes.fromhex(raw[0]))
    def wear(peer):
        baseline=pb.PlayerMainDataRsp.FromString((ROOT/"crates/game-server/content/starter-main.pb").read_bytes())
        preset=next(c for c in baseline.characters if c.character_id==101001).outfit_presets[0]
        preset.clothes=outfit
        assert call(peer,1657,pb.OutfitPresetUpdateReq(char_id=101001,preset=preset),pb.OutfitPresetUpdateRsp,4171).status==1
        assert call(peer,1659,pb.OutfitPresetSwitchReq(char_id=101001,use_preset_index=0),pb.OutfitPresetSwitchRsp,4172).status==1
    def preexisting_dye():
        stored=item(player,outfit)
        dst=stored.main_item.outfit.dye_schemes[0]
        del dst.colors[:]
        dst.colors.add().CopyFrom(color)
        blob=stored.SerializeToString().hex()
        with connection(dsn) as query:
            query(f"INSERT INTO of_native_econ_items(uid,instance,item_key,payload) VALUES({player.player_id},false,{outfit},decode('{blob}','hex')) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload")
    preexisting_dye()
    wear(player)
    assert upload("broken",4050,file=b"bad").status==3
    custom=WEBP+b"EXIF"+struct.pack("<I",4)+b"meta"
    custom=custom[:4]+struct.pack("<I",len(custom)-8)+custom[8:]
    first=upload("旧服照片",4051,file=custom,tag1="标签")
    assert first.status==1 and first.info.player_id==player.player_id and first.info.character_id and first.info.badge
    source=next(c for c in first.info.outfits if c.outfit_id==outfit)
    assert list(source.dye_schemes.colors)==[color]
    code=first.info.code
    assert first==upload("旧服照片",4051,file=custom,tag1="标签")
    assert upload("旧服照片",4052,file=custom,tag1="标签").info.code==code
    assert media(code)==(200,WEBP,"image/webp",str(len(WEBP)))
    for method in ("GET","HEAD"):
        with closing(HTTPConnection("127.0.0.1",http,timeout=10)) as conn:
            conn.request(method,"/private-game/photos/"+str(code));r=conn.getresponse()
            assert r.status==200 and r.read()==(WEBP if method=="GET" else b"")
    assert media(code,"HEAD","thumb/")== (200,b"","image/webp",str(len(WEBP)))
    u=search(player,7,4053)
    assert u.status==1 and u.total_num==1 and u.today_upload_limit==19 and u.photos[0].code==code,u
    assert grid(4054).status==1 and grid(4054).status==1
    assert search(player,7,4055).upload_max_num==u.upload_max_num+5
    assert op("accounts.items.mutate",dict(account_ref=old_slot(op,owner,player),action="grant",items=[dict(item=102,quantity=100)]),token=owner)[0]==200
    q=pb.ChangePhotoShareTitleReq(code=code,title="新区服",tag2="星海")
    renamed=call(player,2553,q,pb.ChangePhotoShareTitleRsp,4056)
    assert renamed.status==1 and renamed==call(player,2553,q,pb.ChangePhotoShareTitleRsp,4056)
    assert search(player,4,4057,text_type=1,text="星海").photos[0].title=="新区服"
    with tls.open(http) as channel:
        code_,login=http_json(channel,"POST","/local/v1/accounts/login",dict(username="another-player",password=password))
        assert code_==200
    with old.connect(old.reserve(other["slot"],login["ticket"])) as viewer:
        entered(viewer)
        wear(viewer)
        assert call(viewer,2553,q,pb.ChangePhotoShareTitleRsp,4058).status==2
        assert mark(viewer,code,5,4059).status==2 and mark(player,code,3,4060).status==3
        assert mark(viewer,code,1,4061).status==mark(viewer,code,3,4062).status==1
        assert mark(viewer,code,1,4063).status==1
        snap=detail(viewer,code).info
        assert snap.likes_total==snap.favorite_total==1 and snap.likes_status and snap.favorite_status
        assert search(viewer,6,4064).photos[0].code==code
        assert call(viewer,2561,pb.PhotoShareCopyFashionDyeReq(code=code),pb.PhotoShareCopyFashionDyeRsp,4065).status==1404
        assert op("accounts.items.mutate",dict(account_ref=other["slot"],action="grant",items=[dict(item=102,quantity=50)]),token=owner)[0]==200
        before=item(viewer,102).main_item.base_item.num
        paint=pb.PhotoShareCopyFashionDyeReq(code=code,outfit=source)
        paint.outfit.dye_schemes.colors[0].red=123
        assert call(viewer,2561,paint,pb.PhotoShareCopyFashionDyeRsp,4180).status==3
        paint.outfit.CopyFrom(source)
        for seq in (4181,4181,4182):
            assert call(viewer,2561,paint,pb.PhotoShareCopyFashionDyeRsp,seq).status==1
        assert item(viewer,102).main_item.base_item.num==before-50
        assert list(item(viewer,outfit).main_item.outfit.dye_schemes[0].colors)==[color]
        assert detail(player,code).info.dye_download_total==1
        view=call(viewer,2551,pb.UploadPhotoShareReq(title="已穿着",file=WEBP),pb.UploadPhotoShareRsp,4183)
        assert list(next(v for v in view.info.outfits if v.outfit_id==outfit).dye_schemes.colors)==[color]
        assert mark(viewer,code,2,4066).status==1 and not detail(viewer,code).info.likes_status
        report=pb.ReportReq(report_status=pb.PhotoShare,code=code,reason="运营审核")
        assert call(viewer,2170,report,pb.ReportRsp,4067).status==1
        assert op("reports.list",token=owner)[1]["result"]["reports"][0]["photo"]==code
    row=op(f"photos.list?before={code+1}&limit=1",token=owner)[1]["result"]["photos"][0]
    assert row["code"]==code and row["code_text"]==str(code) and row["title"]=="新区服"
    assert op("photos.withdraw",{"code":code},cookie=worker)[0]==403
    assert op("photos.withdraw",{"code":code},token=owner)[1]["result"]=={"withdrawn":code}
    assert op("photos.withdraw",{"code":code},token=owner)[0]==404
    assert media(code)[0]==404 and detail(player,code).status==1671
    with connection(dsn) as query:
        assert all(query(f"SELECT count(*) FROM {t} WHERE code={code}")==["0"] for t in ("of_native_photos","of_native_photo_media","of_native_photo_marks"))
    import datetime as dt
    now=dt.datetime.now(dt.timezone(dt.timedelta(hours=8)))
    window=dict(theme=op("plaza.catalog",token=owner)[1]["result"]["themes"][0]["id"],arcade=0,activities=[8000],
                opens_at=(now-dt.timedelta(hours=1)).strftime("%Y-%m-%d %H:%M:%S"),closes_at=(now+dt.timedelta(days=10)).strftime("%Y-%m-%d %H:%M:%S"))
    assert op("plaza.set",window,token=owner)[0]==200
    event=upload("投稿",4200,file=WEBP,is_activity=True)
    assert event.status==1 and event.info.activity_id==8000
    with connection(dsn) as query:
        oldcode=int(query(f"INSERT INTO of_native_photos(owner,activity,cycle,posted,name,title,tag1,tag2,tag3,snapshot,fingerprint) SELECT owner,activity,1,posted-1,name,'上一周期',tag1,tag2,tag3,snapshot,decode('aa','hex') FROM of_native_photos WHERE code={event.info.code} RETURNING code")[0])
    assert {v.code for v in search(player,9,4201).activity_photos}=={event.info.code}
    assert detail(player,oldcode).info.title=="上一周期"
    past=dict(window,opens_at=(now-dt.timedelta(days=9)).strftime("%Y-%m-%d %H:%M:%S"))
    assert op("plaza.set",past,token=owner)[0]==200
    assert upload("已截稿",4202,file=WEBP,is_activity=True).status==1678
    assert op("plaza.set",{},token=owner)[0]==200
    print("PASS photo wall: seven stock messages, real WebP round trip/EXIF removal, quota/replay, search, cross-role rights, report, moderation and PG cascade")


def old_slot(op,owner,peer):
    return op("accounts.find?field=uid&value="+str(peer.player_id),token=owner)[1]["result"]["accounts"][0]["account_ref"]
