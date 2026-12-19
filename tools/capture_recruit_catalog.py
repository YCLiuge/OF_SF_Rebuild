"""Capture verified native banner identities, cross-edition ledgers and default owner policy."""
import argparse
import json
from pathlib import Path
import sys

root = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--legacy", type=Path, default=root.parent/"OverField-Server")
args = parser.parse_args()
sys.path.insert(0,str(args.legacy/"app"))
import realm_gacha as national
import realm_steam_recruit as steam

raw=json.loads((args.legacy/"resources"/"data"/"Gacha.json").read_bytes())
configs={row["i_d"]:row for row in raw["info"]["datas"]}
policy=national.defaults()
nat={row["id"]:row for row in policy["pools"]}
groups={r["i_d"]:[i["item_i_d"] for i in r["items"]] for r in raw["reward_pool"]["datas"]}
sg={i:[r["item_i_d"] for r in v["items"]] for i,v in steam.catalog()[2].items()}
feature=steam.catalog()[1]
def describe(wire,p):
    native=p.get("native_id",wire)
    row=configs[native]
    return {"id":wire,"native":native,"ledger":p.get("ledger_id",wire),"guarantee":p.get("guarantee_group",row.get("big_guarantee_pool_i_d",0)),
            "native_guarantee":row.get("big_guarantee_pool_i_d",0),
            "methods":[[row.get("method"+str(i)+"_count",0),row.get("consume_item"+str(i)+"_i_d",0),row.get("consume_item"+str(i)+"_num",0)] for i in (1,2)],
            "cap":row.get("max_times",0),"pick":row.get("optional_pool_i_d",0),"threshold":row.get("optional_num",0)}

out={"defaults":policy,"official":sorted(configs),"groups":groups,"steam_groups":sg,"national":[describe(i,p) for i,p in nat.items()],
     "steam":[describe(i,p) for i,p in steam.pools(steam.NOVEMBER,nat).items()],
     "steam_base":sorted(steam.pools(steam.BASE,nat)),
     "allowed":{i:p["groups"] for i,p in national._catalog().items()},
     "choices":{i:configs[i]["card_pool_range"] for i in (9000,9001)},
     "fashion_windows":[{g:{r["item_i_d"]:[r.get("opening_time"),r.get("closing_time")] for r in lookup[g]["items"] if r.get("is_optional")} for g in (40002,40003,40004)} for lookup in ({r["i_d"]:r for r in raw["reward_pool"]["datas"]},steam.catalog()[2])],
     "aliases":{r["text_i_d"]:r["i_d"] for r in configs.values() if r.get("new_u_i_gacha_type")==3 and
           r.get("text_i_d")==r.get("method1_i_d") and r.get("text_i_d") not in configs and
           sum(x.get("text_i_d")==r["text_i_d"] and x.get("method1_i_d")==r["text_i_d"] and x.get("new_u_i_gacha_type")==3 for x in configs.values())==1}}
path=root/"crates"/"game-server"/"content"/"recruit-catalog.json"
path.write_text(json.dumps(out,separators=(",",":"))+"\n",encoding="utf-8")
