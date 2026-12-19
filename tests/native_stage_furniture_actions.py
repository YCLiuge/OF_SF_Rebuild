"""Retail stage/plaza furniture, per-owner occupancy and public room isolation."""
from contextlib import ExitStack
from itertools import count
from time import monotonic, sleep


def exercise(character, query, stock, free_count, pb, msg):
    from local_game_wire import encode, receive

    stage, plaza, channel, item = 1000, 9999, 7, 5043910
    fid, second = 810007, 810008
    sequences = count(30000)
    kinds = ("PackNotice", "FurnitureItemChangeNotice", "SceneDataNotice",
             "SceneGardenFurnitureUpdateNotice", "SceneGardenFurnitureRemoveNotice",
             "GardenFurnitureBatchUpdateNotice")
    notices = {getattr(msg, name): name for name in kinds}

    def request(peer, name, packet=None, **fields):
        packet = packet or next(sequences)
        fence = next(sequences)
        req = getattr(pb, name + "Req")(**fields)
        peer.sendall(encode(getattr(msg, name + "Req"), req.SerializeToString(), packet)
                     + encode(msg.PlayerPingReq, b"", fence))
        reply, events = None, {name: [] for name in kinds}
        while True:
            header, raw = receive(peer)
            if header.msg_id == getattr(msg, name + "Rsp") and header.packet_id == packet:
                reply = getattr(pb, name + "Rsp").FromString(raw)
            elif header.msg_id in notices:
                kind = notices[header.msg_id]
                if kind == "GardenFurnitureBatchUpdateNotice" and name == "ChangeSceneChannel":
                    assert reply is None, "old layout clear must precede the transfer response"
                events[kind].append(getattr(pb, kind).FromString(raw))
            elif header.msg_id == msg.PlayerPingRsp and header.packet_id == fence:
                assert reply is not None, name
                return reply, events

    def switch(sock, scene, ch):
        reply, events = request(sock, "ChangeSceneChannel", scene_id=scene, channel_label=ch)
        assert reply.status == 1 and (reply.scene_id, reply.channel_label) == (scene, ch)
        scene_data = events["SceneDataNotice"][-1].data
        assert scene_data.HasField("scene_garden_data"), ("empty garden snapshot", scene, ch)
        return scene_data.scene_garden_data, events

    def placement(sock, handle, x):
        reply, _ = request(sock, "PlaceFurniture", furniture_item_id=item, furniture_id=handle,
                           pos=pb.Vector3(x=x), rot=pb.Vector3(y=1))
        assert reply.status == 1, ("stage furniture placement", reply.status)
        return reply.furniture_details_info.furniture_id

    def released(events):
        return [n.furniture_item_info.num for n in events["FurnitureItemChangeNotice"]
                if n.furniture_item_info.item_id == item]

    def totals(events):
        return [d.main_item.base_item.num for n in events["PackNotice"] for d in n.items
                if d.main_item.item_id == item]

    def cleared(events):
        layouts = events["GardenFurnitureBatchUpdateNotice"]
        assert all(n.status == 1 and not n.new_furniture_list for n in layouts)
        return {n.player_id for n in layouts}

    with ExitStack() as clients:
        players = [character(i, True) for i in (3, 4, 5)]
        (a, ua, _, _), (b, ub, _, _), (c, uc, _, _) = players
        for sock, uid, _, _ in players:
            clients.enter_context(sock)
            stock(query, uid, item, 3)
        # The retail client can retain furniture IDs while reusing scene 9999.
        # Channel 2 may legitimately reuse a channel-1 object's numeric ID.
        switch(a, plaza, 1)
        switch(b, plaza, 1)
        switch(c, plaza, 2)
        shared_id = 810018
        placement(b, shared_id, 10)
        placement(c, shared_id, 20)
        # An identical pose on a new request ID must be acknowledged without
        # another room update. A genuine move must still be visible.
        for x, expected in [(10, []), (11, [11]), (10, [10])]:
            response, events = request(b, "PlaceFurniture", furniture_item_id=item,
                                       furniture_id=shared_id, pos=pb.Vector3(x=x), rot=pb.Vector3(y=1))
            assert response.status == 1 and response.furniture_details_info.pos.x == x
            assert [n.furniture_info.pos.x for n in events["SceneGardenFurnitureUpdateNotice"]] == expected
            assert not events["PackNotice"]
        layout, events = switch(a, plaza, 2)
        assert cleared(events) == {ub} and not released(events)
        assert dict(layout.furniture_player_map) == {shared_id: uc}
        assert layout.garden_furniture_info_map[shared_id].pos.x == 20
        layout, events = switch(a, plaza, 1)
        assert cleared(events) == {uc} and not released(events)
        assert dict(layout.furniture_player_map) == {shared_id: ub}
        assert layout.garden_furniture_info_map[shared_id].pos.x == 10
        layout, events = switch(b, plaza, 1)
        assert dict(layout.furniture_player_map) == {shared_id: ub} and not cleared(events)
        layout, events = switch(c, plaza, 2)
        assert dict(layout.furniture_player_map) == {shared_id: uc} and not cleared(events)
        assert free_count(query, ub, item) == free_count(query, uc, item) == 2
        switch(c, plaza, channel - 1)
        placement(c, fid, 25)
        _, events = switch(c, plaza, channel)
        assert released(events) == [1] and totals(events) == [3], ("plaza picker refund", released(events), totals(events))
        assert cleared(events) == {uc}
        switch(a, stage, channel)
        switch(b, stage, channel)
        switch(c, plaza, channel)
        placement(c, fid, 30)
        placement(a, fid, 10)
        placement(b, second, 20)
        layout, events = switch(b, stage, channel)
        assert dict(layout.furniture_player_map) == {fid: ua, second: ub}
        assert layout.garden_furniture_info_map[fid].pos.x == 10
        assert not released(events) and not cleared(events) and free_count(query, ua, item) == 2
        layout, events = switch(c, plaza, channel)
        assert dict(layout.furniture_player_map) == {fid: uc} and layout.garden_furniture_info_map[fid].pos.x == 30
        assert not events["SceneGardenFurnitureUpdateNotice"]
        refused, _ = request(b, "TakeOutFurniture", furniture_id=fid, is_put_in_package=True)
        assert refused.status != 1
        layout, events = switch(a, stage, channel + 1)
        assert not layout.garden_furniture_info_map and released(events) == [1] and totals(events) == [3]
        assert cleared(events) == {ua, ub}
        assert not released(switch(a, stage, channel + 1)[1])
        assert free_count(query, ua, item) == 3 and free_count(query, ub, item) == 2
        layout, events = switch(b, stage, channel)
        assert dict(layout.furniture_player_map) == {second: ub}
        assert [n.furniture_id for n in events["SceneGardenFurnitureRemoveNotice"]] == [fid]
        assert not released(events) and not cleared(events)
        layout, events = switch(c, plaza, channel)
        assert dict(layout.furniture_player_map) == {fid: uc} and not events["SceneGardenFurnitureRemoveNotice"]
        hand, events = request(a, "HandingFurniture", item_id=item)
        assert hand.status == 1 and totals(events) == [3] and not released(events)
        handle = placement(a, hand.furniture_id, 45)
        packet = next(sequences)
        put_away = dict(furniture_id=handle, is_put_in_package=True)
        reply, events = request(a, "TakeOutFurniture", packet, **put_away)
        assert reply.status == 1 and released(events) == [1] and totals(events) == [3]
        assert not released(request(a, "TakeOutFurniture", packet, **put_away)[1])
        assert not switch(a, stage, channel + 1)[0].garden_furniture_info_map
        assert request(a, "GetGardenInfo")[0].garden_info.furniture_num == 0
        assert request(b, "GetGardenInfo")[0].garden_info.furniture_num == 1
        b.close()
        deadline = monotonic() + 5
        while free_count(query, ub, item) != 3 and monotonic() < deadline:
            sleep(.03)
        assert free_count(query, ub, item) == 3
        again, uid, main, _ = character(4, False)
        clients.enter_context(again)
        assert uid == ub and all(r.item_id != item for r in main.furniture_item_info)
        assert not switch(again, stage, channel)[0].garden_furniture_info_map
        assert dict(switch(c, plaza, channel)[0].furniture_player_map) == {fid: uc}
        _, events = switch(c, stage, channel)
        assert released(events) == [1] and totals(events) == [3]
    print("PASS retail live stage placement, plaza pickup, scene/channel isolation, "
          "owner-only picker refunds, retry and reconnect")
