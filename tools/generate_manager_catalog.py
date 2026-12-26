"""Regenerate stock content and check its API against the native operation registry."""
from argparse import ArgumentParser
from copy import deepcopy
import json
import shutil
from pathlib import Path
import sys
from tempfile import TemporaryDirectory

ROOT=Path(__file__).resolve().parents[1]
sys.path.insert(0,str(ROOT))
from of_rebuild import load_legacy


def check_contract(legacy):
    """The registry is authored in the rebuild. Never overwrite its handlers or access policies."""
    load_legacy(legacy)
    from realm_admin import OPERATIONS
    registry=json.loads((ROOT/"crates/game-server/content/manager-schemas.json").read_bytes())
    for name,stock in OPERATIONS.items():
        entry=registry.get(name)
        if entry is None:
            raise ValueError(f"Stock operation missing from native registry: {name}")
        # Reconstruct the exact native extensions over the stock schema. This
        # validates all original fields too, without rewriting the checked-in registry.
        expected=deepcopy(stock["inputSchema"])
        fields=expected["properties"]
        availability=stock["availability"]
        if name=="rewards.catalog":
            fields["channel"]["enum"]+=["inventory","all"]
            fields["bulk"]={"type":"boolean","description":"按筛选一次读取邮件或兑换码的所有可发物品，偏移量须为 0。"}
            expected["if"]={"required":["bulk"],"properties":{"bulk":{"const":True}}}
            expected["then"]={"properties":{"channel":{"enum":["mail","codes"]},"offset":{"const":0}}}
        elif name=="codes.issue":
            fields["rewards"].pop("maxItems")
            fields["rewards"]["minItems"]=1
            fields["per_player_limit"]={"maximum":10000000,"minimum":1,"type":"integer"}
            fields["update_limit"]={"enum":[True],"type":"boolean"}
            fields["update_settings"]={"enum":[True],"type":"boolean"}
            fields["revision"]={"type":"string","pattern":"^[0-9a-f]{64}$"}
            fields["enabled"]={"type":"boolean"}
            required=expected["required"]
            if required!=["code","quota","rewards"]:
                raise ValueError("Changed stock issuance contract")
            expected["required"]=["code"]
            expected["oneOf"]=[
                {"required":required[1:],"propertyNames":{"enum":["code","kind","quota","per_player_limit","expires_at","rewards"]}},
                {"required":["update_limit","per_player_limit"],"maxProperties":3},
                {"required":["update_settings","revision","quota","per_player_limit","expires_at"],
                 "not":{"anyOf":[{"required":["kind"]},{"required":["update_limit"]}]}},
            ]
        elif name=="codes.list":
            fields["status"]={"type":"string","enum":["active","expired","exhausted","disabled"]}
            fields["limit"]={"type":"integer","minimum":1,"maximum":100}
            for key in ("query","after"):
                fields[key]={"type":"string","maxLength":48}
        elif name=="mail.send":
            fields["rewards"].pop("maxItems")
            fields["rewards"]["items"]["properties"]["quantity"]["maximum"]=2**32-1
        elif name=="capacity.set":
            fields["limit"]["maximum"]=1000000
        elif name in ("rules.schedule","rules.set"):
            points={"type":"integer","minimum":0,"maximum":2**31-1}
            override={"type":"object","additionalProperties":False,"patternProperties":{"^[1-9][0-9]*$":points}}
            fields.update(home_furniture_point_limit=points, public_furniture_point_limit=points,
                          public_furniture_point_overrides={"type":"object","properties":{"1000":override,"9999":override},
                                                           "additionalProperties":False})
        elif name=="fireworks.set":
            expected.pop("minProperties",None)
            fields["start"].pop("minLength",None)
            window={"type":"object","additionalProperties":False,"required":["start","minutes"],
                    "properties":{"start":fields["start"],"minutes":fields["minutes"]}}
            fields["windows"]={"type":"array","minItems":1,"maxItems":1440,"items":window}
        elif name=="release.withdraw":
            fields["version"]={"minLength":1,"maxLength":24,"type":"string"}
        elif name=="realm.stop":
            availability="any"  # The native supervisor also handles standby transitions.
        if (entry["inputSchema"]!=expected or entry["availability"]!=availability
                or ("read" in entry["handler"])!=stock["readOnly"]):
            raise ValueError(f"Stock and native contracts differ: {name}")
    print(f"Verified {len(OPERATIONS)} stock contracts in {len(registry)} native registrations")


def generate(legacy):
    check_contract(legacy)
    from tools.manager_reward_groups import generate as generate_rewards
    from realm_admin import execute
    from realm_reward_catalog import catalog
    import realm_plaza as plaza
    import realm_blessings as blessing
    import realm_permanent_events as permanent
    import realm_resource_versions as resources
    from realm_event_cycles import stock_activities,stock_arcades,stock_themes
    from realm_events import SAKURA
    target=ROOT/"crates/game-server/content"
    def save(filename,data):
        (target/filename).write_bytes(json.dumps(data,ensure_ascii=False,separators=(",",":"),sort_keys=True).encode())
    generate_rewards(legacy/"resources/data",catalog())
    with TemporaryDirectory() as scratch:
        state=Path(scratch)
        static={}
        for name in ["gacha.catalog","gacha.get","events.catalog","rules.catalog","blessings.catalog","plaza.catalog"]:
            static[name]=execute(state,name,{},lambda *a,**kwargs:None)
    save("manager-catalog.json",static)
    shutil.copyfile(legacy/"resources/operator/gacha-cards.zip",target/"manager/gacha-cards.zip")
    def calendar(c):
        return [[i,r["opening_time"],r["closing_time"]] for i,r in c.rows.items()]
    roots=legacy/"resources/data"
    from utils.res_loader import res
    from private_entitlements import catalog as entitlements
    from private_all_items import _templates
    res.load(roots.parent)
    stacks,collected,instances,inscriptions,roster=_templates(entitlements())
    save("all-items.json",{"ids":sorted(stacks|collected|set(instances)|inscriptions),"collection":sorted(collected),
                           "characters":sorted(roster),"pets":sorted(k for k,kind in instances.items() if kind=="pet")})
    cfg={r["key"]:r.get("values",[]) for r in json.loads((roots/"GlobalConfig.json").read_bytes())["config"]["datas"] if r.get("key")}
    save("manager-calendar.json",{
        "photo":sorted(plaza.photo_editions()),"passes":sorted(plaza.dated_passes()),"sakura":list(SAKURA),
        "themes":calendar(stock_themes()),"arcades":calendar(stock_arcades()),
        "stage_paths":{str(k):r["asset_path"] for k,r in plaza.themes().items()},
        "sakura_themes":[k for k,r in plaza.themes().items() if "/樱花季/" in r["asset_path"]],
        "activity_series":{str(k):calendar(v) for k,v in stock_activities().items()},
        "activities":[[i,r.get("new_activity_type",0),r.get("opening_time","")] for i,r in permanent.activities().items()],
        "fireworks_hours":[int(cfg[k][0]) for k in ("Fireworks_Party_StartRealTime","Fireworks_Party_StartGameTime")],
        "patch":resources.PATCH,"deltas":{i:resources.catalog_files(i) for i in resources.CODE_BUNDLES},
    })

if __name__=="__main__":
    parser=ArgumentParser(description=__doc__)
    parser.add_argument("--legacy",type=Path,default=ROOT.parent/"OverField-Server")
    parser.add_argument("--check-contract",action="store_true",help="verify the registry without regenerating stock content")
    args=parser.parse_args()
    if args.check_contract:
        check_contract(args.legacy)
    else:
        generate(args.legacy)
