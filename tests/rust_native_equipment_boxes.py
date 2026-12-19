"""Exercise inventory equipment boxes through the original ItemUse protocol."""
from collections import Counter
import json


def verify(pb, messages, stream, uid, call, query, amount, resources):
    def read(filename, table):
        data = json.loads((resources / "data" / f"{filename}.json").read_bytes())
        return {r["i_d"]: r for r in data[table]["datas"]}

    items = read("Item", "item")
    weapons = read("Weapon", "weapon")
    released = set(json.loads((resources / "data" / "ReleasedEquipment.json").read_bytes())["equipment_ids"])
    packet = 11900

    def stock(item, count):
        detail = pb.ItemDetail()
        detail.main_item.item_id = item
        detail.main_item.item_tag = items[item]["new_bag_item_tag"]
        detail.main_item.base_item.item_id = item
        detail.main_item.base_item.num = count
        raw = detail.SerializeToString().hex()
        query(f"INSERT INTO of_native_econ_items VALUES({uid},false,{item},decode('{raw}','hex')) "
              "ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload")

    def open_box(item, count=1, choice=0, replay=False):
        nonlocal packet
        if not replay:
            packet += 1
        reply, notices = call(stream, "ItemUse", packet, wire_notices=True,
                              item_id=item, num=count, choose_item_id=choice)
        changes = [pb.PackNotice.FromString(body) for kind, body in notices if kind == messages.PackNotice]
        return reply, changes

    def typed(item, quantity, tag, qualities, levels):
        before = amount(uid, item)
        gold = amount(uid, 101)
        reply, changes = open_box(item, quantity)
        assert reply.status == pb.StatusCode_OK and len(reply.items) == quantity, (item, reply)
        assert len(changes) == 1, (item, changes)
        assert amount(uid, item) == before - quantity and amount(uid, 101) == gold, (item, reply)
        tag_field = "weapon" if tag == 2 else "armor"
        awarded = {}
        for detail in reply.items:
            main = detail.main_item
            assert main.HasField(tag_field) and main.item_tag == tag and detail.pack_type == 0, (item, detail)
            gear = getattr(main, tag_field)
            assert items[main.item_id]["quality"] in qualities and main.item_id in released, (item, detail)
            assert detail.extra_quality == items[main.item_id]["quality"] and gear.level in levels, (item, detail)
            if tag == 2:
                assert weapons[main.item_id]["new_weapon_system_type"] in (1, 2, 3, 4), (item, detail)
            assert gear.instance_id > 0 and gear.instance_id not in awarded, (item, detail)
            awarded[gear.instance_id] = detail
        assert len(changes[0].items) == quantity + 1, (item, changes[0])
        received = {}
        for detail in changes[0].items:
            if detail.main_item.HasField(tag_field):
                received[getattr(detail.main_item, tag_field).instance_id] = detail
            else:
                assert (detail.main_item.item_id, detail.main_item.base_item.num) == (item, before - quantity)
        assert received == awarded, (item, received.keys(), awarded.keys())
        keys = ",".join(map(str, awarded))
        stored = query(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory "
                       f"WHERE uid={uid} AND instance AND item_key IN ({keys})")
        assert set(stored) == {r.SerializeToString().hex() for r in awarded.values()}, (item, len(stored))
        repeated, extras = open_box(item, quantity, replay=True)
        assert repeated == reply and not extras and amount(uid, item) == before - quantity
        return [item.main_item.item_id for item in awarded.values()]

    query(f"UPDATE of_native_players SET level=37,world_selected=0 WHERE uid={uid}")
    cases = {
        6022020: (2, (3,)), 6022030: (2, (4,)),
        6022060: (2, (3,)), 6022070: (2, (4,)),
        6022000: (3, (3,)), 6022040: (3, (3,)),
        6022010: (3, (3, 4)), 6022050: (3, (3, 4)),
    }
    for item, (tag, qualities) in cases.items():
        stock(item, 5)
        rejected, notifications = open_box(item, 2, choice=101)
        assert rejected.status == 3 and not notifications and amount(uid, item) == 5
        typed(item, 3, tag, qualities, (37,))
        short, notifications = open_box(item, 3)
        assert short.status == 13 and not notifications and amount(uid, item) == 2
    print("PASS four Boss Rush weapon-box IDs, two SR module boxes and both joint module boxes")

    query(f"UPDATE of_native_players SET level=1 WHERE uid={uid}")
    typed(6022020, 1, 2, (3,), (1,))
    query(f"UPDATE of_native_players SET level=400000000 WHERE uid={uid}")
    rejected, notices = open_box(6022020)
    assert rejected.status == 12 and not notices and amount(uid, 6022020) == 1

    # Archived profiles can carry their selected world and party in the old
    # protobuf snapshot, with no separate world_selected or party columns.
    legacy = pb.PlayerMainDataRsp(world_level=2, team=pb.Team(char1=302002)).SerializeToString().hex()
    query(f"UPDATE of_native_players SET level=51,world_selected=NULL,party=NULL,"
          f"main_snapshot=decode('{legacy}','hex') WHERE uid={uid}")
    typed(6022060, 2, 2, (3,), range(49, 60))
    print("PASS level 1 boxes, empty eligible pool leaves box intact, archived world and party")

    team = pb.Team(char1=302002).SerializeToString().hex()
    query(f"UPDATE of_native_players SET level=100,world_selected=5,party=decode('{team}','hex') WHERE uid={uid}")
    stock(6022030, 160)
    chosen = typed(6022030, 160, 2, (4,), range(90, 101))
    share = Counter(weapons[item].get("new_weapon_type", 0) for item in chosen)[16] / len(chosen)
    assert .25 < share < .55, share

    watermark = query(f"SELECT high FROM of_native_econ_instance_watermark WHERE uid={uid}")[0]
    before = query(f"SELECT count(*) FROM of_native_econ_items WHERE uid={uid} AND instance")
    gold = amount(uid, 101)
    query(f"UPDATE of_native_econ_instance_watermark SET high=4294967294 WHERE uid={uid}")
    overflow, notifications = open_box(6022070, 2)
    assert overflow.status == 1350 and not notifications and amount(uid, 6022070) == 2
    assert query(f"SELECT high FROM of_native_econ_instance_watermark WHERE uid={uid}") == ["4294967294"]
    assert query(f"SELECT count(*) FROM of_native_econ_items WHERE uid={uid} AND instance") == before
    assert amount(uid, 101) == gold
    query(f"UPDATE of_native_econ_instance_watermark SET high={watermark} WHERE uid={uid}")
    retried, changes = open_box(6022070, 2, replay=True)
    assert retried.status == pb.StatusCode_OK and len(retried.items) == 2
    assert amount(uid, 6022070) == 0 and len(changes) == 1
    print(f"PASS equipment levels at selected world 5, rifle preference {share:.1%}, atomic partial allocation rollback and same-packet retry")

    for item, expected in [(6010040, {101: 1000, 190: 2}), (6020010, {101: 1000, 190: 2, 1501: 2})]:
        stock(item, 1)
        prior = {key: amount(uid, key) for key in expected}
        opened, notices = open_box(item)
        assert open_box(item, replay=True) == (opened, [])
        assert opened.status == pb.StatusCode_OK and len(notices) == 1 and amount(uid, item) == 0
        assert {d.main_item.item_id: d.main_item.base_item.num for d in opened.items} == expected
        assert {key: amount(uid, key) - prior[key] for key in expected} == expected
    stock(6100030, 1)
    gems = amount(uid, 102)
    assert open_box(6100030, choice=101)[0].status == 3 and amount(uid, 6100030) == 1
    selected, notices = open_box(6100030, choice=102)
    assert open_box(6100030, choice=102, replay=True) == (selected, [])
    assert selected.status == pb.StatusCode_OK and len(notices) == len(selected.items) == 1
    assert amount(uid, 6100030) == 0 and amount(uid, 102) == gems + 100
    print("PASS fixed coin and material gifts, choice validation, single debit and replay without another notice")

    # The success receipt is written after the nested settlement. Abort its
    # insert to verify that neither the already-written gear nor debit survives.
    stock(6022020, 2)
    before = query(f"SELECT count(*) FROM of_native_econ_items WHERE uid={uid} AND instance")
    watermark = query(f"SELECT high FROM of_native_econ_instance_watermark WHERE uid={uid}")
    gold = amount(uid, 101)
    query(f"""CREATE FUNCTION test_box_receipt_failure() RETURNS trigger LANGUAGE plpgsql AS $$
               BEGIN
                   IF NEW.cmd=1959 AND NEW.packet={packet + 1} THEN
                       RAISE EXCEPTION 'intentional test failure after box settlement';
                   END IF;
                   RETURN NEW;
               END $$;
               CREATE TRIGGER test_box_receipt_failure BEFORE INSERT ON of_native_econ_cmd_receipts
               FOR EACH ROW EXECUTE FUNCTION test_box_receipt_failure()""")
    try:
        open_box(6022020, 2)
    except (ConnectionError, EOFError):
        pass
    else:
        raise AssertionError("Expected the aborted receipt transaction to close this game connection")
    assert amount(uid, 6022020) == 2 and amount(uid, 101) == gold
    assert query(f"SELECT count(*) FROM of_native_econ_items WHERE uid={uid} AND instance") == before
    assert query(f"SELECT high FROM of_native_econ_instance_watermark WHERE uid={uid}") == watermark
    assert query(f"SELECT count(*) FROM of_native_econ_cmd_receipts WHERE uid={uid} AND cmd=1959 AND packet={packet}") == ["0"]
    print("PASS failure after nested settlement rolled back gear, box debit, allocator watermark and receipt")
