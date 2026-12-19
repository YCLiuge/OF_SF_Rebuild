"""Three retail clients in the disposable realm created by rust_native_home.py."""
from contextlib import ExitStack
from itertools import count


def exercise(character, query, stock, free_count, pb, msg):
    from local_game_wire import encode, receive
    from test_game_realm import next_msg
    from test_native_gacha import call

    plaza, channel = 9999, 7
    chair, bench = 5043910, 5041006
    packets = count(50000)

    def rpc(sock, name, *, packet=None, status=1, **fields):
        reply = call(sock, name, packet or next(packets), **fields)
        allowed = status if isinstance(status, tuple) else (status,)
        assert reply.status in allowed, (name, fields, allowed, reply)
        return reply

    def go(sock, scene, ch):
        reply = rpc(sock, "ChangeSceneChannel", scene_id=scene, channel_label=ch)
        assert (reply.scene_id, reply.channel_label) == (scene, ch)
        data = next_msg(sock, msg.SceneDataNotice, pb.SceneDataNotice).data
        assert (data.scene_id, data.channel_label) == (scene, ch)
        return data

    def snapshot(data, *expected):
        actual = sorted((v.player_id, v.chair_id, v.seat_id) for v in data.chair_info_list)
        assert actual == sorted(expected), (data.scene_id, actual, expected)
        return data.scene_garden_data

    def sit(sock, handle, seat=0, *, sitting=True, status=1):
        return rpc(sock, "SceneSitChair", chair_id=handle, seat_id=seat,
                   is_sit=sitting, status=status)

    def notices(sock, *expected, wait_for_eof_cleanup=False):
        # No sleeps. For disconnect, the old room receives its first release only
        # after the holder's cleanup transaction. Then fence this observer's queue.
        actual = []
        fence = next(packets)
        ping = encode(msg.PlayerPingReq, b"", fence)
        if not wait_for_eof_cleanup:
            sock.sendall(ping)
        for _ in range(256):
            header, raw = receive(sock)
            if header.msg_id == msg.PlayerPingRsp and header.packet_id == fence:
                # Different occupants can be released in any order. For each
                # seat preserve the order of the sit and stand notifications.
                def location(event):
                    return event[:3]
                assert sorted(actual, key=location) == sorted(expected, key=location), (actual, expected)
                return
            if header.msg_id == msg.SceneSitChairRsp:
                event = pb.SceneSitChairRsp.FromString(raw)
                assert header.packet_id == 0 and event.status == 1, (header, event)
                actual.append((event.player_id, event.chair_id, event.seat_id, event.is_sit))
                if wait_for_eof_cleanup and len(actual) == 1:
                    sock.sendall(ping)
        raise AssertionError(("missing chair event or ping", actual, expected))

    def hold(item):
        fid = rpc(holder, "HandingFurniture", item_id=item).furniture_id
        assert fid > 0 and free_count(query, owner, item) == 0
        return fid

    def place(sock, fid, *, x=15, packet=None, status=1):
        return rpc(sock, "PlaceFurniture", packet=packet, status=status,
                   furniture_id=fid, furniture_item_id=chair, pos=pb.Vector3(x=x),
                   rot=pb.Vector3(y=75))

    with ExitStack() as clients:
        def connect(index):
            sock, uid, _, _ = character(index, True)
            clients.enter_context(sock)
            return sock, uid

        holder, owner = connect(6)
        rider, guest = connect(7)
        watcher, _ = connect(8)
        for item in (chair, bench):
            stock(query, owner, item, 1)

        # Scene, authored ChairController.Index, Seats length, absent index.
        # Numbers repeat between maps with different seat counts.
        for scene, handle, size, missing in (
            (1, 1, 1, 2), (2, 1, 3, 2), (3, 1, 1, 2),
            (4, 5, 3, 7), (5, 6, 2, 14),
            (1000, 24, 1, 27), (1001, 10001, 3, 1),
            (1002, 23, 1, 24), (1003, 64, 1, 65),
            (plaza, 10016, 3, 10019), (plaza, 30001, 2, 30005),
            (plaza, 240015, 1, 240016),
        ):
            go(holder, scene, channel)
            go(rider, scene, channel)
            go(watcher, scene, channel + 1)
            sit(holder, missing, status=3)
            sit(holder, handle, -1, status=3)
            sit(holder, handle, size, status=3)
            seat = size - 1
            occupied = (owner, handle, seat)
            for _ in range(2):
                response = sit(holder, handle, seat)
                assert (response.player_id, response.chair_id, response.seat_id) == occupied
                assert response.is_sit
            if size > 1:
                sit(holder, handle, 0, status=582)
            notices(rider, (*occupied, True))
            notices(watcher)
            sit(rider, handle, seat, status=581)
            sit(watcher, handle, seat)  # The same seat is free on another channel.
            snapshot(go(watcher, scene, channel), occupied)
            sit(holder, handle, seat, sitting=False)
            notices(rider, (*occupied, False))
            notices(watcher, (*occupied, False))
            snapshot(go(watcher, scene, channel))

        # A direct furniture alias and the secondary controller 300*100+1
        # must both leave the public Christmas stage seat addressable.
        for fid in (30001, 300):
            place(holder, fid, status=1709)
        go(holder, plaza, owner)
        go(rider, plaza, owner)
        sit(rider, 30001, status=3)

        # Two passengers on different controllers of one preview, with a late join.
        fid = hold(chair)
        secondary = fid * 100 + 1
        primary_seat = (guest, -fid, 0)
        extra_seat = (owner, secondary, 1)
        sit(watcher, -fid, status=3)
        sit(rider, secondary, 2, status=3)
        sit(rider, -fid)
        sit(holder, fid, status=581)
        sit(holder, secondary, 1)
        notices(rider, (*extra_seat, True))
        notices(watcher)
        garden = snapshot(go(watcher, plaza, owner), primary_seat, extra_seat)
        assert fid not in garden.garden_furniture_info_map
        assert garden.player_handing_furniture_info_map[fid].player_id == owner

        # Failed commands must preserve both passengers and the original preview.
        rpc(holder, "HandingFurniture", item_id=bench, status=1521)
        rpc(holder, "TakeOutHandingFurniture", furniture_id=fid + 1, status=1706)
        place(watcher, fid, status=1709)
        notices(rider)
        notices(watcher)
        snapshot(go(watcher, plaza, owner), primary_seat, extra_seat)

        packet = next(packets)
        for _ in range(2):
            rpc(holder, "TakeOutHandingFurniture", furniture_id=fid, packet=packet)
        for peer in (rider, watcher):
            notices(peer, (*primary_seat, False), (*extra_seat, False))
        assert free_count(query, owner, chair) == 1
        assert not snapshot(go(watcher, plaza, owner)).player_handing_furniture_info_map
        sit(rider, secondary, status=3)

        # A late stand for the old chair cannot evict the new occupant.
        replacement = hold(bench)
        sit(rider, -replacement, 1)
        sit(rider, -fid, sitting=False, status=(1, 3))
        notices(watcher, (guest, -replacement, 1, True))
        snapshot(go(watcher, plaza, owner), (guest, -replacement, 1))
        sit(watcher, -replacement, 1, status=581)
        rpc(holder, "TakeOutHandingFurniture", furniture_id=replacement)
        for peer in (rider, watcher):
            notices(peer, (guest, -replacement, 1, False))
        assert free_count(query, owner, bench) == 1

        # Dropping, moving, then picking up the same instance each invalidates
        # the old seats. Replaying a placement at the same pose does not.
        fid = hold(chair)
        secondary = fid * 100 + 2
        sit(rider, secondary, 1)
        delivery = next(packets)
        placed = place(holder, fid, packet=delivery)
        notices(rider, (guest, secondary, 1, False))
        notices(watcher, (guest, secondary, 1, True), (guest, secondary, 1, False))
        sit(rider, -fid)
        assert place(holder, fid, packet=delivery) == place(holder, fid) == placed
        notices(rider)
        notices(watcher, (guest, -fid, 0, True))
        garden = snapshot(go(watcher, plaza, owner), (guest, -fid, 0))
        assert fid in garden.garden_furniture_info_map
        assert fid not in garden.player_handing_furniture_info_map
        place(holder, fid, x=42)
        for peer in (rider, watcher):
            notices(peer, (guest, -fid, 0, False))
        sit(rider, secondary, 1)
        rpc(holder, "TakeOutFurniture", furniture_id=fid, is_put_in_package=False)
        notices(rider, (guest, secondary, 1, False))
        notices(watcher, (guest, secondary, 1, True), (guest, secondary, 1, False))

        sit(rider, -fid)
        notices(watcher, (guest, -fid, 0, True))
        go(holder, plaza, channel)
        rpc(holder, "PlayerPing")  # Wait for the previous room's cleanup.
        for peer in (rider, watcher):
            notices(peer, (guest, -fid, 0, False))
        assert free_count(query, owner, chair) == 1
        assert not snapshot(go(watcher, plaza, owner)).player_handing_furniture_info_map

        # Non-furniture maps must not resolve the plaza's DB rows by channel.
        go(rider, plaza, channel)
        go(watcher, 1002, channel)
        fid = hold(chair)
        secondary = fid * 100 + 1
        sit(rider, secondary)
        notices(holder, (guest, secondary, 0, True))
        notices(watcher)
        for handle in (-fid, fid, secondary):
            sit(watcher, handle, status=3)
        snapshot(go(watcher, plaza, channel), (guest, secondary, 0))
        holder.close()
        for peer in (rider, watcher):
            notices(peer, (guest, secondary, 0, False), wait_for_eof_cleanup=True)
        assert free_count(query, owner, chair) == 1
        sit(rider, 1)
        garden = snapshot(go(watcher, plaza, channel), (guest, 1, 0))
        assert not garden.player_handing_furniture_info_map

    print("PASS map and theme chairs, preview passengers, failed actions, replacement, "
          "placement replay, movement, pickup, room isolation, departure and disconnect")
