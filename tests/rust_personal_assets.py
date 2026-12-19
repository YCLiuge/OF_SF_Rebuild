"""Portable personal asset evidence at the real launcher boundary, before and after undo."""
def enrich(data):
    base=len(data["gear"])
    data["gear"].extend([[1,1006005,25,1],[1,1006006,16,1],[1,1006010,1,1],[1,1002002,1,1]])
    data["fishing_rods"]=[[101001,base+1,321],[0,base+2,202],[0,base+3,0]]
    data["appearance"]={"profile":{"phone_background":8203,"phone_case":7019},"actors":[
        [101001,{"badge":5001,"umbrella_id":4000},{"fishing_rod_instance_id":[1006005,base+1],"logging_axe_instance_id":[1002002,base+4]}]]}
    data["pets"]={"total":3,"capacity":123,"entries":[{
        "item_id":200001009,"level":1,"nature_id":132,"integrity_id":100030,"star":2,"catch_scene_id":1,
        "catch_area_id":7,"catch_time":1760976000,"size":3,"weight":4,"integrity":[[5,14]],
        "special_color":True,"name":"雪团","active":True}]}


def verify_rows(sql,uid,main=None):
    from proto import net_pb2 as pb
    def rows(table,col):return sql(f"SELECT {col} FROM {table} WHERE uid={uid}")
    raw=rows("of_native_econ_characters","encode(payload,'hex')")
    hero=next(r for b in raw if (r:=pb.Character.FromString(bytes.fromhex(b))).character_id==101001)
    equipped=hero.character_appearance
    gear={};pets={}
    for row in rows("of_native_econ_inventory","encode(payload,'hex')"):
        m=pb.ItemDetail.FromString(bytes.fromhex(row)).main_item
        if m.HasField("weapon"):gear[m.weapon.instance_id]=m.weapon
        if m.HasField("pet"):pets[m.pet.instance_id]=m.pet
    assert (equipped.badge,equipped.umbrella_id)==(5001,4000)
    assert gear[equipped.logging_axe_instance_id].weapon_id==1002002
    assert sum(w.weapon_id==1002002 for w in gear.values())==1
    rod=gear[equipped.fishing_rod_instance_id];assert (rod.weapon_id,rod.level,rod.durability)==(1006005,25,321)
    assert any((w.weapon_id,w.level,w.durability)==(1006006,16,202) for w in gear.values())
    assert any((w.weapon_id,w.durability)==(1006010,0) for w in gear.values())
    selected=hero.outfit_presets[hero.in_use_outfit_preset_index];assert selected.preset_index==2 and selected.clothes==4011013 and selected.clothes_dye_scheme_index==1 and selected.outfit_hide_info.hide_braid
    assert rows("of_native_econ_pet_limits","capacity")==["123"] and len(pets)==1
    active=int(rows("of_native_players","exploration_pet")[0]);pet=pets[active]
    assert (pet.name,pet.integrity[0].value,pet.integrity[0].attr,pet.special_color)==("雪团",14,5,True)
    assert rows("of_native_players","phone_case||':'||wallpaper||':'||team_leader_badge")==["7019:8203:5001"]
    if main is not None:
        assert main.pet_instance_id==active and main.phone_case==7019 and main.phone_background==8203
        assert next(c for c in main.characters if c.character_id==101001)==hero


def verify_undone(sql,uid):
    assert sql(f"SELECT exploration_pet FROM of_native_players WHERE uid={uid}")==["0"]
    assert not sql(f"SELECT capacity FROM of_native_econ_pet_limits WHERE uid={uid}")
    assert not sql(f"SELECT payload FROM of_native_econ_items WHERE uid={uid} AND instance")


def verify_character_grant(sock,sql,uid,call,main):
    from proto import net_pb2 as pb
    candidates={401001,302002,403001,101002,402003}
    assert candidates.isdisjoint(c.character_id for c in main.characters)
    assert candidates.isdisjoint(call(sock,"GetCollectItemIds",819).item_ids)
    letter=pb.MailBriefData(mail_id=8001)
    letter.items.add(item_id=6000090,num=1)
    sql(f"INSERT INTO of_native_econ_mail(uid,mail_id,payload) VALUES({uid},8001,decode('{letter.SerializeToString().hex()}','hex'))")
    assert call(sock,"OperateMails",820,mail_id=8001,operate_type=5).status==1
    opened=call(sock,"ItemUse",821,item_id=6000090,num=1)
    assert opened.status==1 and len(opened.items)==1,opened
    missing=opened.items[0].main_item.item_id
    assert missing in candidates and missing in call(sock,"GetCollectItemIds",822).item_ids
    raw=sql(f"SELECT encode(payload,'hex') FROM of_native_econ_characters WHERE uid={uid} AND character_id={missing}")
    added=pb.Character.FromString(bytes.fromhex(raw[0]))
    assert added.character_id==missing and added.level==1 and added.equipment_presets[0].weapon
