"""Extract edition-fixed UnityFS blocks and checked native date slots for the Rust publisher."""
import hashlib
import struct
from datetime import datetime


def temporal_metadata(bundle):
    import plaza_assets as p
    import realm_blessings as b
    import realm_permanent_events as permanent
    import realm_plaza as plaza
    from realm_event_cycles import stock_activities, stock_arcades, stock_themes
    from realm_events import _catalog
    from battle_pass_assets import _markets
    def rows(series):
        return [[k,r["opening_time"],r["closing_time"]] for k,r in series.rows.items()]
    def seconds(a,z):
        return int((datetime.fromisoformat(z)-datetime.fromisoformat(a)).total_seconds())
    koi=_catalog()[plaza.KOI]
    return dict(national=bool(p.KNOWN_BUNDLES[bundle][0]),theme_alias=p.NOVEMBER_THEME_ROWS if bundle in (p.NOVEMBER_BUNDLE,p.EVENING_BUNDLE) else {},
        activity_series={str(k):rows(s) for k,s in stock_activities().items()},themes=rows(stock_themes()),arcades=rows(stock_arcades()),
        blessings=[[k,r["opens_at"],r["closes_at"]] for k,r in b.catalog().items()],
        activities=[[k,r.get("new_activity_type",0),r.get("opening_time","")] for k,r in permanent.activities().items()],
        controlled=sorted(plaza.PAGES.keys()-plaza.SAKURA.keys()),passes=sorted(plaza.dated_passes()),
        photo={k:None if r["submit_until"]==r["closes_at"] else seconds(r["opens_at"],r["submit_until"]) for k,r in plaza.photo_editions().items()},
        markets={k:r[0] for k,r in _markets().items()},koi_seconds=seconds(koi["opens_at"],koi["settle_at"]),
        wheels=sorted(stock_activities()[6].rows),steam_shared=sorted(permanent.STEAM_SHARED))


def unpack(blob):
    from plaza_assets import _lz4
    header=blob.index(b"\0",blob.index(b"\0",12)+1)+1
    _,packed,size,flags=struct.unpack_from(">QIII",blob,header)
    at=(header+35)&~15
    info=blob[at:at+packed]
    if flags&63:info=_lz4(info,size)
    n=struct.unpack_from(">I",info,16)[0]
    cursor=(at+packed+15)&~15
    node=bytearray();chunks=[]
    for i in range(n):
        count,nbytes,mode=struct.unpack_from(">IIH",info,20+10*i)
        part=blob[cursor:cursor+nbytes]
        chunks.append([len(node),count,cursor,nbytes])
        node.extend(_lz4(part,count) if mode else part)
        cursor+=nbytes
    if cursor!=len(blob):raise ValueError("unexpected UnityFS boundary")
    return node,dict(header=header,info=at,data=(at+packed+15)&~15,chunks=chunks)


