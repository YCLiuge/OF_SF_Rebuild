"""Translate rows touched by the original player's reversible world import."""
import json


def convert(kind, key, raw, context):
    from proto import net_pb2 as pb
    def row(table, primary, values):
        return [("of_native_" + table, primary, values)]
    def blob():
        return {"payload": "\\x" + bytes(raw).hex()} if raw is not None else None

    name, _, suffix = kind.partition(":")
    if name in ("field_map_indexed", "field_collection_recovered"):
        # Rust reads the authoritative map rows directly. Only SQLite uses these cache flags.
        return []
    if name == "field_map_point":
        scene, group = map(int, suffix.split(":"))
        return row("map_markers", {"scene": scene, "kind": group, "point": key}, {} if raw is not None else None)
    if name == "field_map_count":
        return row("map_progress", {"scene": key}, {"points": int(raw)} if raw is not None else None)
    if name == "field_collection_count":
        return row("field_counters", {"scene": key, "point": int(suffix), "kind": "collection_count"},
                   {"count": int(raw)} if raw is not None else None)
    if name == "field_area":
        return row("region_devices", {"scene": int(suffix), "area": key}, blob())
    if name == "field_challenge":
        return row("challenges", {"scene": int(suffix), "point": key}, blob())
    if name == "field_riddle":
        values = dict(zip(("state","wins","chest","started","available"), json.loads(raw), strict=True)) if raw is not None else None
        return row("field_activity", {"scene": int(suffix), "kind": 1, "point": key}, values)
    if name == "field_collect":
        values = blob()
        if values is not None:
            values["kind"] = int(suffix)
        return row("world_collections", {"item":key}, values)
    if name == "field_goal":
        return row("scoped_area_goals", {"scene":int(suffix),"goal":key}, {"progress":int(raw)} if raw is not None else None)
    if name in ("field_receipt", "badge_achieve", "badge_page", "achieve_one", "achieve_group"):
        system = "collection" if name == "field_receipt" else name
        return row("goal_claims", {"system":system, "key":key}, {} if raw is not None else None)
    if name == "badge_nodes":
        from utils.db import _load_saved_data
        nodes = list(_load_saved_data(raw)) if raw is not None else None
        if nodes is not None and any(type(v) is not int or not 0 <= v <= 2**32-1 for v in nodes):
            raise ValueError("invalid original star tree journal")
        return row("badge_pages", {"page":key}, {"nodes":sorted(set(nodes))} if nodes is not None else None)
    if name in ("achieve_finish", "achieve_first_observed"):
        col = "finished" if name == "achieve_finish" else "observed"
        return row("achievement_dates", {"achievement":key}, {col:int(raw) if raw is not None else None})
    if name == "gather_total":
        place, group = divmod(key,8)
        return row("gather_counts", {"scope":0, "place":place, "kind":group},
                   {"total":int(json.loads(raw))} if raw is not None else None)
    if name == "bottle_device":
        state = pb.AreaData.FromString(raw).area_state if raw is not None else None
        return row("intro", {}, {"device":state})
    if name == "intro":
        enrollment = json.loads(raw)[0] if raw is not None else None
        if enrollment not in (None,"active","departed"):
            raise ValueError("unknown original prologue state")
        return row("intro", {}, {"departed":enrollment=="departed", "enrolled":enrollment is not None})
    if name == "furniture":
        from private_home_capacity import points
        from realm_uids import local_uid, wire_uid
        room = int(suffix)
        if room <= 99999:
            return []
        room = wire_uid(local_uid(room))
        values = None
        if raw is not None:
            item = pb.FurnitureDetailsInfo.FromString(raw)
            if item.furniture_id != key:
                raise ValueError("original furniture journal ID mismatch")
            values = {"player":context["uid"],"item":item.furniture_item_id,
                      "points":points(item.furniture_item_id),"data":"\\x"+bytes(raw).hex()}
        return row("home_furniture", {"room":room, "fid":key}, values)
    return None
