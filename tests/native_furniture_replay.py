"""Three synthetic players in rust_native_home.py's disposable PostgreSQL realm."""
from contextlib import ExitStack
from itertools import count
from statistics import median
from time import perf_counter_ns


def exercise(character, query, stock, free_count, go, pb, msg):
    from local_game_wire import encode, receive
    from test_native_gacha import call

    chair, bench, filler = 5043910, 5041006, 5044010
    packets = count(60000)
    size, attempts = 2048, 32

    def rpc(sock, name, **fields):
        result = call(sock, name, next(packets), **fields)
        assert result.status == 1, (name, result)
        return result

    def hand(packet, item=chair, *, status=1, bags=0):
        body = pb.HandingFurnitureReq(item_id=item).SerializeToString()
        holder.sendall(encode(msg.HandingFurnitureReq, body, packet))
        notices = 0
        for _ in range(128):
            header, raw = receive(holder)
            if header.msg_id == msg.PackNotice:
                notices += 1
            if header.msg_id == msg.HandingFurnitureRsp:
                result = pb.HandingFurnitureRsp.FromString(raw)
                assert (header.packet_id, result.status, notices) == (packet, status, bags)
                return result
        raise AssertionError("Missing hand reply")

    def observer_events(*stands):
        packet = next(packets)
        observer.sendall(encode(msg.PlayerPingReq, b"", packet))
        actual = []
        for _ in range(128):
            header, raw = receive(observer)
            if header.msg_id == msg.PlayerPingRsp and header.packet_id == packet:
                assert sorted(actual) == sorted(stands), actual
                return
            assert header.msg_id not in (1696, 1698, 2614), header.msg_id
            if header.msg_id == msg.SceneSitChairRsp:
                seat = pb.SceneSitChairRsp.FromString(raw)
                assert not seat.is_sit and seat.status == 1
                actual.append((seat.player_id, seat.chair_id, seat.seat_id))
        raise AssertionError("Missing observer fence")

    def repeat(first):
        timings = []
        for _ in range(attempts):
            packet = next(packets)
            start = perf_counter_ns()
            result = hand(packet)
            timings.append((perf_counter_ns() - start) / 1e6)
            assert result == first
        return median(timings), packet

    def seed(room):
        # Insert valid protobufs without invoking thousands of placement actions.
        values, owners = [], {}
        for n in range(size):
            fid = 7000000 + n
            player = owner if n % 2 == 0 else guest
            owners[fid] = player
            raw = pb.FurnitureDetailsInfo(furniture_id=fid, furniture_item_id=filler,
                                          pos=pb.Vector3(x=n)).SerializeToString().hex()
            values.append(f"({room},{fid},{player},{filler},2595,decode('{raw}','hex'))")
        query("INSERT INTO of_native_home_furniture(room,fid,player,item,points,data) VALUES "
              + ",".join(values))
        return owners

    def snapshot(room, owners, held, seats):
        scene = go(observer, room)
        garden = scene.scene_garden_data
        assert garden.furniture_current_point_num == size * 2595
        assert dict(garden.furniture_player_map) == owners
        assert set(garden.garden_furniture_info_map) == owners.keys()
        other = garden.other_player_furniture_info_map
        assert set(other) == {fid for fid, player in owners.items() if player != room}
        for fid, player in owners.items():
            detail = garden.garden_furniture_info_map[fid]
            assert (detail.furniture_id, detail.furniture_item_id, detail.pos.x) == (
                fid, filler, fid - 7000000)
            if player != room:
                assert other[fid].player_id == player and other[fid].furniture_info == detail
        previews = garden.player_handing_furniture_info_map
        assert {fid: entry.player_id for fid, entry in previews.items()} == held
        assert {(s.player_id, s.chair_id, s.seat_id) for s in scene.chair_info_list} == seats

    with ExitStack() as clients:
        def connect(index):
            sock, uid, _, _ = character(index, True)
            return clients.enter_context(sock), uid

        holder, owner = connect(0)
        rider, guest = connect(1)
        observer, witness = connect(2)
        stock(query, owner, chair, 1)
        stock(query, guest, bench, 1)
        for player in (owner, guest):
            stock(query, player, filler, 1)

        for label, room in (("public", 7), ("private", owner)):
            for sock in (holder, rider, observer):
                go(sock, room)
                rpc(sock, "PlayerPing")  # Drain any previous room's committed refunds.
            first = hand(next(packets), bags=1)
            empty_ms, _ = repeat(first)
            rpc(holder, "TakeOutHandingFurniture", furniture_id=first.furniture_id)
            owners = seed(room)
            packet = next(packets)
            first = hand(packet, bags=1)
            fid = first.furniture_id
            assert fid > 0 and free_count(query, owner, chair) == 0
            second = rpc(rider, "HandingFurniture", item_id=bench).furniture_id
            rpc(rider, "SceneSitChair", chair_id=-fid, seat_id=0, is_sit=True)
            rpc(observer, "SceneSitChair", chair_id=-second, seat_id=1, is_sit=True)
            primary, other = (guest, -fid, 0), (witness, -second, 1)
            snapshot(room, owners, {fid: owner, second: guest}, {primary, other})

            # Even SELECT EXISTS on placements would block here. Do not use
            # wall-clock thresholds as a proxy for whether a layout was read.
            query("BEGIN")
            try:
                query("SET LOCAL lock_timeout='3s'")
                query("LOCK TABLE of_native_home_furniture IN ACCESS EXCLUSIVE MODE")
                assert hand(packet) == hand(0) == first
                hand(next(packets), bench, status=1521)
                hand(next(packets), 5046031, status=12)
                large_ms, fresh = repeat(first)
                observer_events()
            finally:
                query("ROLLBACK")
            assert free_count(query, owner, chair) == 0
            snapshot(room, owners, {fid: owner, second: guest}, {primary, other})
            cancel = next(packets)
            for _ in range(2):
                result = call(holder, "TakeOutHandingFurniture", cancel, furniture_id=fid)
                assert result.status == 1 and result.furniture_id == fid
            observer_events(primary)
            # Replay a fresh-id receipt after cancellation. A missing receipt
            # would incorrectly take the chair again and debit the inventory.
            assert hand(fresh) == first and free_count(query, owner, chair) == 1
            snapshot(room, owners, {second: guest}, {other})
            rpc(rider, "TakeOutHandingFurniture", furniture_id=second)
            observer_events(other)
            snapshot(room, owners, {}, set())
            assert free_count(query, guest, bench) == 1
            # These fixtures bypassed normal allocation. Remove them before
            # leaving, so disconnect cleanup cannot refund 2,048 fake items.
            query(f"DELETE FROM of_native_home_furniture WHERE room={room} "
                  f"AND fid BETWEEN 7000000 AND {7000000 + size - 1}")
            assert not go(observer, room).scene_garden_data.garden_furniture_info_map
            print(f"PASS {label}: {attempts} fresh-id holds under layout lock, "
                  f"empty/{size} placements median {empty_ms:.3f}/{large_ms:.3f} ms, "
                  "receipts, inventory, occupied previews, cancellation and full snapshot")
