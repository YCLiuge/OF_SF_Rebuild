"""Extract the two published native starter policies used by portable import validation."""
import json
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from of_rebuild import load_legacy

def main():
    legacy = ROOT.parent / "OverField-Server"
    load_legacy(legacy)
    from private_entitlements import catalog
    from proto import net_pb2 as pb
    from utils.res_loader import res
    res.load(legacy/"resources")
    policies=[]
    for enabled in (False,True):
        cfg=catalog(enabled)
        policies.append({"items":{str(k):pb.ItemDetail.FromString(v).main_item.base_item.num for k,v in sorted(cfg.items.items())},
                         "automatic":sorted(set(cfg.head_stickers)|set(cfg.phone_items)|set(cfg.appearance_items)),
                         "phone":sorted(cfg.phone_items),"tools":sorted(cfg.appearance_tools)})
    out=ROOT/"crates/game-server/content/import-entitlements.json"
    out.write_text(json.dumps(policies,sort_keys=True,separators=(",",":"))+"\n",encoding="ascii")

if __name__=="__main__":
    main()
