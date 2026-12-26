"""Build the manager's shared item taxonomy from the shipped client tables."""
from argparse import ArgumentParser
import json
from pathlib import Path


SERVER = Path(__file__).resolve().parents[1] / "crates/game-server"
CONTENT = SERVER / "content"

# EBagItemTag, in operator-facing order. The named subgroups are resolved
# from the client tables below, never inferred from translated item names.
SECTIONS = {
    "武器与装备": {
        "武器": (), "装备模块": (), "技能卡": (11,), "强化材料": (18,), "铭文": (17,),
    },
    "货币与道具": {
        "货币与积分": (9,), "礼盒": (1,), "经验与等级": (27, 28), "体力与精力": (32, 35),
        "药剂与补给": (19, 29), "星符": (30,), "钥匙": (38,), "亲密度礼物": (45,),
        "月卡与通行证": (41, 47, 48, 49, 50), "通用道具": (12,),
    },
    "探索员与映像": {
        "探索员": (7,), "晋升凭证": (4,), "纪念章": (25,), "映像": (5,), "表情": (40,),
        "乐谱": (46,),
    },
    "生活与家园": {
        "生活工具": (), "材料": (8,), "料理": (10,), "鱼类": (13,), "鱼饵箱": (15,),
        "配方": (14,), "家具": (34,), "藏宝图": (53, 54),
    },
    "形象与装扮": {
        "发型": (), "服装": (), "帽子": (), "饰品": (), "染色": (26,), "雨伞": (31,),
        "头像": (20,), "头像框": (44,), "徽章": (33,), "壁纸": (39,), "手机壳": (42,),
        "挂坠": (43,),
    },
    "宠物": {
        "宠物": (56,), "捕捉器": (55,), "宠物材料与扩容": (57, 58),
    },
    "探索与收集": {
        "收集文件": (), "收集物件": (), "书籍": (), "录音带": (), "转移地标": (),
        "收集资料": (), "照片": (), "收集水晶": (), "拍照道具": (), "未关联收集物": (),
        "功能解锁": (22,), "能力与加成": (23, 24),
    },
    "特殊与占位模板": {
        "特殊装备": (), "其他武器模板": (), "其他模块模板": (),
        "武器展示占位": (36,), "模块展示占位": (37,),
    },
}
BY_TAG = {tag: group for groups in SECTIONS.values() for group, tags in groups.items() for tag in tags}
COLLECTIONS = {
    1: "收集文件", 2: "收集物件", 3: "书籍", 4: "录音带", 5: "转移地标", 6: "收集资料",
    7: "照片", 8: "收集水晶", 9: "拍照道具", None: "未关联收集物",
}


def classify(data, rewards):
    def table(filename, name):
        rows = json.loads((data / (filename + ".json")).read_bytes())[name]["datas"]
        indexed = {row["i_d"]: row for row in rows}
        if len(indexed) != len(rows):
            raise ValueError(f"Duplicate {name} IDs")
        return indexed

    items = table("Item", "item")
    weapons = table("Weapon", "weapon")
    armor = table("Armor", "armor")
    clothes = table("Fashion", "fashion_info")
    collection = table("CollectionItem", "collection_item")
    released = set(json.loads((data / "ReleasedEquipment.json").read_bytes())["equipment_ids"])
    # This is the exact input compiled by economy::weapon_set::ids().
    usable = json.loads((SERVER / "src/economy/weapon_set/ids.json").read_bytes())
    if usable != sorted(set(usable)) or not set(usable) <= released & weapons.keys():
        raise ValueError("Check the published combat weapon set against the resource tables")
    usable = set(usable)
    if [r[0] for r in rewards] != sorted(items):
        raise ValueError("Reward catalogue and Item.json have different IDs or order")

    equipment = {}

    def group(item_id):
        row = items[item_id]
        tag = row["new_bag_item_tag"]
        if tag in (2, 3):
            template = (weapons if tag == 2 else armor)[item_id]
            system = template.get("new_weapon_system_type", 0)
            equipment[item_id] = [system, row.get("quality", 0)]
            if tag == 3:
                return "装备模块" if item_id in released else "其他模块模板"
            if item_id in usable:
                return "武器"
            if system == 6:
                return "生活工具"
            return "其他武器模板" if system in (1, 2, 3, 4) else "特殊装备"
        if tag == 6:
            related = collection.get(row.get("relate_i_d"), {})
            return COLLECTIONS[related.get("new_collection_type")]
        if tag == 21:
            kind = clothes[item_id].get("new_fashion_type", 0)
            return {0: "帽子", 1: "发型", 2: "服装"}.get(kind, "饰品")
        return BY_TAG[tag]

    # Reference-only templates must remain searchable, but never be swept into
    # a bulk grant. These weapon records cannot build an inventory instance.
    audit = json.loads((CONTENT / "poster-client-v1.json").read_bytes())
    blocked = set(audit["no_star1"]) | set(audit["no_passive"])
    blocked.update((1201100, 1403110, 1403210, 1403310, 1403410, 1403510))
    rows = [[key, name, group(key), 0 if key in blocked else mail, 0 if key in blocked else code]
            for key, name, _, mail, code in rewards]
    sections = [[name, list(groups)] for name, groups in SECTIONS.items()]
    names = [group_name for _, section in sections for group_name in section]
    if len(set(names)) != len(names) or not {r[2] for r in rows} <= set(names):
        raise ValueError("Each group must have exactly one section")
    if {r[0] for r in rows if r[2] == "武器"} != usable:
        raise ValueError("The operator weapon group must match the complete combat weapon set")
    return rows, {"sections": sections, "equipment": equipment}


def generate(data, rewards, check=False):
    rows, details = classify(data, rewards)
    for name, value in (("manager-rewards.json", rows), ("manager-reward-details.json", details)):
        path = CONTENT / name
        encoded = json.dumps(value, ensure_ascii=False, separators=(",", ":"), sort_keys=True).encode()
        if check:
            if path.read_bytes() != encoded:
                raise ValueError(f"Stale {name}")
        else:
            path.write_bytes(encoded)
    print(f"Checked {len(rows)} items, {len({r[2] for r in rows})} groups, {len(details['equipment'])} equipment templates")


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--data", required=True, type=Path, help="official resources/data directory")
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    generate(args.data, json.loads((CONTENT / "manager-rewards.json").read_bytes()), args.check)
