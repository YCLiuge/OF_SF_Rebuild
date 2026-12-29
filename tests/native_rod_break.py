"""Exercise real final casts, automatic rod changes and the next left click."""
from collections import Counter
from contextlib import closing
from itertools import count
from time import sleep

from rust_native_fishing import BAIT5, EMPTY, FULL, PRECISE, inventory


def verify_breaks(pb, msg, uid, call, query, amount, open_login):
    ok = pb.StatusCode_OK
    packets = count(81000)
    fallback = 31

    # The two copies of PRECISE and a different model each have one use left.
    # Shadow the other starter rods so the final failure has no valid spare.
    for key in (*range(31, 41), EMPTY):
        item = inventory(pb, query, uid, key)
        assert item.main_item.weapon.instance_id == key
        item.main_item.weapon.durability = int(key in (FULL, EMPTY, fallback))
        query(f"""INSERT INTO of_native_econ_items(uid,instance,item_key,payload)
                  VALUES({uid},true,{key},decode('{item.SerializeToString().hex()}','hex'))
                  ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload""")

    def ask(method, **fields):
        return call(stream, method, next(packets), wire_notices=True, **fields)

    def leader():
        main, _ = ask("PlayerMainData")
        return next(c for c in main.characters if c.character_id == main.team.char1)

    def cast(key):
        return ask("Fishing", fishing_pond_id=1001, fishing_rod_id=key, fishing_box_id=BAIT5)

    def cancel():
        assert ask("Fishing", is_cancel=True)[0].status == ok

    def check_slots(actor, expected):
        assert actor.gather_weapon == actor.character_appearance.fishing_rod_instance_id == expected
        assert actor.character_appearance.insect_net_instance_id == net

    def wear(key):
        return inventory(pb, query, uid, key).main_item.weapon.durability

    def flush():
        _, first = ask("PlayerPing", client_time_ms=201)
        _, second = ask("GetLifeInfo", life_type=2)
        return first + second

    def unchanged(balances):
        assert {key: amount(uid, key) for key in balances} == balances

    def finish(old, new, requested):
        for _ in range(250):
            preview, notes = cast(requested)
            assert preview.status == ok and not any(k == msg.FishingResultNotice for k, _ in notes)
            event = preview.fishing_event_result
            if event.cost_endurance and event.cost_time <= 8:
                break
            cancel()
        assert event.cost_endurance == 1 and event.cost_time <= 8 and event.fish_infos
        assert cast(old)[0] == preview
        caught = Counter(f.i_d for f in event.fish_infos)
        balances = {key: amount(uid, key) for key in (11, BAIT5, *caught)}
        balances[11] -= 1
        balances[BAIT5] -= 1
        for key, n in caught.items():
            balances[key] += n
        sleep(event.cost_time + .25)
        frames = flush()
        result, = [pb.FishingResultNotice.FromString(raw) for kind, raw in frames
                   if kind == msg.FishingResultNotice]
        assert result.status == ok and wear(old) == 0
        packs = [pb.PackNotice.FromString(raw) for kind, raw in frames if kind == msg.PackNotice]
        assert sum(p.items == result.items for p in packs) == 1
        assert [(i.main_item.weapon.instance_id, i.main_item.weapon.durability)
                for i in result.items if i.main_item.HasField("weapon")] == [(old, 0)]
        assert {i.main_item.item_id: i.main_item.base_item.num for i in result.items
                if i.main_item.item_id in balances} == balances
        actors = [i.main_item.character for p in packs for i in p.items if i.main_item.HasField("character")]
        if new:
            actor, = actors
            assert actor.character_id == lead and wear(new) == 1
            check_slots(actor, new)
        else:
            assert not actors
        unchanged(balances)
        return balances

    stream, same = open_login()
    with closing(stream):
        assert same == uid
        actor = leader()
        lead, net = actor.character_id, actor.character_appearance.insect_net_instance_id
        assert ask("UpdateCharacterAppearance", char_id=lead,
                   appearance=pb.CharacterAppearance(fishing_rod_instance_id=FULL))[0].status == ok
        check_slots(leader(), FULL)
        first = finish(FULL, EMPTY, PRECISE)
        # No wardrobe or equip request in between. The old ID, template and
        # new physical ID must all refer to one outstanding cast.
        again, _ = cast(FULL)
        assert again.status == ok and cast(PRECISE)[0] == cast(EMPTY)[0] == again
        cancel()
        assert wear(EMPTY) == 1 and not any(k == msg.FishingResultNotice for k, _ in flush())
        unchanged(first)

    stream, same = open_login()
    with closing(stream):
        assert same == uid
        check_slots(leader(), EMPTY)
        unchanged(first)
        second = finish(EMPTY, fallback, FULL)
        again, _ = cast(PRECISE)
        assert again.status == ok and cast(EMPTY)[0] == cast(fallback)[0] == again
        cancel()
        check_slots(leader(), fallback)
        unchanged(second)
        last = finish(fallback, None, fallback)
        for key in (fallback, 1006001, EMPTY):
            rejected, notes = cast(key)
            assert rejected.status == pb.StatusCode_FAIL and not rejected.HasField("fishing_event_result")
            assert any(k == msg.ChatMsgNotice and "耐久" in pb.ChatMsgNotice.FromString(raw).msg.text
                       for k, raw in notes)
        assert not any(k == msg.FishingResultNotice for k, _ in flush())
        unchanged(last)
        assert all(wear(key) == 0 for key in (FULL, EMPTY, fallback))
    print("PASS final wear, same and different model spares, direct retry, relog, single awards and no spare")
