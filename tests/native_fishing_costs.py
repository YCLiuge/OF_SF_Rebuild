"""Verify the actual client-visible BP, bait, and durability at both fishing stages."""
from time import sleep


def verify_costs(pb, msg, uid, ask, query, amount, rod, bait):
    def item(key, *, instance=False):
        raw, = query(f"""SELECT encode(payload,'hex') FROM of_native_econ_inventory
                         WHERE uid={uid} AND instance={instance} AND item_key={key}""")
        return pb.ItemDetail.FromString(bytes.fromhex(raw))

    def set_count(key, n):
        stack = item(key)
        stack.main_item.base_item.num = n
        query(f"""INSERT INTO of_native_econ_items(uid,instance,item_key,payload)
                  VALUES({uid},false,{key},decode('{stack.SerializeToString().hex()}','hex'))
                  ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload""")

    def read_stacks(details):
        return {i.main_item.item_id: i.main_item.base_item.num for i in details
                if i.main_item.item_id in (11, bait)}

    def packs(frames):
        return [stacks for kind, raw in frames if kind == msg.PackNotice
                if (stacks := read_stacks(pb.PackNotice.FromString(raw).items))]

    def start():
        return ask("Fishing", fishing_pond_id=1001, fishing_rod_id=rod,
                   fishing_box_id=bait, wire_notices=True)

    def preview(*, empty=False):
        for _ in range(250):
            rsp, notices = start()
            assert rsp.status == pb.StatusCode_OK and not packs(notices)
            event = rsp.fishing_event_result
            if event.cost_time <= 8 and (not empty or not event.fish_infos):
                return event
            assert ask("Fishing", is_cancel=True)[0].status == pb.StatusCode_OK
        raise AssertionError("missing short cast")

    def finish(event):
        sleep(event.cost_time + .25)
        _, before = ask("PlayerPing", wire_notices=True)
        _, after = ask("GetLifeInfo", life_type=2, wire_notices=True)
        frames = before + after
        results = [pb.FishingResultNotice.FromString(raw) for kind, raw in frames
                   if kind == msg.FishingResultNotice]
        assert len(results) == 1
        last = next(i for i, (kind, _) in enumerate(frames) if kind == msg.FishingResultNotice)
        assert not packs(frames[last + 1:])
        return results[0], packs(frames[:last])

    def check_energy(expected):
        reply, _ = ask("PlayerEnergyInfo")
        assert reply.status == pb.StatusCode_OK
        assert reply.energy_item.main_item.base_item.num == amount(uid, 11) == expected

    before = item(rod, instance=True)
    original_bp, original_bait = amount(uid, 11), amount(uid, bait)
    for resource, error in ((11, pb.StatusCode_EnergyNotEnough), (bait, pb.StatusCode_ITEM_NOT_ENOUGH)):
        # Depletion before the cast must correct the client before the error.
        set_count(11, 1)
        set_count(bait, 2)
        set_count(resource, 0)
        rejected, notices = start()
        assert rejected.status == error and packs(notices) == [{resource: 0}]
        assert not rejected.HasField("fishing_event_result")
        set_count(resource, 1)
        check_energy(1)
        event = preview()
        set_count(resource, 0)  # another action consumed it while the line was out
        result, updates = finish(event)
        assert result.status == error and not result.items
        assert updates == [{resource: 0}], updates
        check_energy(0 if resource == 11 else 1)
        assert amount(uid, bait) == (0 if resource == bait else 2)
        assert item(rod, instance=True) == before

    # An authored miss is a completed cast, not an operation failure.
    set_count(11, 1)
    set_count(bait, 2)
    event = preview(empty=True)
    assert event.cost_endurance == 0
    result, updates = finish(event)
    assert result.status == pb.StatusCode_OK
    assert updates == [{11: 0, bait: 1}] and read_stacks(result.items) == updates[0]
    check_energy(0)
    assert item(rod, instance=True) == before
    rejected, notices = start()
    assert rejected.status == pb.StatusCode_EnergyNotEnough and packs(notices) == [{11: 0}]
    assert amount(uid, bait) == 1
    set_count(11, original_bp)
    set_count(bait, original_bait)
    print("PASS last BP, actual 1400/1052 balances, hook shortage rollback, empty catch and following cast")
