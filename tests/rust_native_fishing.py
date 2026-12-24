"""Original protocol on a snapshot-only character with two identical rods."""
from itertools import count
from time import sleep


PRECISE, FULL, EMPTY = 1006006, 36, 900008
BAIT1, BAIT5 = 5021001, 5021005


def inventory(pb, query, uid, key):
    raw, = query(f"""SELECT encode(payload,'hex') FROM of_native_econ_inventory
                     WHERE uid={uid} AND instance AND item_key={key}""")
    return pb.ItemDetail.FromString(bytes.fromhex(raw))


def prepare(pb, stream, uid, call, query):
    def store(key, instance, item):
        data = item.SerializeToString().hex()
        query(f"""INSERT INTO of_native_econ_items(uid,instance,item_key,payload)
                  VALUES({uid},{instance},{key},decode('{data}','hex'))
                  ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload""")

    item = inventory(pb, query, uid, FULL)
    w = item.main_item.weapon
    assert (w.weapon_id, w.instance_id, w.durability) == (PRECISE, FULL, 1500)
    w.instance_id, w.durability = EMPTY, 0
    store(EMPTY, True, item)
    for bait in (BAIT1, BAIT5):
        item = pb.ItemDetail()
        item.main_item.item_id = item.main_item.base_item.item_id = bait
        item.main_item.base_item.num = 20
        store(bait, False, item)
    query(f"""INSERT INTO of_native_life_base VALUES({uid},2,7,0)
              ON CONFLICT(uid,kind) DO UPDATE SET level=7""")
    main = call(stream, "PlayerMainData", 71001)[0]
    lead = next(c for c in main.characters if c.character_id == main.team.char1)
    lead.gather_weapon = FULL
    lead.character_appearance.fishing_rod_instance_id = EMPTY
    query(f"""UPDATE of_native_players SET main_snapshot=decode('{main.SerializeToString().hex()}','hex')
              WHERE uid={uid}""")
    query(f"DELETE FROM of_native_econ_characters WHERE uid={uid} AND character_id={lead.character_id}")


def verify(pb, msg, stream, uid, call, query, amount):
    packets = count(72000)

    def ask(name, **fields):
        return call(stream, name, next(packets), **fields)

    main = ask("PlayerMainData")[0]
    lead = main.team.char1
    net = next(c for c in main.characters if c.character_id == lead).character_appearance.insect_net_instance_id

    def held():
        data = ask("PlayerMainData")[0]
        return next(c.gather_weapon for c in data.characters if c.character_id == lead)

    def equip(key):
        return ask("CharacterGatherWeaponUpdate", character_id=lead, weapon_id=key)[0].status

    def cast(rod=PRECISE, bait=BAIT5):
        return ask("Fishing", fishing_pond_id=1001, fishing_rod_id=rod, fishing_box_id=bait)

    def cancel():
        assert ask("Fishing", is_cancel=True)[0].status == pb.StatusCode_OK

    assert held() == FULL
    results = []
    for bait in (BAIT5, BAIT1):
        results.append(cast(bait=bait)[0].status)
        cancel()
    assert equip(31) == equip(FULL) == pb.StatusCode_OK
    results.append(cast()[0].status)
    cancel()
    print("Cast statuses (first, lower bait, switch away and back):", results)
    assert results == [pb.StatusCode_OK] * 3

    assert equip(PRECISE) == pb.StatusCode_OK and held() == FULL
    assert equip(0) == pb.StatusCode_OK and held() == 0
    assert cast()[0].status == pb.StatusCode_FAIL  # a cleared hand must not revive the snapshot
    assert equip(EMPTY) == pb.StatusCode_OK
    for key in (PRECISE, EMPTY):
        denied, notes = cast(key)
        assert denied.status == pb.StatusCode_FAIL and msg.ChatMsgNotice in notes
    assert cast(FULL)[0].status == pb.StatusCode_OK
    cancel()
    appearance = pb.CharacterAppearance(fishing_rod_instance_id=FULL)
    assert ask("UpdateCharacterAppearance", char_id=lead, appearance=appearance)[0].status == pb.StatusCode_OK
    assert held() == FULL
    assert net and equip(net) == pb.StatusCode_OK
    for key in (31, FULL):
        appearance.fishing_rod_instance_id = key
        assert ask("UpdateCharacterAppearance", char_id=lead, appearance=appearance)[0].status == pb.StatusCode_OK
        assert held() == net
    assert equip(PRECISE) == pb.StatusCode_OK and held() == FULL
    assert cast(0)[0].status == pb.StatusCode_GATHER_WEAPON_NOT_WEAR
    assert cast(1004001)[0].status == pb.StatusCode_GATHER_WEAPON_TYPE_DIFFER
    assert cast(EMPTY)[0].status == pb.StatusCode_FAIL

    from native_rod_selection import verify_rod_selection
    verify_rod_selection(pb, msg, uid, query, ask, lead, net, equip, cast, cancel, PRECISE, FULL, EMPTY)
    energy = amount(uid, 11)
    assert cast()[0].status == pb.StatusCode_OK
    for channel in (2, 1):
        assert ask("ChangeSceneChannel", scene_id=9999, channel_label=channel)[0].status == pb.StatusCode_OK
    assert cast(31, BAIT1)[0].status == pb.StatusCode_OK
    cancel()
    assert amount(uid, 11) == energy
    assert amount(uid, BAIT1) == amount(uid, BAIT5) == 20
    for _ in range(250):
        preview = cast()[0]
        assert preview.status == pb.StatusCode_OK
        event = preview.fishing_event_result
        if event.cost_endurance and event.cost_time <= 8:
            break
        cancel()
    assert event.cost_endurance and event.cost_time <= 8
    assert cast(FULL)[0] == preview
    assert cast(31)[0].status == pb.StatusCode_IS_FISHING
    assert cast(bait=BAIT1)[0].status == pb.StatusCode_IS_FISHING
    assert equip(31) == pb.StatusCode_OK
    sleep(event.cost_time + .2)
    ask("PlayerPing", client_time_ms=200)
    _, notices = ask("GetLifeInfo", life_type=2)
    assert notices.count(msg.FishingResultNotice) == 1, notices
    assert amount(uid, BAIT5) == 19 and amount(uid, BAIT1) == 20 and amount(uid, 11) == energy - 1
    assert inventory(pb, query, uid, FULL).main_item.weapon.durability == 1500 - event.cost_endurance
    assert inventory(pb, query, uid, EMPTY).main_item.weapon.durability == 0
    assert inventory(pb, query, uid, 31).main_item.weapon.durability == 1000
    from native_fishing_costs import verify_costs
    verify_costs(pb, msg, uid, ask, query, amount, FULL, BAIT5)
    print("PASS restored selection, template equip, explicit empty, changed slot, retry and single settlement")
