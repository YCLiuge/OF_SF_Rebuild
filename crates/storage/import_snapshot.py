"""Scan or bootstrap stack balances from a stopped OF_SF backup into an isolated PG realm."""
import argparse
from collections import Counter
from contextlib import closing
from hashlib import sha256
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory


def table(db, name):
    return db.execute("SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?", (name,)).fetchone()


def projection(server, backup, folder):
    platform = "win64" if sys.platform == "win32" else "linux-x86_64"
    sys.path[:0] = [str(server / part) for part in ("app", "app/upstream", "vendor/common", "vendor/" + platform)]
    from postgres_report import databases, readonly
    from proto import net_pb2 as pb
    files = databases(backup, folder)
    catalog = {row["i_d"]: row["new_bag_item_tag"] for row in
               json.loads((server / "resources/data/Item.json").read_text(encoding="utf-8"))["item"]["datas"]}
    with closing(sqlite3.connect(readonly(folder / "identity.sqlite3"), uri=True)) as auth:
        first = 1000001
        if table(auth, "realm_rules"):
            row = auth.execute("SELECT settings FROM realm_rules WHERE id=1").fetchone()
            if row:
                first = json.loads(row[0]).get("uid_start", first)
    if type(first) is not int or not 1 <= first < 0xffffffff:
        raise ValueError("invalid source UID range")
    stats = Counter()
    with closing(sqlite3.connect(readonly(folder / "game.sqlite"), uri=True)) as db:
        aliases = dict(db.execute("SELECT player_id,uid FROM realm_public_uids")) if table(db, "realm_public_uids") else {}
        native = {p for p, in db.execute("SELECT player_id FROM realm_native_role_ids")} if table(db, "realm_native_role_ids") else set()
        pids = {}
        labels = {}
        with (folder / "roles.tsv").open("xb") as out:
            for pid, in db.execute("SELECT player_id FROM players ORDER BY player_id"):
                if type(pid) is not int or not 1 <= pid < 0xffffffff or (pid < first and pid not in aliases):
                    raise ValueError("missing or ambiguous public UID mapping")
                uid = aliases.get(pid, pid)
                wire = pid if pid >= first and pid in aliases and pid in native else uid
                if type(uid) is not int or not 1 <= uid < 0xffffffff:
                    raise ValueError("invalid public UID")
                for label in (uid, wire):
                    if labels.setdefault(label, pid) != pid:
                        raise ValueError("public/native UID collision")
                pids[pid] = uid
                out.write(f"{uid}\t{pid}\t{wire}\n".encode("ascii"))
        with (folder / "stacks.tsv").open("xb") as out:
            for name, key in (("items", "item_id"), ("items_s", "instance_id")):
                for pid, entry, blob in db.execute(
                        f"SELECT player_id,{key},item_detail_blob FROM {name} ORDER BY player_id,{key}"):
                    if pid not in pids:
                        raise ValueError("inventory row belongs to a missing player")
                    detail = pb.ItemDetail.FromString(blob)
                    item = detail.main_item
                    if not detail.HasField("main_item") or not item.item_id or type(entry) is not int or entry <= 0:
                        raise ValueError("invalid inventory record")
                    if name == "items_s":
                        variant = item.WhichOneof("item")
                        payload = getattr(item, variant) if variant else None
                        if payload is not None and hasattr(payload, "instance_id") and payload.instance_id != entry:
                            raise ValueError("instance key differs from stored instance ID")
                        stats["excluded_instance_table"] += 1
                    elif entry != item.item_id:
                        raise ValueError("template key differs from stored item ID")
                    elif detail.pack_type != pb.ItemDetail.PackType_Inventory:
                        stats["excluded_other_pack"] += 1
                    elif item.WhichOneof("item") != "base_item":
                        stats["excluded_nonstack_payload"] += 1
                    elif item.base_item.item_id != entry or item.base_item.num < 0:
                        raise ValueError("invalid nested stack ID or balance")
                    elif catalog.get(entry) != item.item_tag:
                        stats["excluded_catalog_mismatch"] += 1
                    elif item.item_tag in (pb.EBagItemTag_Weapon, pb.EBagItemTag_Armor, pb.EBagItemTag_Poster,
                                            pb.EBagItemTag_Pet, pb.EBagItemTag_TreasureMap):
                        stats["excluded_instance_template"] += 1
                    elif item.item_tag == pb.EBagItemTag_Furniture:
                        # The legacy HUD also projects placed/held furniture into the warehouse.
                        stats["excluded_furniture"] += 1
                    else:
                        plain = pb.ItemDetail()
                        plain.extra_quality = detail.extra_quality
                        plain.main_item.item_id = entry
                        plain.main_item.item_tag = item.item_tag
                        plain.main_item.is_new = item.is_new
                        plain.main_item.base_item.item_id = entry
                        plain.main_item.base_item.num = item.base_item.num
                        if detail != plain:
                            # Includes extras, transforms, temporary indices and unknown fields.
                            stats["excluded_additional_fields"] += 1
                        else:
                            out.write(f"{pids[pid]}\t{entry}\t{item.base_item.num}\t{blob.hex()}\n".encode("ascii"))
                            stats["included_stacks"] += 1
    digest = sha256()
    for file in ("roles.tsv", "stacks.tsv"):
        digest.update(file.encode("ascii"))
        with (folder / file).open("rb") as stream:
            while block := stream.read(65536):
                digest.update(block)
    return {"players": len(pids), "source_inventory_rows": sum(stats.values()), "rows": dict(stats),
            "identity_sha256": files["identity.sqlite3"]["sha256"], "game_sha256": files["game.sqlite"]["sha256"],
            "projection_sha256": digest.hexdigest()}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("scan", "import", "verify"))
    parser.add_argument("--server", required=True, type=Path, help="hydrated OverField-Server")
    parser.add_argument("--backup", required=True, type=Path, help="archive from the stopped-realm backup command")
    parser.add_argument("--assets-bin", type=Path, help="compiled ofsf-assets executable")
    args = parser.parse_args()
    if args.mode != "scan" and args.assets_bin is None:
        parser.error("--assets-bin is required for PostgreSQL operations")
    with TemporaryDirectory(prefix="ofsf-assets-import-") as tmp:
        folder = Path(tmp)
        report = projection(args.server.resolve(), args.backup.resolve(), folder)
        if args.mode != "scan":
            result = subprocess.run([str(args.assets_bin.resolve()), "snapshot-" + args.mode, str(folder),
                                     report["identity_sha256"], report["game_sha256"], report["projection_sha256"]],
                                    check=True, stdout=subprocess.PIPE, text=True)
            report["result"] = result.stdout.strip()
        print(json.dumps(report, sort_keys=True))


if __name__ == "__main__":
    main()
