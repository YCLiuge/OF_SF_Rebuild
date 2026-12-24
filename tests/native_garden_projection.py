"""Compare live garden snapshots and explicit room reloads on three disposable clients."""
from contextlib import ExitStack
from itertools import count
import json


def exercise(character, query, stock, stock_support, free_count, resources, lamp, pb, ids):
    from test_game_realm import next_msg
    from test_native_gacha import call

    chair, board = 5043910, 5044010
    packets = count(30001)
    checks = 0

    def rpc(client, name, **fields):
        result = call(client, name, next(packets), **fields)
        assert result.status == 1, (name, result.status)
        return result

    def scene(client):
        return next_msg(client, ids.SceneDataNotice, pb.SceneDataNotice).data

    def enter(client, room):
        rpc(client, "ChangeSceneChannel", scene_id=room[0], channel_label=room[1])
        data = scene(client)
        assert (data.scene_id, data.channel_label) == room
        return data

    def seats(data):
        return sorted((s.player_id, s.chair_id, s.seat_id) for s in data.chair_info_list)

    def check(label, placed, held=None, *, seat=None, resident=None, decor=None, outfit=None, x=None):
        nonlocal checks
        # 1337 outside a dungeon replays the current room. Read it FIRST:
        # 1201 reloads active gardens and can otherwise mask stale projections.
        rpc(watcher, "DungeonExit")
        live = scene(watcher)
        garden = live.scene_garden_data
        case = room, label
        assert (live.scene_id, live.channel_label) == room, case
        assert dict(garden.furniture_player_map) == placed, case
        assert set(garden.garden_furniture_info_map) == placed.keys(), case
        others = {fid: v.player_id for fid, v in garden.other_player_furniture_info_map.items()}
        assert others == {fid: uid for fid, uid in placed.items() if uid != room[1]}, case
        previews = {fid: v.player_id for fid, v in garden.player_handing_furniture_info_map.items()}
        assert previews == (held or {}), case
        assert seats(live) == ([(witness, -seat, 0)] if seat else []), case
        assigned = [(v.character_id, v.furniture_id, v.seat_id) for v in live.placed_characters]
        assert assigned == ([(resident, -first, 0)] if resident else []), case
        assert [(d.pos_id, d.decor_id) for d in live.room_decor_list] == ([(1, decor)] if decor else []), case
        if outfit:
            preset = live.placed_characters[0].outfit_preset
            assert (preset.pend_pelvis, preset.hide_info.hide_orn) == outfit, case
        if x is not None:
            assert garden.garden_furniture_info_map[first].pos.x == x, case
        db_room = room[1] if room[0] == 9999 else (room[0] << 32) | room[1]
        points = query(f"SELECT coalesce(sum(points),0) FROM of_native_home_furniture WHERE room={db_room}")
        assert garden.furniture_current_point_num == int(points[0]), case
        fresh = enter(watcher, room)
        assert garden == fresh.scene_garden_data, case
        assert live.room_decor_list == fresh.room_decor_list, case
        assert live.placed_characters == fresh.placed_characters, case
        assert seats(live) == seats(fresh), case
        checks += 1

    def hold(client):
        return rpc(client, "HandingFurniture", item_id=chair).furniture_id

    def place(client, fid, x=22, item=chair):
        rpc(client, "PlaceFurniture", furniture_id=fid, furniture_item_id=item,
            pos=pb.Vector3(x=x), rot=pb.Vector3(y=34))

    def sit(fid):
        rpc(watcher, "SceneSitChair", chair_id=-fid, seat_id=0, is_sit=True)

    def expect_stand(fid):
        event = next_msg(watcher, ids.SceneSitChairRsp, pb.SceneSitChairRsp)
        assert (event.status, event.player_id, event.chair_id, event.seat_id, event.is_sit) == (
            1, witness, -fid, 0, False)

    with ExitStack() as clients:
        def connect(i):
            sock, uid, main, _ = character(i, True)
            return clients.enter_context(sock), uid, main

        a, owner, main = connect(0)
        b, guest, _ = connect(1)
        watcher, witness, _ = connect(2)
        home = (9999, owner)
        # Leave the private home populated for the layout and outfit edits below.
        for i, room in enumerate(((9999, 7), (1000, 8), home)):
            for client in (a, b, watcher):
                enter(client, room)
                rpc(client, "PlayerPing")
            for uid in (owner, guest):
                stock(query, uid, chair, 6)
                stock(query, uid, board, 4)

            fid = hold(a)
            check("first hold", {}, {fid: owner})
            spare = hold(b)
            held = {fid: owner, spare: guest}
            check("two holds", {}, held)
            sit(fid)
            assert hold(a) == fid
            check("repeat retains rider", {}, held, seat=fid)
            place(a, fid)
            check("place preview", {fid: owner}, {spare: guest})
            sit(fid)
            place(a, fid)
            check("same pose retains rider", {fid: owner}, {spare: guest}, seat=fid)
            place(a, fid, 33)
            check("move", {fid: owner}, {spare: guest})
            sit(fid)
            rpc(a, "TakeOutFurniture", furniture_id=fid, is_put_in_package=False)
            check("pick up", {}, held)
            sit(fid)
            rpc(a, "TakeOutHandingFurniture", furniture_id=fid)
            check("cancel", {}, {spare: guest})
            rpc(b, "TakeOutHandingFurniture", furniture_id=spare)
            check("empty", {})

            first, other = 590000 + i * 10, 590001 + i * 10
            both = {first: owner, other: guest}
            place(a, first)
            place(b, other, item=board)
            check("two owners", both)
            if room != home:
                sit(hold(a))
                enter(a, (9999, 24))
                rpc(a, "PlayerPing")
                check("public departure", {other: guest})
                assert free_count(query, owner, chair) == 6
                rpc(b, "TakeOutFurniture", furniture_id=other, is_put_in_package=True)
                check("public refund", {})

        stock(query, owner, lamp, 1)
        rpc(a, "SetRoomDecor", decor_list=[pb.RoomDecorData(pos_id=1, decor_id=lamp, item_id=lamp)])
        check("install", both, decor=lamp)
        rpc(a, "SetRoomDecor", decor_list=[pb.RoomDecorData(pos_id=1)])
        check("clear decor", both)

        # A layout may change the pose while retaining both furniture ID and item.
        rpc(a, "GardenFurnitureSave", scheme_id=0)
        sit(first)
        rpc(a, "GardenFurnitureApplyScheme", scheme_id=0)
        check("same layout retains rider", both, seat=first, x=22)
        place(a, first, 33)
        expect_stand(first)
        sit(first)
        rpc(a, "GardenFurnitureApplyScheme", scheme_id=0)
        expect_stand(first)
        check("layout move ejects rider", both, x=22)

        table = json.loads((resources / "Character.json").read_bytes())
        cid = next(c.character_id for c in main.characters if c.character_id != main.team.char1)
        track = next(c["achieve_reward_i_d"] for c in table["character"]["datas"] if c["i_d"] == cid)
        tiers = next(t["achieve_reward_info"] for t in table["character_achieve_reward"]["datas"] if t["i_d"] == track)
        stock(query, owner, tiers[4]["unlock_item_i_d"], 5)
        where = dict(character_id=cid, furniture_id=-first, seat_id=0)
        rpc(a, "GardenPlaceCharacter", **where)
        check("resident", both, resident=cid)
        place(a, first, 33)
        check("move retains resident", both, resident=cid, x=33)
        rpc(a, "GardenFurnitureApplyScheme", scheme_id=0)
        check("layout move retains resident", both, resident=cid, x=22)

        slot = stock_support(query, owner, vehicle=False)
        rpc(a, "OutfitPresetUpdate", char_id=cid, preset=pb.OutfitPreset(pend_pelvis=slot))
        rpc(a, "OutfitPresetSwitch", char_id=cid, use_preset_index=0)
        check("equip accessory", both, resident=cid, outfit=(slot, False))
        rpc(a, "OutfitHideSwitch", char_id=cid, hide_info=pb.OutfitHideInfo(hide_orn=True))
        check("hide accessory", both, resident=cid, outfit=(slot, True))
        enter(a, (9999, 7))
        rpc(a, "OutfitHideSwitch", char_id=cid, hide_info=pb.OutfitHideInfo(hide_orn=False))
        check("unhide while away", both, resident=cid, outfit=(slot, False))
        enter(a, home)
        rpc(a, "GardenPlaceCharacter", is_remove=True, **where)
        check("recall", both)

        rpc(a, "GardenPlaceCharacter", **where)
        rpc(a, "GardenFurnitureSave", scheme_id=0)
        pre = hold(b)
        rpc(a, "GardenFurnitureRemoveAll")
        check("clear retains guest", {other: guest}, {pre: guest})
        rpc(a, "GardenFurnitureApplyScheme", scheme_id=0)
        check("restore retains guest", both, {pre: guest})
        rpc(a, "GardenPlaceCharacter", **where)
        rpc(a, "TakeOutFurniture", furniture_id=first, is_put_in_package=True)
        check("removal recalls resident", {other: guest}, {pre: guest})
        sit(pre)
        b.close()
        expect_stand(pre)
        check("disconnect retains private placement", {other: guest})
        assert free_count(query, guest, chair) == 6
    print(f"PASS {checks} live vs reloaded gardens: plaza, stage, house, seats, layouts, residents and outfits")
