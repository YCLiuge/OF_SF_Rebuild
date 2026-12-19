"""Extract OF 1.1.12 tutorial names and panel-item mapping at build time."""
import argparse
import ast
import json
from pathlib import Path


def build(root):
    def table(name, group):
        return json.loads((root / f"resources/data/{name}.json").read_text(encoding="utf-8-sig"))[group]["datas"]

    items = {r["i_d"]: r for r in table("Item", "item")}
    panel = sorted({r["item_i_d"] for r in table("PlayerUnlock", "player_unlock")
                    if r["i_d"] not in range(101000000, 101000006)
                    and items[r["item_i_d"]]["new_bag_item_tag"] == 22})
    source = ast.parse((root / "app/upstream/handlers/Tutorial.py").read_text(encoding="utf-8"))
    phases = next(ast.literal_eval(n.value) for n in source.body if isinstance(n, ast.Assign)
                  and isinstance(n.targets[0], ast.Name) and n.targets[0].id == "EVENTS")
    payload = {"phases": [phases[i] for i in range(1, 25)], "panels": panel}
    Path(__file__).with_name("catalog.json").write_text(json.dumps(payload, ensure_ascii=False) + "\n", encoding="utf-8")
    # Retail field colliders were recovered by the original server. Resolve
    # only literal tables and coordinate aliases without executing its modules.
    field = ast.parse((root / "app/upstream/private_field_story.py").read_text(encoding="utf-8"))
    known = {}
    class Aliases(ast.NodeTransformer):
        def visit_Name(self, node):
            return known.get(node.id, node)
    for n in field.body:
        if isinstance(n, ast.Assign) and isinstance(n.targets[0], ast.Name):
            known[n.targets[0].id] = Aliases().visit(n.value)
    signals = {name.lower(): ast.literal_eval(known[name]) for name in ("MECHANISMS", "DIALOGUES", "STEP_REWARDS")}
    Path(__file__).with_name("signals.json").write_text(json.dumps(signals, indent=2) + "\n", encoding="utf-8")

    badge_source = ast.parse((root / "app/upstream/private_badge_config.py").read_text(encoding="utf-8"))
    badge = {n.targets[0].id: ast.literal_eval(n.value) for n in badge_source.body
             if isinstance(n, ast.Assign) and isinstance(n.targets[0], ast.Name)}
    areas = table("MoonStone", "stone_area_data")
    nodes = {r["i_d"]: r["stone_unlock_data_group_info"] for r in table("MoonStone","stone_unlock_data")}
    rewards = {r["i_d"]: r["stone_reward_quest_data_group_info"] for r in table("MoonStone","stone_reward_quest_data")}
    pages = {}
    tracked = set()
    materialized = {goal for group in nodes.values() for node in group for goal in node.get("unlock_achieve_i_d", [])}
    for area in areas:
        page = area["scene_i_d"]
        claims = [r["achieve_condition_i_d"] for r in rewards[area["reward_quest_i_d"]]]
        tracked.update(claims)
        boxes = {r["box_i_d"]: dict(cost=[r["item_i_d"],r["item_count"]], adjacent=r.get("relate_box_i_ds",[]),
                                     goals=r.get("unlock_achieve_i_d",[]), grant=badge["NODE_REWARDS"].get(page,{}).get(r["box_i_d"],[]))
                 for r in nodes[area["unlock_i_d"]] if r.get("item_count")}
        pages[page]=dict(item=area["item_i_d"],access=area["unlock_item_i_d"],minimum=area["unlock_count"],
                         grants_tickets=area.get("reward_text_i_d") in (1001,1002,1003,1004,1005,1051,1052,1053),
                         boxes=boxes, claims=claims)
    unlocks={r["item_i_d"]:r["i_d"] for r in table("PlayerUnlock","player_unlock")}
    used=tracked | materialized
    goals={r["i_d"]:[r.get("new_achieve_condition",0),r.get("count_param",0),(r.get("param") or [0])[0]]
           for r in table("Achieve","achieve") if r.get("i_d") in used or (r.get("new_achieve_condition")==138 and not r.get("param"))}
    tiers={r["i_d"]:dict(manual=r["need_item_i_d"],levels={v["level"]:[v["cost_item_i_d"],v["cost_count"],v["reward_item_i_d"]] for v in r["level_info"]})
           for r in table("Ability","ability")}
    config=dict(pages=pages,goals=goals,materialized=sorted(materialized),abilities=tiers,learn=badge["ABILITY_BY_ITEM"],unlocks=unlocks)
    Path(__file__).with_name("badges.json").write_text(json.dumps(config,separators=(",",":"))+"\n",encoding="utf-8")
    def index(group):
        return {r["i_d"]:r for r in table("Area",group)}
    relation=index("area_relation_data")
    levels=index("area_level_data")
    missions=index("area_mission_data")
    columns=("scenic_i_d","collect_file_i_d","collect_item_i_d","collect_book_i_d","collect_tape_i_d",
             "collect_portal_i_d","collect_data_i_d","challenge_i_d","riddle_i_d")
    regions={}
    for scene in table("Area","area_data"):
        devices=regions.setdefault(scene["i_d"],{})
        for d in scene["area_data_group"]:
            points=relation[d["relevance_pool_i_d"]]["area_relation_data_group"]
            by_kind={kind:sorted({p[col] for p in points if p.get(col)}) for kind,col in enumerate(columns,11)}
            tiers={t["level"]:[r["achieve_condition_i_d"] for r in missions.get(t.get("mission_pool_i_d"),{}).get("area_mission_data_group",[]) if r.get("achieve_condition_i_d")]
                   for t in levels[d["area_level_i_d"]]["area_level_data_group"]}
            devices[d["area_i_d"]]=dict(group=d["area_level_i_d"],points=by_kind,tiers=tiers)
    data=dict(regions=regions,scene_ids=[r["i_d"] for r in table("Scene","scene") if "i_d" in r])
    Path(__file__).with_name("regions.json").write_text(json.dumps(data,separators=(",",":"))+"\n",encoding="utf-8")
    flags={r["i_d"]:r for r in table("Flag","flag")}
    guide={}
    for key in ("manual","manual_dungeon"):
        for section in table("Manual",key):
            for point in section[key+"_items"]:
                fid=point["flag_i_d"]
                flag=flags[fid]
                dungeon=flag["flag_group_info"][0].get("relation_i_d") if key=="manual_dungeon" else None
                guide[fid]=[flag["scene_i_d"],point["un_lock_reward_i_d"],dungeon]
    Path(__file__).with_name("manual.json").write_text(json.dumps(guide,separators=(",",":"))+"\n",encoding="utf-8")


if __name__ == "__main__":
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--source", type=Path, required=True)
    build(args.parse_args().source.resolve())
