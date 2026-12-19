"""Native home decoration over real TCP, including stopped SQLite/PG cutover and export."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager, ExitStack
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Event

sys.path.insert(0, str(Path(__file__).resolve().parent))
from archive_roundtrip import ROOT, of_rebuild, serving, test_ports


def run(build, original):
    legacy = of_rebuild.load_legacy(original)
    sys.path.insert(0, str(original / "tests"))
    from local_game_service import LocalGameService, MsgId, pb
    from local_identity import LocalIdentity
    from test_game_realm import login, join, next_msg
    from test_native_gacha import call

    def decor(pos, template):
        return pb.RoomDecorData(pos_id=pos, decor_id=template, item_id=template)

    def visit(sock, uid, seq):
        assert call(sock, "ChangeSceneChannel", seq, channel_label=uid, scene_id=9999).status == pb.StatusCode_OK
        return list(next_msg(sock, MsgId.SceneDataNotice, pb.SceneDataNotice).data.room_decor_list)

    lamp, wall = 5050998, 5050999
    with TemporaryDirectory(prefix="ofsf-decor-") as temp:
        state = Path(temp)
        identity = LocalIdentity(state / "identity.sqlite3")
        owner, visitor = (identity.create_profile(name) for name in ("房主", "访客"))
        game, http = test_ports()
        pg = dict(os.environ, OF_GAME_PORT=str(game), OF_HTTP_PORT=str(http),
                  OF_BIND="127.0.0.1", OF_GAME_HOST="127.0.0.1")
        old = pg.copy()
        if not old.pop("OFSF_DATABASE_URL", None):
            raise RuntimeError("Set OFSF_DATABASE_URL to a disposable PostgreSQL database")
        cmd = [sys.executable, "-B", str(ROOT / "of_rebuild.py"), "--state", str(state),
               "--legacy", str(original), "--build-dir", str(build)]
        marker = legacy.control_files(state)

        @contextmanager
        def enter(profile):
            sock, _, uid = login(game, identity.issue_ticket(*profile))
            with sock:
                join(sock)
                yield sock, uid

        with serving(cmd, old, marker), enter(owner):
            pass
        # Give this disposable role the two native furniture items while stopped.
        with closing(sqlite3.connect(state / "game.sqlite")) as db, db:
            pid, = db.execute("SELECT player_id FROM private_slots WHERE slot=?", (owner[0],)).fetchone()
            for item_id in (lamp, wall):
                item = pb.ItemDetail()
                item.main_item.item_id = item_id
                item.main_item.item_tag = pb.EBagItemTag_Furniture
                item.main_item.base_item.num = 1
                db.execute("INSERT OR REPLACE INTO items VALUES(?,?,?)", (pid, item_id, item.SerializeToString()))
        with serving(cmd, old, marker), enter(owner) as (a, uid):
            assert not visit(a, uid, 10)
            assert call(a, "SetRoomDecor", 11, decor_list=[decor(1, lamp)]).status == pb.StatusCode_OK
        with serving(cmd, pg, marker), enter(owner) as (a, uid), enter(visitor) as (b, guest_uid):
            assert visit(a, uid, 12) == [decor(1, lamp)]
            assert visit(b, uid, 13) == [decor(1, lamp)]
            patch = [decor(1, 0), decor(5, wall)]
            assert call(b, "SetRoomDecor", 14, decor_list=patch).status == pb.StatusCode_BAD_REQ
            assert call(a, "SetRoomDecor", 15, decor_list=[decor(1, 0), decor(5, lamp)]).status == pb.StatusCode_BAD_REQ
            assert call(a, "SetRoomDecor", 16, decor_list=patch).status == pb.StatusCode_OK
            assert list(next_msg(b, MsgId.RoomDecorNotice, pb.RoomDecorNotice).decor_list) == patch
            assert call(a, "SetRoomDecor", 16, decor_list=patch).status == pb.StatusCode_OK
            assert not visit(b, guest_uid, 17)
            assert visit(b, uid, 18) == [decor(5, wall)]
            with closing(sqlite3.connect(state / "game.sqlite")) as db:
                assert not db.execute("SELECT 1 FROM player_kv WHERE ns='room_decor'").fetchone()
                try:
                    db.execute("INSERT INTO player_kv VALUES(?,'room_decor','1',?)", (pid, b"stale"))
                except sqlite3.IntegrityError as error:
                    assert "PostgreSQL" in str(error)
                else:
                    raise AssertionError("Legacy SQL writer was not fenced")
        with serving(cmd, pg, marker), enter(visitor) as (b, _):
            assert visit(b, uid, 19) == [decor(5, wall)]
        subprocess.run(cmd + ["export-archive"], env=pg, check=True, timeout=60)
        with serving(cmd, old, marker), enter(visitor) as (b, _):
            assert visit(b, uid, 20) == [decor(5, wall)]
        # Pause a validated edit before PG, then lose the reply to a real commit.
        # Both sessions use the native TCP handler; the injected fault lives only
        # in this test's process and leaves the real database transaction intact.
        import archive
        import decor as layouts
        from unittest.mock import patch
        with ExitStack() as lifecycle:
            host = LocalGameService(identity, state, original / "resources", port=game)
            store = archive.Archive(of_rebuild.library(build, "rebuild_archive"), pg["OFSF_DATABASE_URL"], 4)
            lifecycle.callback(store.close)
            archive.connect_state(state, store)
            native_call = store.call

            def lose_activation(op, **params):
                value = native_call(op, **params)
                if op == "decor" and params["command"]["action"] == "ready":
                    raise RuntimeError("Fault injection after import commit")
                return value

            with patch.object(store, "call", lose_activation):
                try:
                    layouts.connect_state(state, store)
                except RuntimeError as error:
                    assert str(error) == "Fault injection after import commit"
                else:
                    raise AssertionError("Expected interrupted decoration activation")
            with closing(sqlite3.connect(state / "game.sqlite")) as db:
                assert db.execute("SELECT count(*) FROM player_kv WHERE ns='room_decor'").fetchone() == (1,)
                try:
                    db.execute("DELETE FROM player_kv WHERE ns='room_decor'")
                except sqlite3.IntegrityError as error:
                    assert "PostgreSQL" in str(error)
                else:
                    raise AssertionError("Unfinished import did not fence old deletes")
            snapshot = layouts.connect_state(state, store)
            host.start()
            lifecycle.callback(host.stop)
            lifecycle.callback(layouts.install(host, store, snapshot))
            request_call = store.call
            blocked, proceed = Event(), Event()

            def lose_reply(op, **params):
                if op == "decor" and params["command"]["action"] == "change":
                    blocked.set()
                    assert proceed.wait(15), "Unrelated room was blocked by the owner edit"
                    request_call(op, **params)
                    raise RuntimeError("Fault injection after commit")
                return request_call(op, **params)

            with enter(owner) as (a, uid), enter(visitor) as (b, guest_uid), \
                    patch.object(store, "call", lose_reply), ThreadPoolExecutor(1) as pool:
                assert visit(a, uid, 21) == [decor(5, wall)]
                assert not visit(b, guest_uid, 22)
                patch_rows = [decor(5, 0), decor(1, lamp)]
                deferred = pool.submit(call, a, "SetRoomDecor", 23, decor_list=patch_rows)
                try:
                    assert blocked.wait(10)
                    assert visit(b, uid, 24) == [decor(5, wall)]
                finally:
                    proceed.set()
                assert deferred.result(10).status == pb.StatusCode_FAIL
                repaired = next_msg(b, MsgId.RoomDecorNotice, pb.RoomDecorNotice)
                assert sorted(repaired.decor_list, key=lambda item: item.pos_id) == [decor(1, lamp), decor(5, 0)]
                assert not visit(b, guest_uid, 25)
                assert visit(b, uid, 26) == [decor(1, lamp)]
            committed, release = Event(), Event()

            def delay_ack(op, **params):
                result = native_call(op, **params)
                if op == "decor" and params["command"]["action"] == "change":
                    committed.set()
                    assert release.wait(15)
                return result

            with enter(owner) as (a, uid), patch.object(store, "call", delay_ack), ThreadPoolExecutor(1) as pool:
                assert visit(a, uid, 27) == [decor(1, lamp)]
                late = pool.submit(call, a, "SetRoomDecor", 28, decor_list=[decor(5, wall)])
                try:
                    assert committed.wait(10)
                    with closing(sqlite3.connect(state / "game.sqlite")) as db, db:
                        db.execute("DELETE FROM private_slots WHERE slot=?", (owner[0],))
                    archive.purge_deleted(state, store)
                    assert owner[0] not in snapshot
                finally:
                    release.set()
                assert late.result(10).status == pb.StatusCode_FAIL
                assert owner[0] not in snapshot
            assert layouts.call(store, "read", slot=owner[0]) == []
        print("PASS native TCP room decor: SQLite import, owner and guest, atomic edit, "
              "notice, replay, room isolation, stale-writer fence, restart, offline export, "
              "interrupted activation, cross-player progress, uncertain commit reconciliation and cascading erasure")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--build-dir", type=Path, default=ROOT / "target" / "debug")
    parser.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    args = parser.parse_args()
    run(args.build_dir.resolve(), args.legacy.resolve())
