"""Verify a realm-wide plaza stage across client editions, scene changes and reconnects."""
from argparse import ArgumentParser
from contextlib import closing, ExitStack
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import secrets
import sys
from time import monotonic, sleep
from urllib.parse import urlsplit

from archive_roundtrip import of_rebuild, test_ports, ROOT
from rust_scene_federation import database, native_process


def run(binary, legacy):
    assert urlsplit(os.environ["OFSF_DATABASE_URL"]).hostname == "127.0.0.1"
    of_rebuild.load_legacy(legacy)
    sys.path.insert(0, str(legacy / "tests"))
    from test_game_realm import join, login, MsgId, next_msg, pb
    from test_native_gacha import call

    http, game = test_ports()

    def plan():
        with closing(HTTPConnection("127.0.0.1", http, timeout=12)) as conn:
            conn.request("GET", "/private/resource-plan", headers={"X-OF-Resource-Plan": "plaza"})
            response = conn.getresponse()
            assert response.status == 200
            settings = json.loads(response.read())
            return settings["plaza_stage"], settings["plaza_stage_path"]

    def account(action, **payload):
        deadline = monotonic() + 5
        while True:
            with closing(HTTPConnection("127.0.0.1", http, timeout=30)) as conn:
                conn.request("POST", "/local/v1/accounts/"+action, json.dumps(payload),
                             headers={"Content-Type": "application/json"})
                response = conn.getresponse()
                result = json.loads(response.read())
                if (response.status == 409 and result.get("error") == "game_session_active"
                        and "resume" in payload and monotonic() < deadline):
                    sleep(.05)
                    continue
                assert response.status in (200, 201), (response.status, result.get("error"))
                return result

    with ExitStack() as stack:
        dsn, query = stack.enter_context(database())
        env = {k: v for k, v in os.environ.items() if not k.startswith(("OF_", "OFSF_"))}
        env.update(OFSF_DATABASE_URL=dsn, OF_ACCOUNT_REGISTRATION="open", OF_ADMIN_PORT="0")
        stack.enter_context(native_process(binary, legacy / "resources", env, http, game))
        expected = plan()
        paths = json.loads((ROOT / "crates/game-server/content/manager-calendar.json").read_bytes())["stage_paths"]
        assert expected[1] == paths[str(expected[0])]

        def register(name, channel):
            profile = account("register", username="stage-"+name, nickname="舞台"+name,
                              password=secrets.token_urlsafe(24))
            slot = profile["slot"]
            assert slot.isascii() and all(c.isalnum() or c in "_-" for c in slot)
            query(f"UPDATE of_native_players SET scene=9999,channel={channel},continued_login=true WHERE slot='{slot}'")
            return dict(slot=slot, ticket=profile["ticket"])

        def enter(access, edition):
            grant = account("launch", **access)
            access.pop("ticket", None)
            access["resume"] = grant["resume"]
            stream, _, uid = login(game, grant["ticket"], reconnect=True, resource_version=edition)
            stack.enter_context(closing(stream))
            _, scene = join(stream)
            assert plan() == expected
            return stream, uid, scene.data

        a = register("Tap", 1)
        b = register("Steam", 2)
        first, uid, _ = enter(a, "2026-11-07-22-39-35")
        other, peer, scene = enter(b, "2026-11-25-17-28-12")
        assert scene.channel_id == 2 and uid not in {p.player_id for p in scene.players}
        for index, (target, channel) in enumerate(((9999, 2), (1, 1), (9999, 1), (9999, 2))):
            assert call(first, "ChangeSceneChannel", 7100+index,
                        scene_id=target, channel_label=channel).status == pb.StatusCode_OK
            scene = next_msg(first, MsgId.SceneDataNotice, pb.SceneDataNotice).data
            assert (scene.scene_id, scene.channel_id) == (target, channel)
            assert (peer in {p.player_id for p in scene.players}) == (target == 9999 and channel == 2)
            assert plan() == expected
        first.close()
        _, again, scene = enter(a, "2026-11-25-19-54-41")
        assert again == uid and scene.scene_id == 9999
        assert plan() == expected
    print("PASS one canonical stage across two channels, a map round trip and mixed-edition re-login")


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT/"target/debug/of-game-server.exe")
    parser.add_argument("--legacy", type=Path, default=ROOT.parent/"OverField-Server")
    args = parser.parse_args()
    run(args.binary.resolve(), args.legacy.resolve())
