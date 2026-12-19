"""Build public authored scenery and starter appearance from a fresh, disposable OF 1.1.12 role."""
import argparse
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory


def build_clothing(source, dest):
    # Null marks a known placeholder without a model. Unknown IDs may be
    # supplied by a custom client. Character defaults come from starter-main.pb.
    catalog = json.loads((source / "resources/data/Fashion.json").read_text(encoding="utf-8-sig"))
    clothing = {r["i_d"]: r.get("new_fashion_type", 0) if r.get("asset_full_name") else None
                for r in catalog["fashion_info"]["datas"]}
    (dest / "clothing.json").write_text(json.dumps(clothing, sort_keys=True, separators=(",", ":")) + "\n", encoding="ascii")


def build(source, dest):
    platform = "win64" if sys.platform == "win32" else "linux-x86_64"
    sys.path[:0] = [str(source / p) for p in ("app", "app/upstream", "tests", "vendor/common", "vendor/" + platform)]
    from local_game_service import LocalGameService, MsgId, pb
    from local_identity import LocalIdentity
    from test_game_realm import login, join, next_msg
    from test_native_gacha import call

    with TemporaryDirectory() as temp:
        state = Path(temp)
        identity = LocalIdentity(state / "identity.sqlite3")
        service = LocalGameService(identity, state, source / "resources", port=0)
        service.start()
        try:
            role = identity.create_profile("场景模板")
            sock, _, _ = login(service.port, identity.issue_ticket(*role))
            with sock:
                _, first = join(sock)
                dest.mkdir(parents=True, exist_ok=True)
                starter = first.data.players[0]
                actor = pb.ScenePlayer(phone_case=starter.phone_case)
                actor.team.CopyFrom(starter.team)
                for _, member in actor.team.ListFields():
                    member.ClearField("pos")
                    member.ClearField("rot")
                (dest / "actor.pb").write_bytes(actor.SerializeToString(deterministic=True))
                build_clothing(source, dest)
                for scene in sorted(service.scene_ids):
                    if scene == first.data.scene_id:
                        data = first.data
                    else:
                        status = call(sock, "ChangeSceneChannel", scene + 10000, scene_id=scene, channel_label=1)
                        assert status.status == pb.StatusCode_OK, scene
                        data = next_msg(sock, MsgId.SceneDataNotice, pb.SceneDataNotice).data
                    # Catalog flag IDs are selected by the upstream static scene
                    # rule. Player inventory, claims, mutable devices, moon spots,
                    # residents, private garden settings and chat are excluded.
                    static = pb.SceneData(scene_id=scene, flag_ids=data.flag_ids)
                    for group in data.collections:
                        assert not group.item_map and not group.exp
                        static.collections.add(type=group.type, level=group.level)
                    (dest / f"{scene}.pb").write_bytes(static.SerializeToString(deterministic=True))
                    print(scene, len(static.flag_ids), [(f.name,len(v)) for f,v in data.ListFields() if f.is_repeated and len(v)])
        finally:
            service.stop()


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--source", type=Path, required=True)
    args = cli.parse_args()
    build(args.source.resolve(), Path(__file__).with_name("templates"))
