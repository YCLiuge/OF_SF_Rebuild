"""Exercise native login, live joins, movement and room isolation with a historical party."""
from argparse import ArgumentParser
from contextlib import ExitStack, closing
from itertools import count
import os
from pathlib import Path
import secrets
import socket
import sys
from urllib.parse import urlsplit

from archive_roundtrip import of_rebuild, test_ports
from rust_scene_federation import database, native_process, request


def run(binary, legacy, baseline):
    assert urlsplit(os.environ["OFSF_DATABASE_URL"]).hostname == "127.0.0.1"
    of_rebuild.load_legacy(legacy)
    sys.path.insert(0, str(legacy / "tests"))
    from test_game_realm import encode, join, login, MsgId, next_msg, pb, receive

    http, game = test_ports()
    packets = count(7000)

    def rpc(stream, name, **fields):
        packet = next(packets)
        body = getattr(pb, name + "Req")(**fields)
        stream.sendall(encode(getattr(MsgId, name + "Req"), body.SerializeToString(), packet))
        while True:
            header, data = receive(stream)
            if header.msg_id == getattr(MsgId, name + "Rsp") and header.packet_id == packet:
                return getattr(pb, name + "Rsp").FromString(data)

    def barrier(stream):
        packet = next(packets)
        body = pb.PlayerPingReq().SerializeToString()
        stream.sendall(encode(MsgId.PlayerPingReq, body, packet))
        frames = []
        for _ in range(300):
            header, data = receive(stream)
            if header.msg_id == MsgId.PlayerPingRsp and header.packet_id == packet:
                return frames
            frames.append((header.msg_id, data))
        raise AssertionError("no ping reply")

    def roster(frames, uid, action=pb.SceneActionType_ENTER):
        return [entry.player for msg, raw in frames if msg == MsgId.ServerSceneSyncDataNotice
                for row in pb.ServerSceneSyncDataNotice.FromString(raw).data if row.player_id == uid
                for entry in row.server_data if entry.action_type == action]

    def post(action, **data):
        status, response = request(http, "POST", "/local/v1/accounts/" + action, data)
        assert status in (200, 201), (status, response.get("error"))
        return response

    with ExitStack() as stack:
        dsn, query = stack.enter_context(database())
        env = dict(os.environ, OFSF_DATABASE_URL=dsn, OF_ACCOUNT_REGISTRATION="open")
        stack.enter_context(native_process(binary, legacy / "resources", env, http, game))

        def profile(name, channel, party=None):
            account = post("register", username="visibility-" + name, nickname="场景" + name,
                           password=secrets.token_urlsafe(24))
            slot = account["slot"]
            assert slot.isascii() and all(c.isalnum() or c in "_-" for c in slot)
            patch = f",party=decode('{party.SerializeToString().hex()}','hex')" if party else ""
            query(f"UPDATE of_native_players SET scene=9999,channel={channel},continued_login=true{patch} WHERE slot='{slot}'")
            return post("launch", slot=slot, ticket=account["ticket"])

        def enter(grant, restored):
            resource = "5000-01-01-00-00-00" if restored else "2026-01-01-00-00-00"
            stream, _, uid = login(game, grant["ticket"], resource_version=resource, reconnect=True)
            stack.enter_context(closing(stream))
            main, snapshot = join(stream)
            assert snapshot.data.scene_id == 9999
            return stream, uid, main, snapshot.data

        def donors(viewer):
            barrier(viewer)
            party = pb.Team(char1=202003, char2=202004)
            source, uid, own, _ = enter(profile("Donor", 1, party), True)
            assert own.team == party
            visible, = roster(barrier(viewer), uid)
            expected = (202001, 202001 if baseline else 202002)
            assert (visible.team.char1.char_id, visible.team.char2.char_id) == expected
            late, _, _, snapshot = enter(profile("Late", 1), False)
            existing = next(p for p in snapshot.players if p.player_id == uid)
            assert existing.team == visible.team
            barrier(late)
            barrier(source)
            motion = pb.PlayerSceneRecordReq(data=pb.PlayerRecorderData(
                char_recorder_data_lst=[
                    pb.CharacterRecorderData(char_id=202003, pos=pb.Vector3(x=4000)),
                    pb.CharacterRecorderData(char_id=202004, pos=pb.Vector3(x=4012)),
                ]
            ))
            source.sendall(encode(MsgId.PlayerSceneRecordReq, motion.SerializeToString(), next(packets)))
            for stream, ids in [(source, (202003, 202004)), (viewer, expected), (late, expected)]:
                changed = [pb.PlayerSceneSyncDataNotice.FromString(raw).data for msg, raw in barrier(stream)
                           if msg == MsgId.PlayerSceneSyncDataNotice]
                record, = [data for frame in changed for row in frame if row.player_id == uid for data in row.data]
                assert tuple(c.char_id for c in record.char_recorder_data_lst) == ids

        def android_recovery(grant, visible, other):
            stream = stack.enter_context(closing(socket.create_connection(("127.0.0.1", game), 12)))
            verified = rpc(stream, "VerifyLoginToken", login_token=grant["ticket"])
            assert verified.status == pb.StatusCode_OK
            info = rpc(stream, "PlayerLogin", os_name="Android 14", is_reconnect=True,
                       resource_version="5000-01-01-00-00-00")
            assert info.status == pb.StatusCode_OK
            _, initial = join(stream)
            assert {m.player_id for m in initial.data.players} == visible | {verified.user_id}
            # Discard the handshake, as if the scene callback was still unattached.
            barrier(stream)
            recording = pb.PlayerSceneRecordReq(data=pb.PlayerRecorderData(char_recorder_data_lst=[
                pb.CharacterRecorderData(char_id=101001, pos=pb.Vector3(x=5345))
            ])).SerializeToString()
            for _ in range(4):
                stream.sendall(encode(MsgId.PlayerSceneRecordReq, recording, next(packets)))
            frames = barrier(stream)
            for uid in visible:
                assert len(roster(frames, uid)) == 1
            assert not roster(frames, verified.user_id) and not roster(frames, other)
            assert not any(msg == MsgId.SceneDataNotice for msg, _ in frames)

        old, old_uid, _, old_view = enter(profile("Observer", 1), False)
        other, other_uid, _, other_view = enter(profile("Other", 2), True)
        if other_view.channel_id != 2:
            assert rpc(other, "ChangeSceneChannel", scene_id=9999, channel_label=2).status == 1
            other_view = next_msg(other, MsgId.SceneDataNotice, pb.SceneDataNotice).data
        assert [m.player_id for m in old_view.players] == [old_uid]
        assert [m.player_id for m in other_view.players] == [other_uid]
        barrier(old)
        damaged = pb.Team(char1=999991, char2=101001)
        actor, uid, main, initial = enter(profile("Actor", 1, damaged), True)
        assert initial.channel_id == 1 and {m.player_id for m in initial.players} == {uid, old_uid}
        assert len(roster(barrier(actor), old_uid)) == 1
        appeared, = roster(barrier(old), uid)
        assert not roster(barrier(other), uid)
        own = initial.players[0]
        if baseline:
            assert main.team.char1 == 999991 and not own.team.HasField("char1")
            assert not appeared.team.HasField("char1") and appeared.team.char2.char_id == 101001
            donors(old)
            print("REPRO frozen native login emitted a missing lead; old resources received duplicate donor IDs")
            return
        for player in (own, appeared):
            assert player.player_id == uid and player.team.char1.char_id == 101001
            assert player.team.char1.HasField("pos") and player.team.char1.HasField("rot")
            assert player.team.char1.outfit_preset.clothes == 4011013
        assert (main.team.char1, main.team.char2) == (101001, 0)
        assert query(f"SELECT encode(party,'hex') FROM of_native_players WHERE uid={uid}") == [damaged.SerializeToString().hex()]

        move = pb.PlayerSceneRecordReq(data=pb.PlayerRecorderData(char_recorder_data_lst=[
            pb.CharacterRecorderData(char_id=101001, pos=pb.Vector3(x=3456, y=980, z=1012))
        ]))
        actor.sendall(encode(MsgId.PlayerSceneRecordReq, move.SerializeToString(), next(packets)))
        barrier(actor)
        assert any(msg == MsgId.PlayerSceneSyncDataNotice for msg, _ in barrier(old))
        assert not any(msg == MsgId.PlayerSceneSyncDataNotice for msg, _ in barrier(other))
        assert rpc(old, "ChangeSceneChannel", scene_id=9999, channel_label=2).status == 1
        moved = next_msg(old, MsgId.SceneDataNotice, pb.SceneDataNotice).data
        assert {m.player_id for m in moved.players} == {old_uid, other_uid}
        assert rpc(old, "ChangeSceneChannel", scene_id=9999, channel_label=1).status == 1
        back = next_msg(old, MsgId.SceneDataNotice, pb.SceneDataNotice).data
        returned = next(p for p in back.players if p.player_id == uid)
        assert returned.team.char1.pos.x == 3456 and returned.team.char1.char_id == 101001
        assert len(roster(barrier(old), uid)) == 1
        android_recovery(profile("Android", 1), {uid, old_uid}, other_uid)
        donors(old)
    print("PASS Android roster recovery, stale lead repair, same-room entry, unique legacy actors, movement and channel return")


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--legacy", type=Path, required=True)
    parser.add_argument("--baseline", action="store_true")
    args = parser.parse_args()
    run(args.binary.resolve(), args.legacy.resolve(), args.baseline)
