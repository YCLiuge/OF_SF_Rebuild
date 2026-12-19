"""Read personal-save leases and reversible changes before the isolated compatibility login."""
import json
import time


def _has(db, table):
    return db.execute("SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?", (table,)).fetchone() is not None


def _bytea(raw):
    return None if raw is None else "\\x" + raw.hex()


def _changes(kind, key, raw, ctx):
    from proto import net_pb2 as pb
    if kind in {"items","items_s","characters","pet_equipped","pet_capacity","profile_appearance","phone_case","life_info"}:
        from personal_asset_journal import convert
        return convert(kind,key,raw,ctx)
    if kind.startswith(("field_","furniture:","badge_")) or kind in {"achieve_finish","achieve_first_observed","achieve_one","achieve_group","gather_total","bottle_device","intro"}:
        from personal_world_journal import convert
        return convert(kind,key,raw,ctx)
    blob_tables={"quests":("of_native_journal_quests","quest"),"chapters":("of_native_journal_chapters","chapter"),"import_quest_history":("of_native_import_quest_history","quest")}
    if kind in blob_tables:
        table,col=blob_tables[kind]
        return [(table,{col:key},None if raw is None else {"payload":_bytea(raw)})]
    if kind=="achieve":
        return [("of_native_econ_achievements",{"achievement":key},None if raw is None else {"count":pb.Achieve.FromString(raw).count})]
    if kind=="team":
        from utils.db import _load_saved_data
        team=list(_load_saved_data(raw)) if raw is not None else [101001,0,0]
        if len(team)!=3 or any(type(i) is not int or not 0<=i<=0xffffffff for i in team):
            raise ValueError("invalid original import team journal")
        return [("@team","team",team)]
    if kind=="pose":
        if key!=ctx["scene"]:return []
        cut=4+int.from_bytes(raw[:4],"big") if raw else 0
        return [("of_native_players","position",_bytea(raw[4:cut]) if raw else "\\x"),("of_native_players","rotation",_bytea(raw[cut:]) if raw else "\\x")]
    columns={"level":("level","exp","world_selected"),"highest_world_level":("world_highest",),"profile_birthday":("birthday","hide_birthday"),"profile_sign":("sign","hide_value"),"head":("head",),"location":("scene","channel")}
    if kind in columns:
        vals=json.loads(raw) if raw is not None else []
        if kind=="level" and vals:
            from private_world_levels import tiers
            vals[2]=min(max(tiers()),max(0,vals[2] or 0))
        if kind=="profile_birthday" and vals:vals[1]=bool(vals[1])
        if kind=="profile_sign" and vals:vals[1]=vals[1] & 2
        defaults={"world_highest":0,"world_selected":0}
        return [("of_native_players",field,vals[i] if i<len(vals) else defaults.get(field)) for i,field in enumerate(columns[kind])]
    raise ValueError(f"Unsupported original undo entry {kind!r}")


def _identity(ctx, state):
    if not state:return {}
    local, uid=ctx["player"],ctx["uid"]
    label=state.get("alias") or local
    wire=local if state.get("native_id") else label
    return {"name":state["nickname"],"name_key":state["key"],"public_label":None if label==uid else label,"wire_id":None if wire==uid else wire}


def project(auth,db,slot):
    result={}
    binding=db.execute("SELECT player_id FROM private_slots WHERE slot=?",(slot,)).fetchone() if _has(db,"private_slots") else None
    if not binding:result["pristine"]=True
    if _has(db,"private_import_preview"):
        preview=db.execute("SELECT id,plan,counts,expires FROM private_import_preview WHERE slot=? AND expires>?",(slot,int(time.time()))).fetchone()
        if preview:
            result["preview"]={"id":preview[0],"plan":json.loads(preview[1]),"counts":json.loads(preview[2]),"expires":preview[3]}
    row=db.execute("SELECT id,counts,state,sealed,player FROM private_import_receipt WHERE slot=?",(slot,)).fetchone() if _has(db,"private_import_receipt") else None
    if row is None:return result
    if not binding or binding[0]!=row[4]:raise ValueError("personal import receipt does not own this role")
    result["receipt"]={"id":row[0],"counts":json.loads(row[1]),"state":row[2],"sealed":bool(row[3])}
    if row[2]=="applied":
        pid=binding[0]
        floor=None
        from save_import_fishing import sealed_floor
        db.execute("SAVEPOINT original_fishing_floor")
        try:
            if not row[3]:
                # First login seals an applied import before measuring its numbered quests.
                db.execute("UPDATE private_import_receipt SET sealed=1 WHERE slot=?",(slot,))
            floor=sealed_floor(db,pid,slot)
        finally:
            db.execute("ROLLBACK TO original_fishing_floor")
            db.execute("RELEASE original_fishing_floor")
        prefix=row[0]+":"
        markers=[]
        for key,delta in db.execute("SELECT k,v FROM player_kv WHERE player_id=? AND ns='import_rod_wear_v1'",(pid,)):
            if key.startswith(prefix):
                markers.append([int(key[len(prefix):]),int(delta)])
        result["fishing_recovery"]={"floor":floor,"rods":markers}
    if row[3] or row[2]!="applied":return result
    pid=binding[0]
    alias=db.execute("SELECT uid FROM realm_public_uids WHERE player_id=?",(pid,)).fetchone()
    label=alias[0] if alias else pid
    split=_has(db,"realm_native_role_ids") and db.execute("SELECT 1 FROM realm_native_role_ids WHERE player_id=?",(pid,)).fetchone()
    uid=pid if split else label
    row=db.execute("SELECT p.hide_value,coalesce(l.scene,100) FROM players p LEFT JOIN private_locations l USING(player_id) WHERE p.player_id=?",(pid,)).fetchone()
    ctx={"uid":uid,"db":db,"player":pid,"public_label":label,"hide":row[0] or 0,"scene":row[1]}
    from save_import_service import snapshot,normalized_level_entry
    current=snapshot(db,pid)
    result["journal"]=[]
    for kind,key,prior,applied in db.execute("SELECT kind,k,prior,applied FROM private_import_delta WHERE slot=? ORDER BY kind,k",(slot,)):
        # Original undo omits the old badge_nodes journal after a realm's unconditional tree entitlement.
        if kind=="badge_nodes":
            from private_entitlements import TREE_VERSION
            if db.execute("SELECT 1 FROM claimed_rewards WHERE player_id=? AND system='private_entitlements' AND key=?",(pid,TREE_VERSION)).fetchone():continue
        actual=current.get((kind,key))
        if kind=="level":actual,prior,applied=map(normalized_level_entry,(actual,prior,applied))
        def side(raw):
            changes=_changes(kind,key,raw,ctx)
            if changes is None:raise ValueError(f"Unrecognized personal import delta {kind!r}")
            return {(t,json.dumps(k,sort_keys=True,separators=(",",":"))):v for t,k,v in changes}
        before,after=side(prior),side(applied)
        for t,k in sorted(before.keys()|after.keys()):
            result["journal"].append([t,json.loads(k),before.get((t,k)),after.get((t,k)),actual==applied])
    if _has(db,"private_import_identity"):
        ident=db.execute("SELECT prior,applied FROM private_import_identity WHERE slot=?",(slot,)).fetchone()
        if ident:
            old,applied=[_identity(ctx,json.loads(v)) for v in ident]
            for k in old:
                if old[k]!=applied[k]:result["journal"].append(["of_native_players",k,old[k],applied[k],False])
    return result
