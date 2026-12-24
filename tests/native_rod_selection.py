"""Extra assertions for the isolated --fishing realm in rust_native_economy."""


def verify_rod_selection(pb, msg, uid, query, ask, lead, net, equip, cast, cancel, template, full, empty):
    ok = pb.StatusCode_OK

    def actor():
        raw, = query(f"""SELECT encode(payload,'hex') FROM of_native_econ_characters
                         WHERE uid={uid} AND character_id={lead}""")
        return pb.Character.FromString(bytes.fromhex(raw))

    def choose(appearance):
        return ask("UpdateCharacterAppearance", char_id=lead, appearance=appearance)

    def bag():
        return query(f"""SELECT encode(payload,'hex') FROM of_native_econ_inventory WHERE uid={uid}
                         AND ((instance AND item_key IN ({net},{full},{empty}))
                              OR (NOT instance AND item_key IN (11,5021001,5021005)))
                         ORDER BY instance,item_key""")

    initial = bag()
    select_full = pb.CharacterAppearance(fishing_rod_instance_id=full)
    assert equip(empty) == ok
    look = actor().character_appearance
    assert look.fishing_rod_instance_id == full and look.insect_net_instance_id == net
    assert choose(look)[0].status == ok and actor().gather_weapon == empty
    assert choose(pb.CharacterAppearance(fishing_rod_instance_id=net))[0].status == pb.StatusCode_BAD_REQ
    assert actor().gather_weapon == empty
    denied, notes = ask("Fishing", fishing_pond_id=1001, fishing_box_id=5021005,
                        fishing_rod_id=template, wire_notices=True)
    assert denied.status == pb.StatusCode_FAIL
    assert any(mid == msg.ChatMsgNotice and "耐久" in pb.ChatMsgNotice.FromString(raw).msg.text
               for mid, raw in notes)

    # Earlier real wardrobe changes can already have capped both event-143 goals.
    goals = f"uid={uid} AND achievement IN (60000229,80100310)"
    prior = query(f"SELECT achievement||','||count FROM of_native_econ_achievements WHERE {goals}")
    query(f"UPDATE of_native_econ_achievements SET count=0 WHERE {goals}")
    try:
        response, notices = choose(select_full)
        assert response.status == ok and msg.AchieveNotice not in notices
        assert actor().gather_weapon == full and actor().character_appearance == look
        assert not query(f"SELECT achievement FROM of_native_econ_achievements WHERE {goals} AND count>0")
    finally:
        for row in prior:
            key, count = map(int, row.split(","))
            query(f"UPDATE of_native_econ_achievements SET count={count} WHERE uid={uid} AND achievement={key}")

    preview = cast()[0]
    assert preview.status == ok and cast(full)[0] == preview
    cancel()
    for other in (net, 0):
        assert equip(other) == ok
        assert choose(select_full)[0].status == ok and actor().gather_weapon == other

    # Simulate an imported net whose instance number equals the rod template.
    raw, = query(f"""SELECT encode(payload,'hex') FROM of_native_econ_inventory
                     WHERE uid={uid} AND instance AND item_key={net}""")
    collision = pb.ItemDetail.FromString(bytes.fromhex(raw))
    collision.main_item.weapon.instance_id = template
    payload = collision.SerializeToString().hex()
    query(f"""INSERT INTO of_native_econ_items(uid,instance,item_key,payload)
              VALUES({uid},true,{template},decode('{payload}','hex'))""")
    try:
        assert equip(empty) == ok
        assert cast()[0].status == pb.StatusCode_FAIL
        assert choose(select_full)[0].status == ok and actor().gather_weapon == full
        preview = cast()[0]
        assert preview.status == ok and cast(full)[0] == preview
        cancel()
        assert query(f"""SELECT encode(payload,'hex') FROM of_native_econ_inventory
                         WHERE uid={uid} AND instance AND item_key={template}""") == [payload]
    finally:
        query(f"DELETE FROM of_native_econ_items WHERE uid={uid} AND instance AND item_key={template}")
    assert bag() == initial
    print("PASS explicit rod reselection, unchanged outfit, net, empty hand, collision and no extra progress")
