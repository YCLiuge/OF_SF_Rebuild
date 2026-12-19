"""Exercise the authorized owner APIs and compare repeated pages on a synthetic 10k roster."""
import argparse
from contextlib import ExitStack, closing
from pathlib import Path
from statistics import median
from tempfile import TemporaryDirectory
from threading import RLock
from time import perf_counter
from types import SimpleNamespace
from unittest.mock import patch
import sqlite3
import sys

ROOT = Path(__file__).resolve().parents[1]


def main(legacy):
    sys.path[:0] = [str(ROOT/"compat"), *(str(legacy/name) for name in (
        "app","app/upstream","vendor/common","vendor/win64" if sys.platform=="win32" else "vendor/linux-x86_64","tests"))]
    import management
    import realm_admin
    import realm_telemetry
    import test_account_admin_ops

    class Managed(test_account_admin_ops.LocalGameService):
        def start(self):
            self.uninstall = management.install(self)
            try:
                super().start()
            except BaseException:
                self.uninstall()
                raise

        def stop(self):
            try:
                super().stop()
            finally:
                self.uninstall()

    with patch.object(test_account_admin_ops, "LocalGameService", Managed), \
            patch.object(sys, "argv", ["test_account_admin_ops.py", "--resources", str(legacy/"resources")]):
        test_account_admin_ops.main()

    with TemporaryDirectory(prefix="of-management-") as folder, ExitStack() as cleanup:
        state = Path(folder)
        db = cleanup.enter_context(closing(sqlite3.connect(state/"identity.sqlite3")))
        db.executescript("CREATE TABLE profiles(slot TEXT PRIMARY KEY,nickname TEXT,created INTEGER);"
                         "CREATE TABLE realm_accounts(username TEXT PRIMARY KEY,slot TEXT UNIQUE);")
        slots = [f"role{i:05d}" for i in range(10000)]
        with db:
            db.executemany("INSERT INTO profiles VALUES(?,?,1700000001)", ((s,s) for s in slots))
            db.executemany("INSERT INTO realm_accounts VALUES(?,?)", ((s,s) for s in slots))
        disk = cleanup.enter_context(closing(sqlite3.connect(state/"game.sqlite")))
        disk.executescript("CREATE TABLE private_slots(slot TEXT PRIMARY KEY,player_id INTEGER UNIQUE);"
                           "CREATE TABLE players(player_id INTEGER PRIMARY KEY,player_name TEXT,level INTEGER,world_level INTEGER,"
                           "is_online INTEGER,garden_like_num INTEGER,create_time INTEGER,last_login_time INTEGER);"
                           "CREATE TABLE referral_presence(player INTEGER PRIMARY KEY,last_seen INTEGER);")
        with disk:
            disk.executemany("INSERT INTO private_slots VALUES(?,?)", ((s,i) for i,s in enumerate(slots,1)))
            disk.executemany("INSERT INTO players VALUES(?,?,1,1,1,0,1700000001,1700000002)",
                             ((i,s) for i,s in enumerate(slots,1)))
            disk.executemany("INSERT INTO referral_presence VALUES(?,1700000003)", ((i,) for i in range(1,len(slots)+1)))
        versions = lambda: (db.execute("PRAGMA data_version").fetchone(), disk.execute("PRAGMA data_version").fetchone())
        before = versions()
        game = SimpleNamespace(active={slot: SimpleNamespace(last_activity_at=1700000001+i) for i,slot in enumerate(slots)},
                               scene_lock=RLock(), capacity=lambda n=None: {"used":10000,"limit":16384},
                               _shared_input_installed=True, rebuild_archive_stats=lambda: {"reads":1})
        game.online_activity = lambda: {slot:s.last_activity_at for slot,s in game.active.items()}
        original_list = realm_telemetry.list_accounts
        def page(offset):
            return realm_admin.execute(state, "accounts.list", {"offset":offset, "limit":25}, None, live_game=game)

        start = perf_counter()
        expected = [page(n) for n in (0,25,50,75)]
        original_ms = (perf_counter()-start)*1000
        cleanup.callback(management.install(game))
        with patch.object(realm_telemetry, "list_accounts", wraps=original_list) as scans:
            start = perf_counter()
            actual = [page(n) for n in (0,25,50,75)]
            cold_window_ms = (perf_counter()-start)*1000
            assert expected == actual and scans.call_count == 1
            timings = []
            for _ in range(20):
                start = perf_counter()
                assert page(50) == expected[2]
                timings.append(1000*(perf_counter()-start))
            assert scans.call_count == 1
        def overview():
            return realm_admin.execute(state,"realm.telemetry",{},None,live_game=game)
        snap = overview()
        assert snap["runtime"]["input_mode"]=="shared" and snap["runtime"]["archive_stats"]=={"reads":1}
        assert snap["runtime"]["preference_backend"]=="PostgreSQL"
        second = overview()
        assert second["sampled_at_unix_ms"]==snap["sampled_at_unix_ms"]
        assert second["snapshot_age_ms"] >= snap["snapshot_age_ms"]
        assert before == versions()
        def deny(*_):
            raise PermissionError("role cannot access this operation")
        for op in ("accounts.list","realm.telemetry"):
            try:
                realm_admin.execute(state,op,{},None,authorize=deny,live_game=game)
            except PermissionError:
                pass
            else:
                raise AssertionError("Admin ACL bypassed on cache hit")
        print(f"PASS 10,000 staged accounts: four original pages {original_ms:.2f} ms; "
              f"four rebuilt pages {cold_window_ms:.2f} ms, 1 ranking query; "
              f"20 warm page requests median {median(timings):.3f} ms. SQLite data_version stable; ACL verified.")


if __name__=="__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("--legacy", type=Path, default=ROOT.parent/"OverField-Server")
    main(parser.parse_args().legacy.resolve())
