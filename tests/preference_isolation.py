"""A native PostgreSQL write must complete while every legacy gameplay worker is blocked."""
import argparse
from contextlib import ExitStack
import os
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
from threading import Event, Lock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
import of_rebuild


def run(source, build):
    of_rebuild.load_legacy(source)
    sys.path.insert(0, str(source / "tests"))
    import archive
    import realm_hotpath
    import shared_input
    from local_game_service import LocalGameService, MsgId, pb
    from local_game_wire import encode
    from local_identity import LocalIdentity
    from test_game_realm import login, join, next_msg
    from test_game_archive import put

    with TemporaryDirectory() as tmp, ExitStack() as stack:
        state = Path(tmp)
        identity = LocalIdentity(state / "identity.sqlite3")
        game = LocalGameService(identity, state, source / "resources", port=0)
        store = archive.Archive(of_rebuild.library(build, "rebuild_archive"), os.environ["OFSF_DATABASE_URL"], 2)
        stack.callback(store.close)
        archive.connect_state(state, store)
        realm_hotpath.install(game, of_rebuild.library(build, "rebuild_realm"))
        archive.install(game, store)
        shared_input.install(game, workers=2)
        game.start()
        stack.callback(game.stop)
        sockets, slots = [], []
        for i in range(3):
            role = identity.create_profile(f"Isolation{i}")
            sock, _, _ = login(game.port, identity.issue_ticket(*role))
            sockets.append(stack.enter_context(sock))
            slots.append(role[0])
            join(sock)
        previous = game._handle
        busy, lock, started = Event(), Lock(), set()

        def observe(session, msg, packet, body):
            if msg == MsgId.ChangeHeadReq:
                with lock:
                    started.add(session.player_id)
                    if len(started) == 2:
                        busy.set()
            return previous(session, msg, packet, body)
        game._handle = observe
        change = encode(MsgId.ChangeHeadReq, pb.ChangeHeadReq(head=9005).SerializeToString(), 7100)
        with game.storage_lock:
            for client in sockets[:2]:
                client.sendall(change)
            assert busy.wait(3), "Legacy workers were not both executing the blocked command"
            sockets[2].settimeout(3)
            assert put(sockets[2], "audio", "on").status == pb.StatusCode_OK
            assert store.call("get", slot=slots[2], key="audio") == "on"
        for client in sockets[:2]:
            assert next_msg(client, MsgId.ChangeHeadRsp, pb.ChangeHeadRsp).status == pb.StatusCode_OK
        stats = game.listener.input_stats()
        assert stats["dispatched"]["preferences"] >= 1
        assert sum(stats["queue_counts"]["preferences"]) >= 1
        print("PASS native setting committed while both legacy workers waited on SQLite; both profile writes resumed.")


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    cli.add_argument("--build-dir", type=Path, default=ROOT / "target" / "release")
    args = cli.parse_args()
    run(args.legacy.resolve(), args.build_dir.resolve())
