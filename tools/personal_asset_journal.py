"""Translate pre-entry SQLite import journal images into native PostgreSQL row images."""
import json


def convert(kind, key, raw, context):
    from proto import net_pb2 as pb
    from utils.db import _load_saved_data

    if kind in {"items", "items_s", "characters"}:
        character = kind == "characters"
        pk = {"character_id": int(key)} if character else {"instance": kind == "items_s", "item_key": int(key)}
        table = "of_native_econ_characters" if character else "of_native_econ_items"
        if raw is None:
            return [(table, pk, None)]
        if not isinstance(raw, bytes):
            raise ValueError("Invalid binary personal asset journal")
        if character:
            role = pb.Character.FromString(raw)
            if role.character_id != key:
                raise ValueError("Character journal key does not match character")
        else:
            m = pb.ItemDetail.FromString(raw).main_item
            if kind == "items":
                identity = m.item_id
            else:
                typed = m.WhichOneof("item")
                identity = getattr(getattr(m, typed), "instance_id", 0) if typed else 0
            if identity != key:
                raise ValueError("Item journal key does not match item")
        return [(table, pk, {**pk, "payload": "\\x" + raw.hex()})]
    if kind == "life_info":
        life = _load_saved_data(raw) if raw is not None else {}
        if not isinstance(life, dict):
            raise ValueError("Invalid legacy profession journal")
        entries = []
        for profession in range(1, 7):
            info = pb.LifeBaseInfo.FromString(life[profession]) if profession in life else None
            if info and (info.life_type != profession or not info.level):
                raise ValueError("Invalid profession in personal journal")
            row = {"kind": profession, "level": info.level if info else 0,
                   "proficiency": info.proficiency_value if info else 0}
            entries.append(("of_native_life_base", {"kind": profession}, row))
        return entries
    fields = {"pet_equipped": ("exploration_pet",), "phone_case": ("phone_case",),
              "profile_appearance": ("avatar_frame", "pendant", "wallpaper", "team_leader_badge")}
    if kind in fields:
        columns = fields[kind]
        vals = json.loads(raw) if raw is not None else [None] * len(columns)
        if not isinstance(vals, list) or len(vals) != len(columns):
            raise ValueError("Invalid profile appearance journal")
        return [("of_native_players", field, int(v) if v is not None else None)
                for field, v in zip(columns, vals)]
    if kind == "pet_capacity":
        row = None if raw is None else {"capacity": int(json.loads(raw)[0])}
        return [("of_native_econ_pet_limits", {}, row)]
    return None
