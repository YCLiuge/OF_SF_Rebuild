"""Force native PG replies, public movement and private chat to share one outbound sequence."""
import argparse
from contextlib import ExitStack, contextmanager
import os
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
from threading import Event, Thread, current_thread
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT))
import of_rebuild


def run(build, source):
    of_rebuild.load_legacy(source)
    sys.path.insert(0, str(source / "tests"))
    import archive
    import realm_hotpath
    import shared_input
    from local_game_service import LocalGameService, MsgId, pb
    from local_game_wire import encode, receive
    from local_identity import LocalIdentity
    from test_game_realm import join_after_intro, login, next_msg
    from test_native_gacha import call
    from test_native_movement_batch import movement

    def send(sock, name, packet, **fields):
        body = getattr(pb, name)(**fields).SerializeToString()
        sock.sendall(encode(getattr(MsgId, name), body, packet))

    def until(sock, msg_id, packet=None):
        while True:
            head, raw = receive(sock)
            if head.msg_id == msg_id and (packet is None or head.packet_id == packet):
                return head, raw

    with TemporaryDirectory() as tmp, ExitStack() as cleanup:
        state = Path(tmp)
        identity = LocalIdentity(state / "identity.sqlite3")
        store = archive.Archive(of_rebuild.library(build, "rebuild_archive"), os.environ["OFSF_DATABASE_URL"], 4)
        cleanup.callback(store.close)
        game = LocalGameService(identity, state, source / "resources", port=0)
        realm_hotpath.install(game, of_rebuild.library(build, "rebuild_realm"))
        shared_input.install(game, workers=8)
        game.start()
        cleanup.callback(game.stop)
        archive.connect_state(state, store)
        track, setting_waits, chat_started = Event(), Event(), Event()
        gate = game.rebuild_session_gate

        @contextmanager
        def observed(session):
            if track.is_set() and session.slot == target_slot:
                setting_waits.set()
            with gate(session):
                yield

        game.rebuild_session_gate = observed
        archive.install(game, store)
        players = []
        for name in ("GateMover", "GateReceiver", "GateOther"):
            slot, secret = identity.create_profile(name)
            sock, _, uid = login(game.port, identity.issue_ticket(slot, secret))
            cleanup.enter_context(sock)
            join_after_intro(sock)
            sock.settimeout(6)
            players.append((sock, uid, slot))
        (a, mover_uid, _), (b, target_uid, target_slot), (c, other_uid, _) = players
        assert call(c, "ChangeSceneChannel", 9000, scene_id=9999, channel_label=2).channel_id == 2
        next_msg(c, MsgId.SceneDataNotice, pb.SceneDataNotice)
        session = game.active[target_slot]
        first_room, second_room = session.scene_membership, game.active[players[2][2]].scene_membership
        with gate(session):
            with game.scene_lock.room(first_room, blocking=False) as same:
                assert same
                with gate(session):
                    assert not game.scene_lock.acquire(False)
            with game.scene_lock.room(second_room, blocking=False) as moved:
                assert not moved
            for incompatible in (game.scene_lock.room(second_room), game.scene_lock):
                try:
                    with incompatible:
                        raise AssertionError("Unexpected nested gate admission")
                except RuntimeError as exc:
                    assert "Release" in str(exc)
        # A writer may use either room while retaining exclusive admission.
        with game.scene_lock:
            with game.scene_lock.room(second_room) as admitted, gate(session):
                assert admitted
        movement(a, pos=281)
        until(a, MsgId.PlayerSceneSyncDataNotice)
        until(b, MsgId.PlayerSceneSyncDataNotice)
        send(b, "SetArchiveInfoReq", 9001, key="gate", value="before")
        start, _ = until(b, MsgId.SetArchiveInfoRsp, 9001)

        entered, resume = Event(), Event()
        original_move, original_handle = game._movement, game._handle
        def paused(session, pose):
            if pose.pos.x == 282:
                entered.set()
                assert resume.wait(10)
            return original_move(session, pose)

        def traced(session, kind, packet, body):
            if kind == MsgId.SendChatMsgReq and packet == 9004:
                chat_started.set()
            return original_handle(session, kind, packet, body)

        with patch.object(game, "_movement", new=paused), patch.object(game, "_handle", new=traced):
            track.set()
            movement(a, pos=282)
            try:
                assert entered.wait(5)
                send(b, "SetArchiveInfoReq", 9002, key="gate", value="after")
                assert setting_waits.wait(5)
                assert call(c, "SetArchiveInfo", 9003, key="other", value="while room one held").status == pb.StatusCode_OK
                send(c, "SendChatMsgReq", 9004, type=pb.ChatChannel_Private, player_id=target_uid, text="room gate")
                assert chat_started.wait(5)
            finally:
                resume.set()
        head, raw = until(c, MsgId.SendChatMsgRsp, 9004)
        assert pb.SendChatMsgRsp.FromString(raw).status == pb.StatusCode_OK
        seen = []
        seq = start.seq_id
        while len(seen) < 3:
            head, raw = receive(b)
            if head.seq_id:
                seq = 1 if seq == 0xffffffff else seq + 1
                assert head.seq_id == seq, (seq, head)
            if head.msg_id == MsgId.PlayerSceneSyncDataNotice:
                packet = pb.PlayerSceneSyncDataNotice.FromString(raw)
                assert packet.data[0].player_id == mover_uid
                assert packet.data[0].data[0].char_recorder_data_lst[0].pos.x == 282
                seen.append("move")
            elif head.msg_id == MsgId.ChatMsgNotice:
                packet = pb.ChatMsgNotice.FromString(raw)
                assert packet.msg.player_id == other_uid and packet.msg.text == "room gate"
                seen.append("chat")
            elif head.msg_id == MsgId.SetArchiveInfoRsp and head.packet_id == 9002:
                assert pb.SetArchiveInfoRsp.FromString(raw).value == "after"
                seen.append("archive")
        assert seen[0] == "move" and set(seen) == {"move", "chat", "archive"}

        # Hold a reply producer between sampling its room and acquiring that
        # room. A normal client transfer must make it fall back to the writer.
        captured, allow, done = Event(), Event(), Event()
        original_room = game.scene_lock.room
        observed_depth = []
        @contextmanager
        def delay_room(membership, blocking=True):
            if current_thread() is producer:
                captured.set()
                assert allow.wait(8)
            with original_room(membership, blocking) as admitted:
                yield admitted

        def take_gate():
            with gate(session):
                observed_depth.append(getattr(game.scene_lock.worker, "depth", 0))
            done.set()

        producer = Thread(target=take_gate)
        with patch.object(game.scene_lock, "room", new=delay_room):
            producer.start()
            try:
                assert captured.wait(5)
                assert call(b, "ChangeSceneChannel", 9005, scene_id=9999, channel_label=2).channel_id == 2
                next_msg(b, MsgId.SceneDataNotice, pb.SceneDataNotice)
            finally:
                allow.set()
                producer.join(8)
        assert done.is_set() and observed_depth == [1]
        print("PASS independent-room PG settings during frozen movement; contiguous native move, PG reply "
              "and private chat sequence; stale membership acquired exclusive gate after a real transfer.")


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--build-dir", type=Path, default=ROOT / "target" / "release")
    cli.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    args = cli.parse_args()
    run(args.build_dir.resolve(), args.legacy.resolve())
