"""Check native scene costumes on wardrobe updates, re-entry and mixed-resource snapshots."""
from argparse import ArgumentParser
from contextlib import ExitStack, closing
import os
from pathlib import Path
import secrets
from socket import create_connection
import sys
from time import monotonic, sleep
from urllib.parse import urlsplit

from archive_roundtrip import of_rebuild, test_ports
from rust_native_tls import http_json
from rust_scene_federation import database, native_process


def run(binary, legacy, baseline):
    assert urlsplit(os.environ["OFSF_DATABASE_URL"]).hostname == "127.0.0.1"
    of_rebuild.load_legacy(legacy)
    sys.path.insert(0, str(legacy / "tests"))
    from test_game_realm import join, login, MsgId, pb, receive
    from test_native_gacha import call

    http, game = test_ports()
    party = pb.Team(char1=101001, char2=102004)
    partial = pb.OutfitPreset(pend_pelvis=4645001, outfit_hide_info=pb.OutfitHideInfo(hide_orn=True))

    def post(action, **fields):
        deadline = monotonic() + 5
        while True:
            # A debug build's password hash can exceed the health probe's 3s timeout.
            with create_connection(("127.0.0.1", http), timeout=30) as sock:
                status, result = http_json(sock, "POST", "/local/v1/accounts/" + action, fields)
            # LEAVE reaches peers before the disconnect transaction clears the resume ticket's epoch.
            if (action == "launch" and "resume" in fields and status == 409
                    and result.get("error") == "game_session_active" and monotonic() < deadline):
                sleep(0.05)
                continue
            assert status in (200, 201), (status, result.get("error"))
            return result

    def event(stream, uid, action):
        for _ in range(300):
            head, raw = receive(stream)
            if head.msg_id != MsgId.ServerSceneSyncDataNotice:
                continue
            for row in pb.ServerSceneSyncDataNotice.FromString(raw).data:
                if row.player_id == uid:
                    for update in row.server_data:
                        if update.action_type == action:
                            return update.player
        raise AssertionError(("missing scene event", uid, action))

    def snapshot(data, uid):
        player, = [p for p in data.players if p.player_id == uid]
        return player

    def check(player, restored, stage):
        assert player.player_id == actor_id, stage
        lead, second = player.team.char1, player.team.char2
        assert (lead.char_id, second.char_id) == (101001, 102004 if restored else 102002), stage
        for member, body in [(lead, (4011012, 4011013)), (second, (4012022, 4012023))]:
            look = member.outfit_preset
            if member is second and not restored:
                # The legacy projection replaces the entire hidden costume.
                assert (look.hat, look.hair, look.clothes) == (4012021, *body), stage
                assert not look.pend_pelvis, stage
                continue
            expected = (0, 0) if baseline else body
            actual = (look.hair, look.clothes)
            assert actual == expected, (stage, member.char_id, actual, expected)
            assert look.pend_pelvis == 4645001 and look.hide_info.hide_orn, stage
            assert look.pend_pelvis_dye_scheme.is_un_lock, stage

    with ExitStack() as stack:
        dsn, query = stack.enter_context(database())
        env = {k: v for k, v in os.environ.items() if not k.startswith(("OF_", "OFSF_"))}
        env.update(OFSF_DATABASE_URL=dsn, OF_ACCOUNT_REGISTRATION="open", OF_ADMIN_PORT="0")
        stack.enter_context(native_process(binary, legacy / "resources", env, http, game))

        def register(name, team=None):
            account = post("register", username="outfit-" + name, nickname="外观" + name,
                           password=secrets.token_urlsafe(24))
            slot = account["slot"]
            assert slot.isascii() and all(c.isalnum() or c in "_-" for c in slot)
            patch = f",party=decode('{team.SerializeToString().hex()}','hex')" if team else ""
            query(f"UPDATE of_native_players SET scene=9999,channel=1,continued_login=true{patch} WHERE slot='{slot}'")
            return dict(slot=slot, ticket=account["ticket"])

        def enter(access, restored):
            grant = post("launch", **access)
            access.pop("ticket", None)
            access["resume"] = grant["resume"]
            resource = "5000-01-01-00-00-00" if restored else "2026-01-01-00-00-00"
            stream, _, uid = login(game, grant["ticket"], reconnect=True, resource_version=resource)
            stack.enter_context(closing(stream))
            main, scene = join(stream)
            assert (scene.data.scene_id, scene.data.channel_id) == (9999, 1)
            return stream, uid, main, scene.data

        observer = register("Viewer")
        owner = register("Actor", party)
        viewer, viewer_id, _, _ = enter(observer, False)
        actor, actor_id, main, _ = enter(owner, True)
        assert main.team == party
        initial = event(viewer, actor_id, pb.SceneActionType_ENTER)
        assert initial.team.char1.outfit_preset.clothes == 4011013
        assert initial.team.char2.char_id == 102002

        # Save through the real wardrobe protocol, including the restored character
        # whose raw Character.json has no hair or clothes.
        for packet, cid in enumerate((party.char1, party.char2), 7000):
            reply = call(actor, "OutfitPresetUpdate", packet, char_id=cid, preset=partial)
            assert reply.status == pb.StatusCode_OK and reply.preset == partial
            check(event(viewer, actor_id, pb.SceneActionType_UPDATE_FASHION), False, "live wardrobe")

        actor.close()
        event(viewer, actor_id, pb.SceneActionType_LEAVE)
        actor, again, main, data = enter(owner, True)
        assert again == actor_id and main.team == party
        for cid in (party.char1, party.char2):
            saved = next(c for c in main.characters if c.character_id == cid)
            assert saved.outfit_presets[saved.in_use_outfit_preset_index] == partial
        check(snapshot(data, actor_id), True, "owner re-login")
        check(event(viewer, actor_id, pb.SceneActionType_ENTER), False, "legacy live entry")

        for restored in (False, True):
            viewer.close()
            event(actor, viewer_id, pb.SceneActionType_LEAVE)
            viewer, again, _, data = enter(observer, restored)
            assert again == viewer_id
            check(snapshot(data, actor_id), restored, "viewer re-login")

        if not baseline:
            # Use the actual worn item and independently observe every committed region.
            clothes = 4011013
            preset = pb.OutfitPreset(clothes=clothes)
            reply = call(actor, "OutfitPresetUpdate", 7100, char_id=party.char1, preset=preset)
            assert reply.status == pb.StatusCode_OK
            event(viewer, actor_id, pb.SceneActionType_UPDATE_FASHION)
            for item, count in ((404, 4), (402, 1)):
                stack_item = pb.ItemDetail(main_item=pb.ItemInfo(
                    item_id=item, base_item=pb.BaseItem(item_id=item, num=count)))
                query(f"INSERT INTO of_native_econ_items VALUES({actor_id},false,{item},"
                      f"decode('{stack_item.SerializeToString().hex()}','hex')) "
                      "ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload")

            expected = {}

            def check_colors(scheme):
                assert scheme.is_un_lock and not scheme.scheme_index
                assert len(scheme.colors) == len(expected)
                assert {color.pos: color for color in scheme.colors} == expected

            def check_view(player):
                assert player.player_id == actor_id
                look = player.team.char1.outfit_preset
                assert look.clothes == clothes
                check_colors(look.cloth_dye_scheme)

            # Keep the low regions, add the two previously rejected regions, then repaint one.
            for i, pos in enumerate((0, 4, 5, 6, 5)):
                seq = 7110 + 3 * i
                dye = 404 if i < 4 else 402
                select = call(actor, "OutfitColorantSelect", seq, outfit_id=clothes, colorant_item_id=dye)
                assert select.status == pb.StatusCode_OK
                drawn = call(actor, "OutfitDye", seq + 1, outfit_id=clothes, pos=pos, uvy=.5)
                assert drawn.status == pb.StatusCode_OK and drawn.pos_color.pos == pos, (pos, drawn)
                if pos in expected:
                    assert expected[pos] != drawn.pos_color
                expected[pos] = drawn.pos_color
                saved = call(actor, "OutFitDyeSave", seq + 2, outfit_id=clothes, pos=pos,
                             is_save_dye_result=True)
                assert saved.status == pb.StatusCode_OK and saved.pos_color == drawn.pos_color
                check_colors(saved.items[0].main_item.outfit.dye_schemes[0])
                check_view(event(viewer, actor_id, pb.SceneActionType_UPDATE_FASHION))

            actor.close()
            event(viewer, actor_id, pb.SceneActionType_LEAVE)
            actor, again, main, data = enter(owner, True)
            assert again == actor_id and not main.un_save_outfit_dye_scheme.outfit_id
            check_view(snapshot(data, actor_id))
            check_view(event(viewer, actor_id, pb.SceneActionType_ENTER))
            viewer.close()
            event(actor, viewer_id, pb.SceneActionType_LEAVE)
            viewer, _, _, data = enter(observer, False)
            check_view(snapshot(data, actor_id))
            print("PASS dye regions 0/4/5/6, replacement, live broadcast, owner and legacy viewer re-entry")

    if baseline:
        print("REPRO pendant-only presets produced zero hair and clothes on live updates and re-login")
    else:
        print("PASS native wardrobe, saved partial presets, restored and legacy scene costumes on re-login")


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--legacy", type=Path, required=True)
    parser.add_argument("--baseline", action="store_true")
    args = parser.parse_args()
    run(args.binary.resolve(), args.legacy.resolve(), args.baseline)
