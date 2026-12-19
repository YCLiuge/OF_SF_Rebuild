"""Real player packets and native operator calls against disposable accounts."""
from concurrent.futures import ThreadPoolExecutor
from itertools import count

from rust_native_tls import connection


def exercise(op, owner, worker, player, slot, old, other, entered, pb, receive, dsn):
    from local_game_service import MsgId
    from test_native_gacha import call

    seq = count(64000)
    def request(name, **fields):
        return call(player.stream, name, next(seq), **fields)

    actor, paper, bow, helmet = 101001, 1101104, 1302103, 2311001
    award = op("accounts.items.mutate", {"action": "grant", "account_ref": slot, "items": [
        {"item": template, "quantity": 1} for template in (paper, bow, helmet)
    ]}, token=owner)
    assert award[0] == 200, award[:2]
    def weapons():
        return {i.weapon_id: i for i in request("GetWeapon").weapons}
    initial = weapons()
    head = next(i for i in request("GetArmor").armors if i.armor_id == helmet)
    def update(preset, instance, **fields):
        return request("CharacterEquipUpdate", char_id=actor,
                       equipment_preset=pb.EquipmentPreset(preset_index=preset, weapon=instance, **fields))
    def historical_spear():
        template, instance = 1103505, 900094
        spear = pb.WeaponInstance(
            weapon_id=template, instance_id=instance, level=94, property_index=10,
            star=1, attack=71, damage_balance=54, critical_ratio=13, wearer_id=999999,
        )
        spear.random_property.add(property_type=pb.EPropertyType_CriticalDamagePercent, value=52)
        detail = pb.ItemDetail(main_item=pb.ItemInfo(
            item_id=template, item_tag=pb.EBagItemTag_Weapon, weapon=spear,
        ))
        with connection(dsn) as sql:
            sql("INSERT INTO of_native_econ_items(uid,item_key,instance,payload) "
                f"VALUES({uid},{instance},true,decode('{detail.SerializeToString().hex()}','hex'))")
        return spear

    uid = player.player_id
    spear = historical_spear()
    claimed = update(0, spear.instance_id)
    assert claimed.status == pb.StatusCode_OK, ("level-94 spear with stale historical wearer", claimed)
    spear.wearer_id = actor
    assert weapons()[spear.weapon_id] == spear
    assert update(0, initial[paper].instance_id).status == pb.StatusCode_OK
    bow_id = initial[bow].instance_id
    helmet_slot = pb.ArmorInfo(equip_type=0, armor_id=head.instance_id)
    crossed = update(0, bow_id, armors=[helmet_slot])
    assert crossed.status == pb.StatusCode_OK, ("cross-family bow and armor", crossed)
    equipped = next(i for i in crossed.character if i.character_id == actor).equipment_presets[0]
    assert equipped.weapon == bow_id and helmet_slot in equipped.armors
    expected = initial[bow]
    expected.wearer_id = actor
    assert weapons()[bow] == expected, "Weapon rolls, inscription, template and native correction inputs must survive equipping"
    expected_head = head
    expected_head.wearer_id = actor
    assert next(i for i in request("GetArmor").armors if i.instance_id == head.instance_id) == expected_head
    assert update(0, bow_id, armors=[pb.ArmorInfo(equip_type=1, armor_id=head.instance_id)]).status == pb.StatusCode_BAD_REQ
    assert update(0, 2).status == pb.StatusCode_BAD_REQ, "Gather tools retain their dedicated slots"
    assert update(1, initial[paper].instance_id).status == pb.StatusCode_OK
    assert request("CharacterEquipPresetSwitch", char_id=actor, preset_index=1).status == pb.StatusCode_OK
    assert weapons()[paper].wearer_id == actor and weapons()[bow].wearer_id == 0
    assert request("CharacterEquipPresetSwitch", char_id=actor, preset_index=0).status == pb.StatusCode_OK
    items = request("GetAllCharacterEquip").items
    assert next(i.main_item.weapon for i in items if i.main_item.weapon.instance_id == bow_id) == expected
    equipped = update(0, bow_id, armors=[helmet_slot])
    actor_snapshot = next(i for i in equipped.character if i.character_id == actor)
    snapshot = pb.PlayerMainDataRsp(characters=[actor_snapshot], team=pb.Team(char1=actor))
    # Historical profiles can carry a role without a row in the equipment delta table.
    with connection(dsn) as sql:
        sql(f"UPDATE of_native_players SET main_snapshot=decode('{snapshot.SerializeToString().hex()}','hex') WHERE uid={uid}")
        sql(f"DELETE FROM of_native_econ_characters WHERE uid={uid} AND character_id={actor}")
    assert {i.main_item.weapon.instance_id for i in request("GetAllCharacterEquip").items if i.main_item.HasField("weapon")} >= {bow_id}
    retaken = update(0, spear.instance_id, armors=[pb.ArmorInfo(), helmet_slot, pb.ArmorInfo()],
                      posters=[pb.PosterInfo(), pb.PosterInfo()])
    assert retaken.status == pb.StatusCode_OK, ("snapshot-only role and repeated placeholders", retaken)
    current = next(i for i in retaken.character if i.character_id == actor)
    assert current.equipment_presets[0].weapon == spear.instance_id
    assert [x.armor_id for x in current.equipment_presets[0].armors] == [head.instance_id, 0, 0, 0]
    assert update(0, spear.instance_id, armors=[helmet_slot, helmet_slot]).status == pb.StatusCode_BAD_REQ
    assert update(0, 900095).status == pb.StatusCode_BAD_REQ
    print("PASS level-94 spear, absent wearer, snapshot-only character, empty slots and unchanged native ranks")

    families = [
        (201001, 1201102, 2),
        (301002, 1302103, 3),
        (401001, 1401102, 4),
    ]
    award = op("accounts.items.mutate", {"action": "grant", "account_ref": slot, "items": [
        {"item": item, "quantity": 1} for _, item, _ in families
    ]}, token=owner)
    assert award[0] == 200, award[:2]
    historical = []
    for role_id, _, system in families:
        missing_armor = pb.ArmorInfo(armor_id=990394 + system, equip_type=1)
        historical.append(pb.Character(character_id=role_id, equipment_presets=[
            pb.EquipmentPreset(weapon=71 if system == 2 else 0, armors=[missing_armor]),
        ]))
    imported = pb.PlayerMainDataRsp(characters=[current, *historical], team=pb.Team(char1=actor))
    with connection(dsn) as sql:
        sql(f"UPDATE of_native_players SET main_snapshot=decode('{imported.SerializeToString().hex()}','hex') WHERE uid={uid}")
    for role, (_, template, system) in zip(historical, families):
        weapon = next(w for w in request("GetWeapon", weapon_system_type=system).weapons
                      if w.weapon_id == template)
        preset = pb.EquipmentPreset(weapon=weapon.instance_id, armors=role.equipment_presets[0].armors)
        fitted = request("CharacterEquipUpdate", char_id=role.character_id, equipment_preset=preset)
        assert fitted.status == pb.StatusCode_OK, (role.character_id, template, fitted)
        roles = {c.character_id: c for c in fitted.character}
        active = roles[role.character_id].equipment_presets[0]
        assert active.weapon == weapon.instance_id and not any(a.armor_id for a in active.armors)
        assert next(i.main_item.weapon.wearer_id for i in fitted.items
                    if i.main_item.weapon.instance_id == weapon.instance_id) == role.character_id
        empty = request("CharacterEquipUpdate", char_id=role.character_id, equipment_preset=pb.EquipmentPreset())
        assert empty.status == pb.StatusCode_OK and not empty.character[0].equipment_presets[0].weapon
        preset.ClearField("armors")
        assert request("CharacterEquipUpdate", char_id=role.character_id, equipment_preset=preset).status == pb.StatusCode_OK
        preset.armors.add(armor_id=990999, equip_type=1)
        assert request("CharacterEquipUpdate", char_id=role.character_id, equipment_preset=preset).status == pb.StatusCode_BAD_REQ
    print("PASS strike, ranged and magic weapon filters, historical stale armor, empty and already-equipped slots")

    def maximize(account, **credentials):
        return op("accounts.life.max", {"account_ref": account}, **credentials)
    assert maximize(slot, cookie=worker)[0] == 403
    assert maximize("missing-account", token=owner)[0] == 404
    with connection(dsn) as sql:
        sql(f"""INSERT INTO of_native_life_base(uid,kind,level,proficiency) VALUES
            ({uid},1,3,412),({uid},2,12,17)
            ON CONFLICT(uid,kind) DO UPDATE SET level=excluded.level,proficiency=excluded.proficiency""")
    with ThreadPoolExecutor(max_workers=2) as pool:
        responses = list(pool.map(lambda _: maximize(slot, token=owner), range(2)))
    assert all(r[0] == 200 for r in responses), responses
    unchanged, changed = sorted((r[1]["result"] for r in responses), key=lambda r: r["changed"])
    assert unchanged == {"changed": 0, "levels": [], "delivered_live": False}, unchanged
    assert changed["changed"] == 4 and changed["delivered_live"], changed
    notifications = {}
    for _ in range(128):
        header, raw = receive(player.stream)
        if header.msg_id == MsgId.LifeLeveUpRsp:
            message = pb.LifeLeveUpRsp.FromString(raw)
            assert message.status == pb.StatusCode_OK and header.packet_id == 0
            base = message.life_base_info
            notifications[base.life_type] = (base.level, base.proficiency_value)
            if len(notifications) == 4:
                break
    assert notifications == {1: (10, 412), 3: (10, 0), 4: (10, 0), 5: (10, 0)}
    for kind, expected_stats in enumerate([(10,412),(12,17),(10,0),(10,0),(10,0),(1,0)], start=1):
        base = request("GetLifeInfo", life_type=kind).life_base_info
        assert (base.level, base.proficiency_value) == expected_stats, base

    offline = maximize(other["slot"], token=owner)
    assert offline[0] == 200 and offline[1]["result"]["changed"] == 5 and not offline[1]["result"]["delivered_live"], offline
    with old.connect(old.reserve(other["slot"], other["ticket"])) as returning:
        entered(returning)
        for kind in range(1, 7):
            base = call(returning.stream, "GetLifeInfo", next(seq), life_type=kind).life_base_info
            assert base.level == (10 if kind <= 5 else 1) and base.proficiency_value == 0, base
    print("PASS cross-family paper/bow/helmet, native roll retention, preset switching, armor/tool slots, live and offline profession caps, concurrent retries and mod progress")
