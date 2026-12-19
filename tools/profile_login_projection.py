"""Private per-role PC login notifications retained by the Rust role projector."""
import struct


def retain(message_id, body, scene_sent):
    from network.msg_id import MsgId
    from proto import net_pb2 as pb
    if message_id == MsgId.PackNotice:
        packet = pb.PackNotice.FromString(body)
        if not (packet.is_clear_temp_pack or packet.temp_pack_max_size):
            return b""
    elif message_id == MsgId.AchieveNotice and not scene_sent:
        return b""
    elif message_id not in (MsgId.BlessTreeNotice, MsgId.AchieveActionUnLockNotice,
                            MsgId.AchieveNotice, MsgId.ChatUnLockExpressionNotice,
                            MsgId.PetWarehouseLimitNotice):
        return b""
    return struct.pack(">II", message_id, len(body)) + body


def capture_starter(legacy, output):
    from pathlib import Path
    import sys
    from tempfile import TemporaryDirectory
    root = Path(__file__).resolve().parents[1]
    sys.path.insert(0, str(root))
    import of_rebuild
    of_rebuild.load_legacy(legacy)
    sys.path.insert(0, str(legacy / "tests"))
    from test_game_realm import LocalGameService, LocalIdentity, MsgId, encode, login, receive
    with TemporaryDirectory() as temp:
        state = Path(temp)
        identity = LocalIdentity(state / "identity.sqlite3")
        service = LocalGameService(identity, state, legacy / "resources", port=0)
        service.start()
        try:
            role = identity.create_profile("StarterFixture")
            stream, _, _ = login(service.port, identity.issue_ticket(*role))
            with stream:
                stream.sendall(encode(MsgId.PlayerMainDataReq, b"", 3) + encode(MsgId.PlayerPingReq, b"", 4))
                out = bytearray()
                sequence = []
                scene_sent = False
                while True:
                    h, raw = receive(stream)
                    if h.msg_id == MsgId.PlayerPingRsp:
                        break
                    scene_sent |= h.msg_id == MsgId.SceneDataNotice
                    retained = retain(h.msg_id, raw, scene_sent)
                    if retained:
                        out.extend(retained)
                        sequence.append((h.msg_id, len(raw)))
                assert {1400, 2584, 2010, 1940, 4538} <= {k for k, _ in sequence}
                output.write_bytes(out)
                print(sequence)
        finally:
            service.stop()


if __name__ == "__main__":
    import argparse
    from pathlib import Path
    args = argparse.ArgumentParser()
    args.add_argument("--legacy", type=Path, required=True)
    args.add_argument("--output", type=Path, required=True)
    config = args.parse_args()
    capture_starter(config.legacy.resolve(), config.output)
