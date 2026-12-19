"""Export national investigations, multiplayer rift ownership and timer state."""
from collections import defaultdict
from base64 import b64encode


def project(db,player):
    import realm_uids
    def exists(table):
        return db.execute("SELECT 1 FROM sqlite_master WHERE name=? AND type='table'",(table,)).fetchone()
    def rows(table,query):
        return list(db.execute(query,(player,))) if exists(table) else []
    def value(ns,key):
        row=db.execute("SELECT v FROM player_kv WHERE player_id=? AND ns=? AND k=?",(player,ns,key)).fetchone()
        return row[0] if row else None
    pin=rows("private_secondary_password","SELECT salt,verifier,failures,blocked_until FROM private_secondary_password WHERE player_id=?")
    supply=value("player","supply_box_next")
    if supply is None:
        timer=rows("supply_box","SELECT next_reward_time FROM supply_box WHERE player_id=?")
        supply=timer[0][0] if timer else None
    finds=defaultdict(list)
    for act,area,item in rows("private_exploration_finds","SELECT activity,area,item FROM private_exploration_finds WHERE player_id=? ORDER BY item"):
        finds[act,area].append(item)
    areas=[[bool(act),area,qty,start,bool(quick),bool(claimed),finds[act,area]] for act,area,qty,start,quick,claimed in rows(
        "private_explorations","SELECT activity,area,completed,started_ms,quick,collection_claimed FROM private_explorations WHERE player_id=?")]
    offers=rows("private_interval_offers","SELECT kind,expires,area FROM private_interval_offers WHERE player=?")
    runs=rows("private_interval_runs","SELECT created,kind,finish,area,claimed FROM private_interval_runs WHERE owner=? ORDER BY created")
    members=rows("private_interval_members","SELECT m.created,m.player,m.joined,m.claimed FROM private_interval_members m JOIN private_slots p ON p.player_id=m.player WHERE m.owner=? ORDER BY m.created,m.player")
    studied=rows("private_studied_actions","SELECT clip,expires FROM private_studied_actions WHERE player=?")
    full=db.execute("SELECT 1 FROM claimed_rewards WHERE player_id=? AND system='private_entitlements' AND key='study-all-v1'",(player,)).fetchone() is not None
    fires=rows("realm_campfires","SELECT id,scene,channel,expires,x,y,z,body FROM realm_campfires WHERE player=?")
    return dict(pin=([b64encode(pin[0][0]).decode(),b64encode(pin[0][1]).decode(),*pin[0][2:]] if pin else None),
                supply=int(supply) if supply is not None else None,areas=areas,offered=bool(value("interval","intro_offered")),
                offer=offers[0] if offers else None,runs=[[c,k,e,a,bool(v)] for c,k,e,a,v in runs],
                members=[[c,realm_uids.wire_uid(p),j,bool(v)] for c,p,j,v in members],full=full,studied=studied,
                fires=[[i,s,realm_uids.wire_channel_id(ch),e,x,y,z,b64encode(b).decode()] for i,s,ch,e,x,y,z,b in fires])