def slots(node,digest):
    import plaza_assets as p
    from battle_pass_assets import SHOP_SHEET, _markets
    layout=p.KNOWN_BUNDLES[digest][0]
    sheets=dict(layout or {})
    if layout:
        sheets["Shop"]=SHOP_SHEET
    else:
        label=b"Activity"
        marker=struct.pack("<I",len(label))+label
        i=node.index(marker)+len(marker)
        sheets["Activity"]=(i+4,struct.unpack_from("<I",node,i)[0])
    result={}
    for name,group,field,count in (("Scene",4,3,2),("SeasonalMiniGames",1,2,2),("NPC",1,4,2),("ActivityJinli",1,2,1),
            ("Activity",1,3,2),("ActivityFashionShow",1,2,1),("BlessingTree",1,2,2),("Shop",1,5,2)):
        if name not in sheets:continue
        start,n=sheets[name]
        if struct.unpack_from("<I",node,start-4)[0]!=n:raise ValueError("invalid sheet offset "+name)
        offsets={}
        for g,a,b in p._fields(node,start,start+n):
            if g!=group:continue
            for _,l,r in p._fields(node,a,b):
                fields={f:(left,right) for f,left,right in p._fields(node,l,r)}
                if any(f not in fields or fields[f][1] is None or fields[f][1]-fields[f][0]!=19 for f in range(field,field+count)):continue
                offsets[fields[1][0]]=[fields[f][0] for f in range(field,field+count)]
        result[name]=offsets
    if layout:
        offers={}
        boards={s:(a,b) for s,a,b in _markets().values()}
        start,n=SHOP_SHEET
        left,right=next((a,b) for g,a,b in p._fields(node,start,start+n) if g==3)
        for _,a,b in p._fields(node,left,right):
            field,shop,_=next(p._fields(node,a,b))
            if field!=1 or shop not in boards:continue
            opened,closed=boards[shop]
            if shop==100100:
                from datetime import timedelta
                opened=str(datetime.fromisoformat(opened)+timedelta(seconds=1))
            positions=[]
            for field,stamp in [(10,opened),(11,closed)]:
                marker=bytes([field*8+2,19])+stamp.encode("ascii")
                if node.count(marker,a,b)!=1:raise ValueError("ambiguous pass shop timestamp")
                positions.append(node.index(marker,a,b)+2)
            offers[shop]=positions
        result["Offer"]=offers
    return result


def compile_view(view,save,objects):
    import plaza_assets as p
    import combat_audio_assets as audio
    from client_build_catalog import RESOURCE_SERIES, PRIVATE_RESOURCE_YEARS, BILIBILI_EVENING, EVENING_PATCH, TAPTAP_RESOURCES
    from hidden_character_assets import portrait_bundles
    import phone_case_assets
    from sprite_manifest import add_bundles, zongzi_wheel_bundle
    from game_dispatch import PREFIX
    patch=view.patch
    digest=RESOURCE_SERIES[view.build].patches[patch].plaza_bundle
    with view.open_stock(f"{PREFIX}_{patch}.bytes") as f:stock_manifest=f.read()
    with view.open_stock(digest+".bundle") as f:original=f.read()
    if hashlib.md5(original).hexdigest()!=digest:raise ValueError("invalid configuration bundle")
    art=(phone_case_assets.sprite_bundle(),*portrait_bundles())
    if patch in TAPTAP_RESOURCES.patches or patch==BILIBILI_EVENING:art+=(zongzi_wheel_bundle(),)
    manifest,sprites=add_bundles(stock_manifest,patch,art)
    for name,raw in sprites.items():objects[name]=save(raw)
    def offset(blob,token):
        if blob.count(token)!=1:raise ValueError("ambiguous resource marker")
        return blob.index(token)
    base=dict(manifest=save(manifest),patch=patch,year=PRIVATE_RESOURCE_YEARS[EVENING_PATCH if patch==BILIBILI_EVENING else patch],
              record=offset(manifest,digest.encode())-6,stamp=offset(manifest,patch.encode()),audio_records=[])
    if view.private_copy and patch in audio.AUDIO_PATCHES:
        version,files,originals=audio.apply(stock_manifest,patch,patch,{f"{PREFIX}_{patch}.bytes":manifest},view.open_stock,PREFIX)
        if originals:
            revised=files[f"{PREFIX}_{version}.bytes"]
            for name,raw in originals:
                at=offset(manifest,name[:-7].encode())-6
                base["audio_records"].append([at,revised[at:at+56].hex()])
            for name,raw in files.items():
                if name.endswith(".bundle"):objects[name]=save(raw)
    baseline={"permanent_recruit":True} if p.KNOWN_BUNDLES[digest][0] else {}
    def variant(config):
        bundle,_=p.updated_bundle(original,config)
        node,info=unpack(bundle)
        return dict(node=save(node),bundle=save(bundle),**info)
    normal=variant(baseline)
    node,_=unpack(p.updated_bundle(original,baseline)[0])
    base.update(meta=temporal_metadata(digest),slots=slots(node,digest),normal=normal)
    if not p.KNOWN_BUNDLES[digest][0]:
        base["permanent"]=variant({"activity_mode":"permanent"})
    return base
