"""Project role-owned SceneGuide discoveries and chest settlements from a stopped source."""
from base64 import b64encode


def project(db, uid):
    from proto import net_pb2 as pb

    overlay = pb.SceneData()
    crystals = db.execute("SELECT item_id,item_blob FROM collections WHERE player_id=? AND collection_type=8 "
                          "AND item_id IN (10800001,10800002) ORDER BY item_id", (uid,)).fetchall()
    if crystals:
        group = overlay.collections.add(type=8, level=1 + len(crystals))
        for key, raw in crystals:
            item = pb.PBCollectionRewardData.FromString(raw)
            if item.item_id != key:
                raise ValueError("Inconsistent intro collection ID")
            group.item_map[key].CopyFrom(item)
    rows = db.execute("SELECT dynamic,idx,template,data,claimed FROM private_boxes WHERE player_id=? "
                      "AND zone=100 AND template IN (3001,3002,30001,30002) ORDER BY dynamic,idx", (uid,))
    dynamic = []
    for movable, index, template, raw, claimed in rows:
        if movable:
            dynamic.append([index, template, bool(raw), bool(claimed)])
        elif raw:
            chest = pb.TreasureBoxData.FromString(raw)
            if chest.index != index or chest.box_id != template:
                raise ValueError("Inconsistent intro chest ID")
            overlay.treasure_boxes.add().CopyFrom(chest)
    return {"overlay": b64encode(overlay.SerializeToString(deterministic=True)).decode("ascii"),
            "intro_boxes": dynamic}
