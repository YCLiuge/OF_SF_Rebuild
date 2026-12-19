"""Run from the PostgreSQL integration harness against its disposable database."""
from contextlib import closing
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory


def main(server, binary):
    platform = "win64" if sys.platform == "win32" else "linux-x86_64"
    sys.path[:0] = [str(server / p) for p in ("app", "app/upstream", "tests", "vendor/common", "vendor/" + platform)]
    from local_game_service import LocalGameService
    from local_identity import LocalIdentity
    from test_game_realm import join_after_intro, login
    import migrate
    from proto import net_pb2 as pb
    worker = Path(__file__).resolve().parents[1] / "import_snapshot.py"

    def run(args, *, ok=True):
        result = subprocess.run(args, capture_output=True, text=True, encoding="utf-8")
        assert (result.returncode == 0) == ok, (result.returncode, result.stderr)
        return result.stdout

    def bridge(mode, archive, ok=True):
        raw = run([sys.executable, "-B", str(worker), mode, "--server", str(server), "--backup", str(archive),
                   "--assets-bin", str(binary)], ok=ok)
        return json.loads(raw) if ok else None

    with TemporaryDirectory(prefix="ofsf-stopped-realm-") as tmp:
        root = Path(tmp)
        state = root / "native"
        state.mkdir()
        owner = LocalIdentity(state / "identity.sqlite3")
        game = LocalGameService(owner, state, server / "resources", port=0)
        game.start()
        try:
            profile = owner.create_profile("SeedPlayer")
            sock, _, _ = login(game.port, owner.issue_ticket(*profile))
            with sock:
                join_after_intro(sock)
        finally:
            game.stop()
        with closing(sqlite3.connect(state / "game.sqlite")) as db, db:
            pid, = db.execute("SELECT player_id FROM players").fetchone()
            # Exercise a split wire/public mapping with real native starter inventory.
            public = 2300001
            db.execute("INSERT OR REPLACE INTO realm_public_uids VALUES(?,?)", (pid, public))
            db.execute("INSERT OR IGNORE INTO realm_native_role_ids VALUES(?)", (pid,))
            raw, = db.execute("SELECT item_detail_blob FROM items WHERE player_id=? AND item_id=104", (pid,)).fetchone()
            expected = pb.ItemDetail.FromString(raw).main_item.base_item.num
        first = root / "opening.zip"
        migrate.backup(state, first)
        report = bridge("scan", first)
        assert report["players"] == 1 and report["rows"]["included_stacks"] > 0, report
        assert report["source_inventory_rows"] == sum(report["rows"].values())
        assert bridge("import", first)["result"] == "imported"
        assert bridge("verify", first)["result"] == "verified"
        assert bridge("import", first)["result"] == "already_imported"
        balances = json.loads(run([str(binary), "show", str(public)]))
        assert next(row["quantity"] for row in balances if row["item_id"] == 104) == expected
        run([str(binary), "show", str(pid)], ok=False)
        run([str(binary), "adjust", str(public), "1", "post-cutover", "104:1"])
        assert bridge("import", first)["result"] == "already_imported"
        bridge("verify", first, ok=False)
        assert next(row["quantity"] for row in json.loads(run([str(binary), "show", str(public)]))
                    if row["item_id"] == 104) == expected + 1

        # A different snapshot cannot replace the committed opening balances.
        with closing(sqlite3.connect(state / "game.sqlite")) as db, db:
            db.execute("UPDATE realm_public_uids SET uid=? WHERE player_id=?", (public+1, pid))
        other = root / "other.zip"
        migrate.backup(state, other)
        bridge("import", other, ok=False)
        # An unmapped pre-native role ID must not become someone else's public UID.
        ambiguous = root / "legacy"
        ambiguous.mkdir()
        with closing(sqlite3.connect(ambiguous / "identity.sqlite3")) as authority, authority:
            authority.execute("CREATE TABLE profiles(slot TEXT)")
        with closing(sqlite3.connect(ambiguous / "game.sqlite")) as legacy, legacy:
            legacy.executescript("CREATE TABLE players(player_id INTEGER PRIMARY KEY);"
                                 "INSERT INTO players VALUES(1);"
                                 "CREATE TABLE items(player_id,item_id,item_detail_blob);"
                                 "CREATE TABLE items_s(player_id,instance_id,item_detail_blob);")
        bad = root / "ambiguous.zip"
        migrate.backup(ambiguous, bad)
        bridge("scan", bad, ok=False)
        # Vary pack/metadata on valid templates. Only the plain balance is importable.
        with closing(sqlite3.connect(ambiguous / "game.sqlite")) as legacy, legacy:
            legacy.executescript("CREATE TABLE realm_public_uids(player_id,uid);"
                                 "INSERT INTO realm_public_uids VALUES(1,1000002)")
            for item_id, pack, extras in ((101, pb.ItemDetail.PackType_TempStorageArea, False),
                                          (104, pb.ItemDetail.PackType_Inventory, True)):
                d = pb.ItemDetail(pack_type=pack)
                d.main_item.item_id = d.main_item.base_item.item_id = item_id
                d.main_item.base_item.num = 9
                d.main_item.item_tag = pb.EBagItemTag_Currency
                if extras:
                    d.extras.add().CopyFrom(d.main_item)
                legacy.execute("INSERT INTO items VALUES(1,?,?)", (item_id, d.SerializeToString()))
        scoped = root / "scoped.zip"
        migrate.backup(ambiguous, scoped)
        assert bridge("scan", scoped)["rows"] == {"excluded_additional_fields": 1, "excluded_other_pack": 1}
        print(json.dumps(report, sort_keys=True))


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve())
