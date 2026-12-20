"""Mixed Android/Windows furniture views in rust_native_home's disposable realm."""
from contextlib import ExitStack
from itertools import count
from socket import create_connection


def exercise(character, query, stock, free_count, go, pb, ids):
    from local_game_wire import encode, receive
    from test_game_realm import next_msg
    from test_native_gacha import call

    slow, fast = 5044006, 5044001
    seq = count(41000)

    def connect(index, os_name, *, new=True, os_ver="", version="5000-01-01-00-00-00"):
        def login(port, ticket, *, reconnect):
            sock = clients.enter_context(create_connection(("127.0.0.1", port), timeout=15))
            auth = call(sock, "VerifyLoginToken", 1, login_token=ticket)
            assert auth.status == 1
            player = call(sock, "PlayerLogin", 2, resource_version=version, is_reconnect=reconnect,
                          os_name=os_name, os_ver=os_ver)
            assert player.status == 1, (index, player.status)
            return sock, player, auth.user_id

        sock, uid, _, _ = character(index, new, login_client=login)
        return sock, uid

    def rpc(sock, name, status=1, **fields):
        response = call(sock, name, next(seq), **fields)
        assert response.status == status, (name, response.status, status)
        return response

    def notices(sock):
        # A ping after the writer's own fence proves absence without sleeps.
        packet = next(seq)
        sock.sendall(encode(ids.PlayerPingReq, b"", packet))
        seen = []
        for _ in range(128):
            head, raw = receive(sock)
            if head.msg_id == ids.PlayerPingRsp and head.packet_id == packet:
                return seen
            if head.msg_id == 1696:
                msg = pb.SceneGardenFurnitureUpdateNotice.FromString(raw)
                item = msg.furniture_info
                seen.append((1696, msg.status, item.furniture_id, item.furniture_item_id))
            elif head.msg_id == 1698:
                msg = pb.SceneGardenFurnitureRemoveNotice.FromString(raw)
                seen.append((1698, msg.status, msg.furniture_id, msg.item_id))
            elif head.msg_id == 2614:
                msg = pb.GardenFurnitureBatchUpdateNotice.FromString(raw)
                items = sorted((d.furniture_id, d.furniture_item_id) for d in msg.new_furniture_list)
                seen.append((2614, msg.status, msg.player_id, msg.furniture_point_num, items))
        raise AssertionError("Missing observer ping")

    def delivered(writer, full, filtered):
        rpc(writer, "PlayerPing")
        seen = notices(windows)
        assert seen == full, (room, "Windows", seen, full)
        for label, observer in phones.items():
            if observer is writer:
                continue
            seen = notices(observer)
            assert seen == filtered, (room, label, seen, filtered)

    def edit(writer, fid, item, *, pickup=None):
        if pickup is None:
            rpc(writer, "PlaceFurniture", furniture_id=fid, furniture_item_id=item, pos=pb.Vector3(x=12))
            event = (1696, 1, fid, item)
        else:
            rpc(writer, "TakeOutFurniture", furniture_id=fid, is_put_in_package=not pickup)
            event = (1698, 1, fid, item)
        delivered(writer, [event], [] if item == slow else [event])

    def layout(slot, items, points):
        if slot is None:
            rpc(mobile, "GardenFurnitureRemoveAll")
        else:
            rpc(mobile, "GardenFurnitureApplyScheme", scheme_id=slot)
        prefix = (2614, 1, owner, points)
        full = sorted(items.items())
        # An empty owner update is required to clear previously visible items.
        delivered(mobile, [(*prefix, full)], [(*prefix, [v for v in full if v[1] != slow])])

    def owners(entries):
        assert all(fid == v.furniture_info.furniture_id for fid, v in entries.items())
        return {fid: (v.player_id, v.furniture_info.furniture_item_id) for fid, v in entries.items()}

    def check(placed, held=None):
        live_views = {}
        # Read every live view before 1201 can mask changes to the shared room.
        for label, sock in [*phones.items(), ("Windows", windows)]:
            visible = {fid: pair for fid, pair in placed.items() if sock is windows or pair[1] != slow}
            previews = {fid: pair for fid, pair in (held or {}).items() if sock is windows or pair[1] != slow}
            rpc(sock, "DungeonExit")
            live = next_msg(sock, ids.SceneDataNotice, pb.SceneDataNotice).data
            assert (live.scene_id, live.channel_label) == (9999, room)
            garden = live.scene_garden_data
            assert garden.furniture_current_point_num == 500 * len(placed), (room, label, "points")
            assert dict(garden.furniture_player_map) == {f: u for f, (u, i) in visible.items()}
            details = garden.garden_furniture_info_map
            assert {f: (d.furniture_id, d.furniture_item_id) for f, d in details.items()} == {
                f: (f, i) for f, (u, i) in visible.items()}

            assert owners(garden.other_player_furniture_info_map) == {
                f: pair for f, pair in visible.items() if pair[0] != room}
            assert owners(garden.player_handing_furniture_info_map) == previews
            live_views[label] = sock, garden
        for label, (sock, garden) in live_views.items():
            assert go(sock, room).scene_garden_data == garden, (room, label, "reload")

    def scheme(sock, slot, expected):
        rsp = rpc(sock, "GardenSchemeFurnitureList", scheme_id=slot)
        assert rsp.scheme_id == slot and sorted(rsp.furniture_item_id) == sorted(expected)

    with ExitStack() as clients:
        mobile, owner = connect(0, "Android")
        pc, guest = connect(1, "Windows")
        # An explicit desktop login must win over a mobile resource version.
        windows, _ = connect(2, "Windows", version="2026-11-25-10-26-52")
        phones = {
            "Android": mobile,
            "Android OS 14": connect(3, "Android OS 14")[0],
            "os_ver": connect(4, "", os_ver="Android OS 14")[0],
            "legacy resource": connect(5, "", version="4871-10-24-08-17-48")[0],
            "HarmonyOS": connect(6, "HarmonyOS 5")[0],
            "iOS": connect(7, "iOS", os_ver="17")[0],
            "October": connect(8, "", version="2026-10-21-14-08-39")[0],
            "November": connect(9, "", version="2026-11-25-10-26-52")[0],
        }
        for room in (7, owner):
            for sock in (pc, windows, *phones.values()):
                go(sock, room)
                rpc(sock, "PlayerPing")
            stock(query, owner, slow, 2)
            stock(query, owner, fast, 2)
            stock(query, guest, slow, 3)
            first = rpc(pc, "HandingFurniture", item_id=slow).furniture_id
            assert first > 0 and rpc(pc, "HandingFurniture", item_id=slow).furniture_id == first
            assert free_count(query, guest, slow) == 2

            # Simulate an existing ring owned before switching to a phone.
            old = 790006
            data = pb.FurnitureDetailsInfo(furniture_id=old, furniture_item_id=slow, pos=pb.Vector3(x=5))
            query("INSERT INTO of_native_home_furniture(room,fid,player,item,points,data) "
                  f"VALUES({room},{old},{owner},{slow},500,decode('{data.SerializeToString().hex()}','hex'))")
            go(windows, room)
            existing = {old: (owner, slow)}
            visitor = {first: (guest, slow)}
            check(existing, visitor)
            assert rpc(mobile, "HandingFurniture", 12, item_id=slow).furniture_id == 0
            for fid in (0, old):
                rpc(mobile, "PlaceFurniture", 12, furniture_id=fid, furniture_item_id=slow)
            rpc(mobile, "TakeOutFurniture", 12, furniture_id=old, is_put_in_package=False)
            delivered(mobile, [], [])
            assert free_count(query, owner, slow) == 2
            assert query(f"SELECT count(*) FROM of_native_home_hand WHERE player={owner}") == ["0"]
            assert query(f"SELECT encode(data,'hex') FROM of_native_home_furniture "
                         f"WHERE room={room} AND player={owner}") == [data.SerializeToString().hex()]
            check(existing, visitor)

            edit(pc, first, slow)
            check(existing | visitor)
            edit(pc, first, slow, pickup=True)
            check(existing, visitor)
            edit(pc, first, slow)
            if room == owner:
                rpc(mobile, "GardenFurnitureSave", scheme_id=0)
                scheme(mobile, 0, [])
            edit(mobile, old, slow, pickup=False)
            assert free_count(query, owner, slow) == 3

            good = rpc(mobile, "HandingFurniture", item_id=fast).furniture_id
            safe = {good: (owner, fast)}
            check(visitor, safe)
            edit(mobile, good, fast)
            check(visitor | safe)
            if room == owner:
                layout(0, {old: slow}, 1000)
                check(existing | visitor)
                edit(mobile, good, fast)
                rpc(mobile, "GardenFurnitureSave", scheme_id=1)
                scheme(mobile, 1, [fast])
                layout(None, {}, 500)
                check(visitor)
                layout(1, {old: slow, good: fast}, 1500)
                check(existing | visitor | safe)
                edit(mobile, old, slow, pickup=False)
            edit(pc, first, slow, pickup=False)
            edit(mobile, good, fast, pickup=True)
            rpc(mobile, "TakeOutHandingFurniture", furniture_id=good)
            check({})
            assert free_count(query, owner, slow) == free_count(query, guest, slow) == 3
            assert free_count(query, owner, fast) == 2

        # Schemes saved and applied on Android must still contain the hidden item on PC.
        mobile.close()
        desktop, uid = connect(0, "Windows", new=False)
        assert uid == owner
        go(desktop, owner)
        scheme(desktop, 0, [slow])
        scheme(desktop, 1, [slow, fast])
    print("PASS Android and Windows: public/private snapshots, previews, filtered notices, "
          "scheme lists and batches, blocked slowdown actions, refunds and speed rings")
