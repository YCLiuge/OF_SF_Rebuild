"""Check the 40-member fanout, native sequences, weighted yielding and worker fallback over TCP."""
import argparse
from contextlib import ExitStack
import os
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT))
import of_rebuild


def run(build, source, limit):
    of_rebuild.load_legacy(source)
    sys.path.insert(0, str(source / "tests"))
    import realm_hotpath
    import shared_input
    from local_game_service import LocalGameService, MsgId, pb
    from local_game_wire import encode, receive
    from local_identity import LocalIdentity
    from realm_rules import configure
    from test_game_realm import login, join_after_intro

    def move(x, repeats=1):
        msg = pb.PlayerSceneRecordReq()
        for _ in range(repeats):
            msg.data.char_recorder_data_lst.add(char_id=101001).pos.x = x
        return encode(MsgId.PlayerSceneRecordReq, msg.SerializeToString(), x)

    def expect(sock, uid, x):
        for _ in range(2048):
            header, body = receive(sock)
            if header.msg_id == MsgId.PlayerSceneSyncDataNotice:
                player = pb.PlayerSceneSyncDataNotice.FromString(body).data[0]
                assert player.player_id == uid and player.data[0].char_recorder_data_lst[0].pos.x == x
                return header.seq_id
        raise AssertionError(("missing movement", x))

    with TemporaryDirectory() as tmp, ExitStack() as stack:
        state = Path(tmp)
        configure(state, {"game_connections": 50})
        identity = LocalIdentity(state / "identity.sqlite3")
        game = LocalGameService(identity, state, source / "resources", port=0)
        with patch.dict(os.environ, OF_SCENE_INLINE_MAX_PEERS=str(limit)):
            realm_hotpath.install(game, of_rebuild.library(build, "rebuild_realm"))
        shared_input.install(game, workers=4)
        game.start()
        stack.callback(game.stop)
        clients = []
        for i in range(40):
            role = identity.create_profile(f"Fanout{i}")
            client, _, uid = login(game.port, identity.issue_ticket(*role))
            stack.enter_context(client)
            _, scene = join_after_intro(client)
            assert (scene.data.scene_id, scene.data.channel_id) == (9999, 1)
            if i == 0:
                sender_uid = uid
            clients.append(client)
        clients[0].sendall(move(110))
        seq = [expect(client, sender_uid, 110) for client in clients]
        stats = game.listener.input_stats
        before = stats()
        clients[0].sendall(b"".join(move(x) for x in range(111, 119)))
        for i, client in enumerate(clients):
            for x in range(111, 119):
                seq[i] = (seq[i] % 0xffffffff) + 1
                assert expect(client, sender_uid, x) == seq[i]
        after = stats()
        direct = after["movements"]["direct"] - before["movements"]["direct"]
        worker = after["movements"]["worker"] - before["movements"]["worker"]
        yields = after["recipient_budget_yields"] - before["recipient_budget_yields"]
        recipients = after["direct_recipients"] - before["direct_recipients"]
        assert after["inline_max_peers"] == limit and direct + worker == 8
        if limit < 40:
            assert direct == recipients == yields == 0
        else:
            assert direct and recipients == 40 * direct and yields > 0
        long_packet = move(120, repeats=256)
        assert len(long_packet) > 2150
        clients[0].sendall(long_packet)
        for i, client in enumerate(clients):
            assert expect(client, sender_uid, 120) == (seq[i] % 0xffffffff) + 1
        assert stats()["movements"]["worker"] == after["movements"]["worker"] + 1
        print(f"PASS 40 native peers, limit={limit}, direct={direct}, worker={worker}, "
              f"visited={recipients}, recipient yields={yields}; all sequences and long-frame fallback verified",
              flush=True)


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--build-dir", type=Path, default=ROOT / "target" / "release")
    cli.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    args = cli.parse_args()
    for threshold in (32, 48):
        run(args.build_dir.resolve(), args.legacy.resolve(), threshold)
