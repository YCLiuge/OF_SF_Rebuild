"""Exercise native sweep payments and paid/unpaid material-chest state across visits."""
import json
from collections import Counter


def verify(a,uid,ask,sql,legacy):
    from test_game_realm import pb
    from test_native_gacha import call
    def stock(i,n):
        d=pb.ItemDetail();d.main_item.item_id=i;d.main_item.base_item.item_id=i;d.main_item.base_item.num=n
        raw=d.SerializeToString().hex()
        sql(f"INSERT INTO of_native_econ_items VALUES({uid},false,{i},decode('{raw}','hex')) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload")
    def amt(i):
        raw=sql(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory WHERE uid={uid} AND NOT instance AND item_key={i}")
        return pb.ItemDetail.FromString(bytes.fromhex(raw[0])).main_item.base_item.num if raw else 0
    sql(f"UPDATE of_native_players SET level=1,exp=0 WHERE uid={uid}")
    stock(10,120);stock(102,1);stock(108,2)
    ask(a,"PlayerLevelReward",level=1);ask(a,"PlayerLevelReward",220,level=2)
    ask(a,"ItemSweep",3,item_id=101,count=1,is_sweep=True)
    gold=amt(101)
    r=call(a,"ItemSweep",9001,item_id=101,count=360,is_sweep=True)
    assert r.status==1 and sum(x.main_item.base_item.num for x in r.rewards if x.main_item.item_id==1)==30
    assert call(a,"ItemSweep",9001,item_id=101,count=360,is_sweep=True)==r
    assert amt(101)==gold+360 and amt(10)==117
    ask(a,"ItemSweep",item_id=101,count=360);assert amt(102)==amt(108)==0
    ask(a,"ItemSweep",13,item_id=101,count=360);assert amt(101)==gold+720
    did=120201
    sql(f"UPDATE of_native_players SET level=80 WHERE uid={uid}")
    def generic(typ,*ns):return ask(a,typ,generic_msg_id=2,params=[{"int_value":n} for n in (did,*ns)])
    assert generic("GenericGameB").params[-1].int_value==1
    assert generic("GenericGameA",2).params[-1].int_value==2
    assert generic("GenericGameB").params[-1].int_value==2
    assert ask(a,"GenericGameB",generic_msg_id=6).params[0].int_value==1003
    stock(10,120);earned=call(a,"DungeonSweep",9002,dungeon_id=did)
    assert earned.status==1 and call(a,"DungeonSweep",9002,dungeon_id=did)==earned,earned
    assert amt(10)==60
    ask(a,"DungeonEnter",dungeon_id=did,char1=101001)
    ask(a,"DungeonSweep",302,dungeon_id=did)
    ask(a,"DungeonFinish")
    def open_box():return ask(a,"TreasureBoxOpen",treasure_box_index=0,loc_type=1)
    rolled=open_box();assert open_box()==rolled
    assert sum(i.main_item.base_item.num for i in rolled.items if i.main_item.item_id==1)==600
    assert amt(10)==60
    generic("GenericGameB",3)
    pick=call(a,"TreasureBoxPickup",9003,box_index=0,loc_type=1,pick_index=0)
    assert pick.status==1 and call(a,"TreasureBoxPickup",9003,box_index=0,loc_type=1,pick_index=0)==pick
    assert amt(10)==0 and len(open_box().items)==len(rolled.items)-1
    ask(a,"DungeonExit");ask(a,"DungeonEnter",dungeon_id=did,char1=101001)
    assert len(open_box().items)==len(rolled.items)-1
    ask(a,"TreasureBoxPickup",box_index=0,loc_type=1,pick_index=-1)
    ask(a,"DungeonRepeatEnter",char1=101001)
    fresh=open_box();assert sum(i.main_item.base_item.num for i in fresh.items if i.main_item.item_id==1)==900
    ask(a,"TreasureBoxPickup",13,box_index=0,loc_type=1,pick_index=-1);assert open_box()==fresh
    ask(a,"DungeonExit")
    armor=220201
    stock(10,60);ask(a,"DungeonEnter",dungeon_id=armor,char1=101001)
    ask(a,"DungeonFinish");preview=open_box()
    source=next(i for i in preview.items if i.main_item.HasField("armor"))
    size=ask(a,"TempPackSort").temp_pack.max_size
    assert source.main_item.armor.instance_id and size>0
    blockers=[]
    for slot in range(1,size+1):
        v=pb.ItemDetail.FromString(source.SerializeToString())
        v.pack_type=pb.ItemDetail.PackType_TempPack;v.main_item.temp_pack_index=slot;v.main_item.armor.instance_id=523000+slot
        blockers.append(f"({uid},{slot},decode('{v.SerializeToString().hex()}','hex'))")
    sql("INSERT INTO of_native_temp_pack VALUES "+",".join(blockers))
    ask(a,"TreasureBoxPickup",1410,box_index=0,loc_type=1,pick_index=-1)
    assert open_box()==preview and amt(10)==60
    sql(f"DELETE FROM of_native_temp_pack WHERE uid={uid}")
    ask(a,"TreasureBoxPickup",box_index=0,loc_type=1,pick_index=-1)
    assert amt(10)==30 and source.main_item.armor.instance_id in {v.armor.instance_id for v in ask(a,"TempPackSort").temp_pack.item_infos}
    ask(a,"DungeonExit")
    print("PASS native item/dungeon sweep, typed reward quantities, shared preference A/B, source payment split, paid partial chest across visits and failed debit rollback")

    source = json.loads((legacy / "resources/data/Weapon.json").read_bytes())
    kinds = {row["i_d"]: row.get("new_weapon_type", 0) for row in source["weapon"]["datas"]}
    weapon_dungeon = 220101
    rifle_user, second_rifle_user, scout, gauntlet_user = 302002, 302003, 101001, 201001
    # The rifle specialist holds a gauntlet to distinguish authored aptitude
    # from equipped weapon. A duplicate rifle specialist must not stack odds.
    gauntlet = next(w for w in ask(a, "GetWeapon").weapons if w.weapon_id == 1201101)
    ask(a, "CharacterEquipUpdate", char_id=rifle_user,
        equipment_preset=pb.EquipmentPreset(weapon=gauntlet.instance_id))

    def sample_sweep(first, second=0, third=0, dungeon=weapon_dungeon):
        stock(10, 120 * 90)
        ask(a, "UpdateTeam", char1=first, char2=second, char3=third)
        ask(a, "GenericGameB", generic_msg_id=2,
            params=[{"int_value": dungeon}, {"int_value": 3}])
        counts = Counter()
        for _ in range(120):
            roll = ask(a, "DungeonSweep", dungeon_id=dungeon)
            weapons = [kinds[r.main_item.weapon.weapon_id] for r in roll.rewards
                       if r.main_item.HasField("weapon")]
            assert len(weapons) == 3, roll
            counts.update(weapons)
        return counts

    neutral = sample_sweep(scout)
    single = sample_sweep(rifle_user)
    duplicate = sample_sweep(rifle_user, second_rifle_user)
    def near_forty(counts, preferred, label):
        share = sum(counts[weapon] for weapon in preferred) / sum(counts.values())
        assert 0.28 < share < 0.52, (label, share, dict(counts))
        return round(share * 100, 1)

    assert neutral[16] / sum(neutral.values()) < 0.24, neutral
    solo_percent = near_forty(single, [16], "rifle specialist")
    duplicate_percent = near_forty(duplicate, [16], "duplicate rifle specialists")
    ask(a, "UpdateTeam", char1=rifle_user, char2=gauntlet_user)
    ask(a, "DungeonEnter", dungeon_id=weapon_dungeon, char1=scout)
    opened = Counter()
    for index in range(120):
        if index:
            ask(a, "DungeonRepeatEnter", char1=scout)
        ask(a, "DungeonFinish")
        roll = open_box()
        picked = [kinds[r.main_item.weapon.weapon_id] for r in roll.items
                  if r.main_item.HasField("weapon")]
        assert len(picked) == 3, roll
        opened.update(picked)
    chest_percent = near_forty(opened, [11, 16], "overworld mixture, different dungeon party")
    ask(a, "DungeonExit")
    # The narrow pool here already assigns 10 of 16 eligible templates to
    # these three types at each quality. The preference must not dilute it.
    narrow = sample_sweep(101002, gauntlet_user, 402002, dungeon=330701)
    narrow_share = sum(narrow[t] for t in (1, 11, 17)) / sum(narrow.values())
    assert 0.52 < narrow_share < 0.73, ("higher authored share", narrow_share, dict(narrow))
    ask(a, "UpdateTeam", char1=scout)
    print(f"PASS real weapon rewards (360 each): neutral rifle {neutral[16]/3.6:.1f}%, "
          f"solo {solo_percent}%, same aptitude twice {duplicate_percent}%, "
          f"mixed weapon chest {chest_percent}%, higher authored share {narrow_share:.1%}")

    high_temperature = 220106
    previous = pb.DungeonData(dungeon_id=220105, finish_times=1).SerializeToString().hex()
    sql(f"INSERT INTO of_native_dungeons VALUES({uid},220105,decode('{previous}','hex')) ON CONFLICT(uid,did) DO UPDATE SET data=excluded.data")
    previous_world = sql(f"SELECT coalesce(world_selected::text,'NULL') FROM of_native_players WHERE uid={uid}")[0]
    sql(f"UPDATE of_native_players SET world_selected=5 WHERE uid={uid}")
    stock(10, 10000)
    magnifiers = {1202410, 1202510}

    def multiplier(rate):
        ask(a,"GenericGameB",generic_msg_id=2,
            params=[{"int_value":high_temperature},{"int_value":rate}])

    def weapons(items, count):
        result = [d.main_item.weapon for d in items if d.main_item.HasField("weapon")]
        assert len(result) == count and all(90 <= w.level <= 100 for w in result)
        return result

    multiplier(1)
    available = amt(10)
    weapons(ask(a,"DungeonSweep",dungeon_id=high_temperature).rewards, 6)
    assert amt(10) == available - 30

    multiplier(3)
    seen = set()
    for _ in range(48):
        available = amt(10)
        swept = ask(a,"DungeonSweep",dungeon_id=high_temperature)
        assert amt(10) == available - 90
        seen.update(w.weapon_id for w in weapons(swept.rewards,18))
        if magnifiers <= seen:
            break
    assert magnifiers <= seen, ("3× sweep", seen)

    ask(a,"DungeonEnter",dungeon_id=high_temperature,char1=scout)
    seen.clear()
    for visit in range(48):
        if visit:
            ask(a,"DungeonRepeatEnter",char1=scout)
        ask(a,"DungeonFinish")
        available = amt(10)
        preview = open_box()
        assert amt(10) == available
        gear = weapons(preview.items,18)
        seen.update(w.weapon_id for w in gear)
        if magnifiers <= seen:
            break
    assert magnifiers <= seen, ("3× chest", seen)
    assert open_box() == preview
    claimed = ask(a,"TreasureBoxPickup",box_index=0,loc_type=1,pick_index=-1)
    assert {w.instance_id for w in weapons(claimed.items,18)} == {w.instance_id for w in gear}
    assert amt(10) == available - 90
    ask(a,"DungeonExit")
    ask(a,"TempPackItemStore")
    sql(f"UPDATE of_native_players SET world_selected={previous_world} WHERE uid={uid}")
    print("PASS high-temperature VI: purple and gold magnifiers in 3× sweep and hand-cleared chest, fixed gear count and vitality cost")
