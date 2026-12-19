"""Wire assertions called by rust_native_economy on a separate, real enrolled role."""
from collections import Counter
from time import sleep


def exercise(pb, msg, stream, uid, call, query, amount, resources):
    import json
    catalog = {r["i_d"]: r for r in json.loads((resources/"data/Item.json").read_bytes())["item"]["datas"]}
    number = 50100

    def ask(name, **fields):
        nonlocal number
        number += 1
        return call(stream, name, number, **fields)

    def stock(template, value):
        item = pb.ItemDetail()
        row = catalog[template]
        item.extra_quality = row.get("quality", 0)
        item.main_item.item_tag = row["new_bag_item_tag"]
        item.main_item.item_id = item.main_item.base_item.item_id = template
        item.main_item.base_item.num = value
        query(f"""INSERT INTO of_native_econ_items(uid,instance,item_key,payload) VALUES({uid},false,{template},
              decode('{item.SerializeToString().hex()}','hex')) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload""")

    for kind in range(1, 7):
        info, _ = ask("GetLifeInfo", life_type=kind)
        entries, _ = ask("GetLifeSkill", life_type=kind)
        assert info.status == entries.status == pb.StatusCode_OK and info.life_base_info.level == 1, (kind,info)
        assert list(entries.skill_info) == list(info.life_skill.life_skill_info) and entries.skill_info
    assert ask("GetLifeInfo", life_type=8)[0].status == pb.StatusCode_BAD_REQ
    assert ask("LifeLeveUp",life_type=3)[0].status == pb.StatusCode_ProficiencyNotEnough
    stock(101, 999)
    assert ask("LifeSkillLevelUp", life_type=3, skill_id=34300)[0].status == pb.StatusCode_ITEM_NOT_ENOUGH
    stock(101, 1000)
    started, notices = ask("LifeSkillLevelUp", life_type=3, skill_id=34300)
    assert started.status == pb.StatusCode_OK and msg.PackNotice in notices and amount(uid,101) == 0
    again, notices = call(stream,"LifeSkillLevelUp",number,life_type=3,skill_id=34300)
    assert again == started and msg.PackNotice not in notices
    assert ask("LifeSkillLevelUp",life_type=3,skill_id=34100)[0].status == pb.StatusCode_CantLearningTwoSkill
    stock(102, 999)
    accelerated, notices = ask("LifeSkillLevelUp", life_type=3, skill_id=34300, is_force_study=True)
    assert accelerated.status == pb.StatusCode_OK and accelerated.life_skills.life_skill_info[0].lv == 1, accelerated
    assert notices.index(msg.LifeSkillLevelUpNotice) < notices.index(msg.PackNotice)

    stock(5031106, 0)
    assert ask("Handicraft",handicraft_id=5052001)[0].status == pb.StatusCode_ITEM_NOT_ENOUGH
    for key, value in ((3001,400),(5031106,200),(11,1800),(5011004,300),(5031001,30),
                       (20200002,20),(5052010,30),(5054001,30)):
        stock(key,value)
    for name,field,item,kind in (("MakeProp","make_id",5045001,3),("Sewing","sewing_id",5032001,5),
                                 ("Handicraft","handicraft_id",5052001,4),("CookingFood","food_id",5012001,1)):
        made = 0
        previous = amount(uid,item)
        for i in range(42):
            before = amount(uid,5011004) if kind == 1 else 0
            result, notices = ask(name, **{field:item})
            assert result.status == pb.StatusCode_OK, (name,result)
            assert (call(stream,name,number,**{field:item})[0] == result
                    and msg.PackNotice in notices)
            output = result.life_common_result
            if output.is_success:
                assert [r.main_item.item_id for r in output.result_items] == [item]
                made += 1
            elif kind == 1:
                assert output.result_items[0].main_item.item_id==5013000
                assert [(b.item_id,b.num) for b in output.skill_return_items] == [(5011004,2)]
                assert amount(uid,5011004)==before
            if made == (3 if kind == 4 else 1):
                break
        assert made==(3 if kind==4 else 1) and amount(uid,item)==previous+made
        atlas,_=ask("GetOneTypeLifePictorialBookCount",life_type=kind)
        assert {v.id:v.count for v in atlas.life_achieve_count_lst}[item]==made
    reward,_=ask("GetLifeAchievementReward", life_type=4,achieve_id=150520011)
    assert reward.status==pb.StatusCode_OK and {v.main_item.item_id:v.main_item.base_item.num for v in reward.items}=={102:5,130100101:1}, reward
    assert ask("GetLifeAchievementReward",life_type=4,achieve_id=150520011)[0].status==pb.StatusCode_REPEAT_GET_REWARD

    assert ask("Fishing",fishing_pond_id=0)[0].status==pb.StatusCode_BAD_REQ
    rod=1006001
    def cast(bait=5021001):
        return ask("Fishing",fishing_pond_id=1001,fishing_rod_id=rod,fishing_box_id=bait)[0]
    assert cast(5021002).status == pb.StatusCode_LifeLvNotEnough
    stock(5021001,6)
    item=pb.ItemDetail()
    item.main_item.item_id=rod
    item.main_item.item_tag=2
    item.main_item.weapon.weapon_id=rod
    item.main_item.weapon.instance_id=900001
    item.main_item.weapon.durability=10
    query(f"INSERT INTO of_native_econ_items(uid,instance,item_key,payload) VALUES({uid},true,900001,decode('{item.SerializeToString().hex()}','hex'))")
    rod=900001
    for _ in range(250):
        preview=cast()
        assert preview.status == pb.StatusCode_OK,preview
        result=preview.fishing_event_result
        if result.fish_infos and result.cost_time<=8:
            break
        assert ask("Fishing",is_cancel=True)[0].status==pb.StatusCode_OK
    assert result.fish_infos and amount(uid,5021001)==6
    assert cast()==preview
    energy=amount(uid,11)
    sleep(result.cost_time+.15)
    ask("PlayerPing",client_time_ms=123)
    # Retail sends the delayed notice after ping, before the next panel response.
    atlas,seen=ask("GetOneTypeLifePictorialBookCount",life_type=2)
    assert msg.FishingResultNotice in seen and msg.PackNotice in seen and amount(uid,5021001)==5 and amount(uid,11)==energy-1,seen
    assert {r.id:r.count for r in atlas.life_achieve_count_lst}==dict(Counter(f.i_d for f in result.fish_infos))
    saved=bytes.fromhex(query(f"SELECT encode(payload,'hex') FROM of_native_econ_items WHERE uid={uid} AND instance AND item_key=900001")[0])
    assert pb.ItemDetail.FromString(saved).main_item.weapon.durability==10-result.cost_endurance
    assert query(f"SELECT count(*) FROM of_native_life_claims WHERE uid={uid} AND goal=150520011")==["1"]
    print("PASS original wire six profession snapshots, paid study, acceleration, independent craft and gallery, milestone, fishing preview/cancel and one deferred settlement")


def pets(pb,msg,stream,observer,uid,call,query,amount):
    from test_game_realm import encode, receive

    def ask(method,seq,**fields):
        return call(stream,method,seq,**fields)[0]
    assert ask("ChangeSceneChannel",60100,scene_id=1,channel_label=1).status==pb.StatusCode_OK
    assert call(observer,"ChangeSceneChannel",60100,scene_id=1,channel_label=1)[0].status==pb.StatusCode_OK
    fields=dict(monster_id=1009,hp=1,max_hp=5,catch_area_id=0,catcher_id=200100007)
    def capture(seq,**changes):
        return ask("PetCapture",seq,**(fields|changes))
    assert capture(60101,catch_area_id=999999).status==pb.StatusCode_BAD_REQ
    d=pb.ItemDetail()
    d.extra_quality=4
    d.main_item.item_id=d.main_item.base_item.item_id=200100007
    d.main_item.item_tag=55
    d.main_item.base_item.num=3
    query(f"INSERT INTO of_native_econ_items(uid,instance,item_key,payload) VALUES({uid},false,200100007,decode('{d.SerializeToString().hex()}','hex')) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload")
    a=capture(60102)
    b=capture(60103)
    assert a.success and b.success and a.status==b.status==pb.StatusCode_OK and capture(60103)==b
    first,second=(r.items[0].main_item.pet for r in (a,b))
    assert first.instance_id!=second.instance_id and first.catch_scene_id==1 and first.item_id==200001009
    assert amount(uid,200100007)==1
    assert ask("PetRename",60104,pet_instance_id=first.instance_id,name="1\u200b03").status==pb.StatusCode_BAD_REQ
    renamed=ask("PetRename",60105,pet_instance_id=first.instance_id,name="云\u200b\r\n朵\ufeff")
    assert renamed.status==pb.StatusCode_OK and renamed.name=="云朵"
    assert ask("ChangePet",60106,pet_instance_id=first.instance_id).status==pb.StatusCode_OK
    # Deployed pets must refresh both the owner's inventory and the same-room peer view.
    chosen="OFT_云朵"
    change=pb.PetRenameReq(pet_instance_id=first.instance_id,name="OFT_云\u200b\r\n朵\ufeff")
    stream.sendall(encode(msg.PetRenameReq,change.SerializeToString(),60113))
    bag_update=False
    for _ in range(160):
        head,data=receive(stream)
        if head.msg_id==msg.PackNotice:
            bag_update|=any(item.main_item.HasField("pet") and
                            item.main_item.pet.instance_id==first.instance_id and
                            item.main_item.pet.name==chosen for item in pb.PackNotice.FromString(data).items)
        if head.msg_id==msg.PetRenameRsp and head.packet_id==60113:
            reply=pb.PetRenameRsp.FromString(data)
            assert reply.status==pb.StatusCode_OK and reply.pet_instance_id==first.instance_id and reply.name==chosen and bag_update, reply
            break
    else:
        raise AssertionError("No deployed pet rename response")
    for _ in range(160):
        head,data=receive(observer)
        if head.msg_id!=msg.ServerSceneSyncDataNotice:
            continue
        scene=pb.ServerSceneSyncDataNotice.FromString(data)
        if any(action.action_type==pb.SceneActionType_UPDATA_PET and
               action.player.pet_name==chosen and action.player.pet_item_id==first.item_id
               for view in scene.data if view.player_id==uid for action in view.server_data):
            break
    else:
        raise AssertionError("Observer did not see the renamed pet")
    replay,notices=call(stream,"PetRename",60113,pet_instance_id=first.instance_id,name=change.name)
    assert replay==reply and msg.PackNotice not in notices and msg.ServerSceneSyncDataNotice not in notices
    assert ask("PetRename",60114,pet_instance_id=first.instance_id,name="Bearer token").status==pb.StatusCode_BAD_REQ
    assert ask("PetRename",60115,pet_instance_id=first.instance_id,name="OF\u200bT_012345678901").status==pb.StatusCode_BAD_REQ
    assert call(observer,"PetRename",60116,pet_instance_id=first.instance_id,name="别人的宠物")[0].status==pb.StatusCode_PET_NOT_FOUND
    assert ask("PetDecompose",60107,pet_instance_ids=[first.instance_id,second.instance_id]).status==pb.StatusCode_BAD_REQ
    released=ask("PetDecompose",60108,pet_instance_ids=[second.instance_id])
    assert released.status==pb.StatusCode_OK and released.items
    assert ask("PetDecompose",60108,pet_instance_ids=[second.instance_id])==released
    assert ask("PetDecompose",60109,pet_instance_ids=[second.instance_id]).status==pb.StatusCode_PET_NOT_FOUND
    assert ask("ChangeSceneChannel",60110,scene_id=9999,channel_label=1).status==pb.StatusCode_OK
    restored,_=call(stream,"PlayerMainData",60111)
    assert restored.pet_instance_id==first.instance_id
    print("PASS pet rename: Unity input, owner inventory, same-room scene, receipt replay and foreign ownership")
    return first.instance_id,chosen


def archaeology(pb,msg,stream,uid,call,query,resources):
    import json
    from test_game_realm import encode,receive
    def ask(method,seq,**values):
        return call(stream,method,seq,**values)[0]
    def stock(item,value):
        d=pb.ItemDetail()
        d.main_item.item_id=d.main_item.base_item.item_id=item
        d.main_item.item_tag=8
        d.main_item.base_item.num=value
        query(f"INSERT INTO of_native_econ_items(uid,instance,item_key,payload) VALUES({uid},false,{item},decode('{d.SerializeToString().hex()}','hex')) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload")
    for item,value in ((5090001,1),(5090002,1),(101,5000),(102,3000)):
        stock(item,value)
    exhibit=ask("TreasureIllustrationReward",62100,archaeology_type=0,id=1)
    assert exhibit.status==pb.StatusCode_OK and exhibit.rewards,exhibit
    assert ask("TreasureIllustrationReward",62100,archaeology_type=0,id=1)==exhibit
    assert ask("TreasureIllustrationReward",62101,archaeology_type=0,id=5090001).status==pb.StatusCode_REPEAT_GET_REWARD
    milestone=ask("GetTreasureAchieveReward",62102,archaeology_type=0,achieve_id=150000501)
    assert milestone.status==pb.StatusCode_OK and 150000501 in milestone.rewarded_achieve_ids,milestone
    info=ask("TreasureIllustrationInfo",62103)
    assert 1 in info.book_reward and 150000501 in next(g for g in info.achieves if g.achieve_type==0).rewarded_treasure_achieve_id_lst
    def buy(grid,no):
        r=ask("ShopBuy",no,shop_id=15000,grid_id=grid,buy_times=1)
        assert r.status==pb.StatusCode_OK,r
        return r.items[0].main_item
    shovel=buy(35,62105).weapon.instance_id
    treasure=buy(36,62106).treasure
    assert ask("TreasureDig",62107,treasure_id=treasure.instance_id).status==pb.StatusCode_BAD_REQ
    assert ask("ChangeSceneChannel",62108,scene_id=treasure.scene_id).status==pb.StatusCode_OK
    assert ask("UpdateCharacterAppearance",62109,char_id=101001,appearance=pb.CharacterAppearance(shovel_instance_id=shovel)).status==pb.StatusCode_OK
    scenes=json.loads((resources/"data/ScenesConfigAsset.json").read_bytes())["Scenes"]
    scene=next(s for s in scenes if s["ID"]==treasure.scene_id)
    zone,group=next((zone,g) for zone in scene["GatherPointSetInfo"] for g in zone["GatherPointSets"] if g.get("Index",0)==treasure.gather_point_index and any(p.get("Index")==treasure.life_gather_point_index for p in g.get("LifeGatherPointers",[])))
    position=pb.PlayerSceneRecordReq()
    record=position.data.char_recorder_data_lst.add(char_id=101001)
    for axis in ("x","z"):
        coordinate=zone["MinStartPoint"].get(axis,0)+(group.get("SetIndex",{}).get(axis,0)+.5)*zone["CellSize"]
        setattr(record.pos,axis,round(coordinate*100))
    stream.sendall(encode(msg.PlayerSceneRecordReq,position.SerializeToString(),62110))
    for _ in range(128):
        h,_=receive(stream)
        if h.msg_id==msg.PlayerSceneSyncDataNotice: break
    settled=ask("TreasureDig",62111,treasure_id=treasure.instance_id)
    assert settled.status==pb.StatusCode_OK and settled.rewards and settled.treasure_id==treasure.instance_id,settled
    assert ask("TreasureDig",62111,treasure_id=treasure.instance_id)==settled
    assert ask("TreasureDig",62112,treasure_id=treasure.instance_id).status==pb.StatusCode_ITEM_NOT_ENOUGH
    print("PASS archaeology books, aliases, milestones, map/shovel purchase, field coordinates and single-settlement map consumption")


def restaurant(pb,stream,uid,call,query,amount):
    from itertools import count
    seq=count(62500)
    # This fixture checks the food / grid state machine. A loopback client
    # otherwise sends 1,600+ buy and mix operations in two seconds and tests
    # overload handling instead. Keep the normal production policy active.
    def act(method,activity=12000,**values):
        sleep(.02)
        return call(stream,"RestaurantGame"+method,next(seq),activity_id=activity,**values)[0]
    for theme in range(12000,12004):
        s=act("Info",theme)
        assert s.status==pb.StatusCode_OK and len(s.grid_list)==24 and s.dungeon_info.dungeon_id==1001,s
        assert len(s.dungeon_info.customer_list)==4
    assert act("QuestReward",quest_id=1).status==pb.StatusCode_FAIL
    before=amount(uid,1601)
    assert act("QuestReward",quest_id=101).status==pb.StatusCode_OK
    assert amount(uid,1601)==before+600
    assert act("QuestReward",quest_id=101).status==pb.StatusCode_REPEAT_GET_REWARD
    def buy():
        r=act("Operate",type=1,buy_pool_id=1001)
        assert r.status==pb.StatusCode_OK,r
        return r.grid[0]
    def recycle(tile):
        assert act("Operate",type=3,grid=[tile.index]).status==pb.StatusCode_OK
    a=buy()
    assert act("Operate",type=2,grid=[a.index,a.index]).status==pb.StatusCode_BAD_REQ
    recycle(a)
    first=act("Info").dungeon_info
    for patron in first.customer_list:
        for _ in range(9):
            for attempt in range(400):
                a=buy()
                if a.food==patron.food:
                    chosen=a
                    break
                b=buy()
                if a.food!=b.food:
                    recycle(a)
                    recycle(b)
                    continue
                m=act("Operate",type=2,grid=[a.index,b.index])
                assert m.status==pb.StatusCode_OK,m
                chosen=m.grid[-1]
                if chosen.food==patron.food: break
                recycle(chosen)
            else: raise AssertionError("configured restaurant food absent from purchase/mix")
            served=act("Eat",grid=chosen.index,customer_index=patron.customer_index)
            assert served.status==pb.StatusCode_OK,served
    assert served.dungeon_info.dungeon_id==1002
    assert act("QuestReward",quest_id=1).status==pb.StatusCode_OK
    assert act("QuestReward",quest_id=1).status==pb.StatusCode_REPEAT_GET_REWARD
    query(f"""UPDATE of_native_restaurant SET state=convert_to((convert_from(state,'UTF8')::jsonb||jsonb_build_object('day','2000-01-01'))::text,'UTF8') WHERE uid={uid} AND activity=12000""")
    assert act("QuestReward",quest_id=101).status==pb.StatusCode_OK
    assert act("QuestReward",quest_id=1).status==pb.StatusCode_REPEAT_GET_REWARD
    print("PASS native four restaurant themes, shared-wallet rewards, buy, mix, recycle, 36 servings, daily reset and permanent receipts")


def collections(pb,stream,uid,call,amount):
    def go(m,n,id):return call(stream,m,n,item_id=id)[0]
    call(stream,"ChangeSceneChannel",63000,scene_id=9999)
    assert go("CollectionReward",63001,10101001).status==pb.StatusCode_NOT_COLLECTED
    assert go("Collecting",63002,10101001).status==pb.StatusCode_BAD_REQ
    call(stream,"ChangeSceneChannel",63003,scene_id=1)
    before=amount(uid,102)
    r=go("Collecting",63004,10101001)
    assert r.status==pb.StatusCode_OK and r.collections[0].item_map[10101001].status==pb.NotReward,r
    assert go("Collecting",63005,10101001).status==pb.StatusCode_ALREADY_COLLECTED
    claimed=go("CollectionReward",63006,10101001)
    assert claimed.status==pb.StatusCode_OK and claimed.collection_reward_data.status==pb.Reward and amount(uid,102)==before+10,claimed
    assert go("CollectionReward",63007,10101001).status==pb.StatusCode_COLLECTION_ALREADY_REWARDED
    print("PASS scene-bound discovery, collection level, paid manual collection claim and once-only proof")


def gathering(pb,stream,uid,call,query,resources):
    import json
    defs=json.loads((resources/"data/Gather.json").read_bytes())
    scene=next(s for s in json.loads((resources/"data/ScenesConfigAsset.json").read_bytes())["Scenes"] if s["ID"]==9999)
    points={p.get("Index",0):p["GatherID"] for r in scene["GatherPointSetInfo"] for c in r["GatherPointSets"] for p in c.get("LifeGatherPointers",[]) if "GatherID" in p}
    info={r["i_d"]:r["gather_group_info"][0] for r in defs["gather"]["datas"]}
    def gather(key,n,lucky=False):
        return call(stream,"Gather",n,gather_item=pb.GatherItem(index=next(i for i,v in points.items() if v==key),reward=info[key]["reward"],is_lucky=lucky))[0]
    call(stream,"ChangeSceneChannel",63500,scene_id=9999)
    main=call(stream,"PlayerMainData",63501)[0]
    lead=next(c for c in main.characters if c.character_id==main.team.char1)
    net=lead.character_appearance.insect_net_instance_id
    assert net and call(stream,"CharacterGatherWeaponUpdate",63502,character_id=lead.character_id,weapon_id=net)[0].status==pb.StatusCode_OK
    assert gather(100003,63503).status==pb.StatusCode_GATHER_WEAPON_TYPE_DIFFER
    # A migrated character can exist only in the profile snapshot, with no delta.
    snapshot=query(f"SELECT coalesce(encode(main_snapshot,'hex'),'NULL') FROM of_native_players WHERE uid={uid}")[0]
    selector=f"uid={uid} AND character_id={lead.character_id}"
    delta=query(f"DELETE FROM of_native_econ_characters WHERE {selector} RETURNING encode(payload,'hex')")[0]
    try:
        lead.gather_weapon=net
        query(f"UPDATE of_native_players SET main_snapshot=decode('{main.SerializeToString().hex()}','hex') WHERE uid={uid}")
        got=gather(400001,63504,True)
    finally:
        saved="NULL" if snapshot=="NULL" else f"decode('{snapshot}','hex')"
        query(f"UPDATE of_native_players SET main_snapshot={saved} WHERE uid={uid}")
        query(f"INSERT INTO of_native_econ_characters(uid,character_id,payload) VALUES({uid},{lead.character_id},decode('{delta}','hex'))")
    assert got.status==pb.StatusCode_OK and got.items[0].main_item.base_item.num==3,got
    assert gather(400001,63504,True)==got
    assert got.group_gather_limit.gather_limit==got.scene_gather_limit.gather_limits[0]
    item=got.items[0].main_item.item_id
    book=call(stream,"GetOneTypeLifePictorialBookCount",63505,life_type=6)[0]
    assert any(g.id==item and g.count==3 for g in book.life_achieve_count_lst),book
    assert call(stream,"Gather",63506,gather_item=pb.GatherItem(index=0xffffffff,reward=info[400001]["reward"]))[0].status==pb.StatusCode_BAD_REQ
    query(f"UPDATE of_native_gather_counts SET used=10000 WHERE uid={uid} AND scope=0 AND place=9999 AND kind=3")
    assert gather(400001,63507).status==pb.StatusCode_GATHER_LIMIT
    query(f"UPDATE of_native_gather_counts SET day=0 WHERE uid={uid}")
    next_day=gather(400001,63508)
    assert next_day.status==pb.StatusCode_OK and next_day.scene_gather_limit.gather_limits[0].gather_num==2 and next_day.scene_gather_limit.gather_limits[0].gather_limit_num==1
    assert next_day.group_gather_limit.gather_limit.lucky_gather_limit_num==0
    # A stale client may still show the bonus after one of the two quotas ran out.
    for scope in (0,1):
        query(f"UPDATE of_native_gather_counts SET lucky=CASE WHEN scope={scope} THEN 10000 ELSE 0 END WHERE uid={uid} AND kind=3")
        normal=gather(400001,63509+scope,True)
        assert normal.status==pb.StatusCode_OK and normal.items[0].main_item.base_item.num==1,normal
        limits=(normal.scene_gather_limit.gather_limits[0],normal.group_gather_limit.gather_limit)
        assert limits[scope].lucky_gather_limit_num==10000 and limits[1-scope].lucky_gather_limit_num==0
        assert all(v.gather_limit_num==2+scope for v in limits)
        assert gather(400001,63509+scope,True)==normal
    book=call(stream,"GetOneTypeLifePictorialBookCount",63511,life_type=6)[0]
    assert any(g.id==item and g.count==6 for g in book.life_achieve_count_lst),book
    print("PASS authored gather spawn, equipped tool, lucky items, atlas, once-only replay, independent bonus caps and rollover")


def ground(pb,stream,other,uid,call,query):
    from itertools import count
    seq=count(64000)
    def rpc(s,m,**f):return call(s,m,next(seq),**f)[0]
    def travel(s,ch):assert rpc(s,"ChangeSceneChannel",scene_id=1,channel_label=ch).status==pb.StatusCode_OK
    def flag(state):return rpc(stream,"FlagBattleStateUpdate",battle_id=110020,mission_type=pb.EMissionType_NormalBattle,battle_state=state)
    def hit(who,monster):return rpc(who,"MonsterDead",monster_id=monster,monster_index=0)
    def pick(who,i,k):return rpc(who,"Pickup",drop_item_index=i,pick_index=k)
    travel(stream,1)
    travel(other,1)
    assert hit(stream,1006).status==pb.StatusCode_BAD_REQ
    for _ in range(90):
        assert flag(pb.Start).status==pb.StatusCode_OK
        assert hit(stream,9007).status==pb.StatusCode_BAD_REQ
        r=hit(stream,1006)
        assert r.status==pb.StatusCode_OK,r
        assert not hit(stream,1006).HasField("drop_item")
        assert flag(pb.Finish).status==pb.StatusCode_OK
        if r.HasField("drop_item"):break
    else: raise AssertionError("no ground item after 90 independent 20% authored rolls")
    i=r.drop_item.index
    assert r.drop_item.items
    assert pick(other,i,-1).status==pb.StatusCode_BAD_REQ
    assert pick(stream,i,len(r.drop_item.items)+2).status==pb.StatusCode_BAD_REQ
    travel(stream,2)
    assert pick(stream,i,-1).status==pb.StatusCode_BAD_REQ
    travel(stream,1)
    volume=len(r.drop_item.items)
    n=next(seq)
    result=call(stream,"Pickup",n,drop_item_index=i,pick_index=-1)[0]
    assert result.status==pb.StatusCode_OK and len(result.items)>=1,result
    assert call(stream,"Pickup",n,drop_item_index=i,pick_index=-1)[0]==result
    assert pick(stream,i,-1).status==pb.StatusCode_BAD_REQ
    assert query(f"SELECT count(*) FROM of_native_ground_items WHERE uid={uid} AND idx={i}")==["0"]
    assert volume<=2
    print("PASS signed active field encounter, eligible monster, ground roll, cross-player/channel isolation, partial index validation and idempotent bag transfer")


def timed_effects_and_chest(pb,msg,stream,other,uid,call,query,amount):
    from test_game_realm import next_msg
    from time import time
    from itertools import count
    sequence=count(69000)
    def ask(name,**fields):
        return call(stream,name,next(sequence),**fields)
    def supply(idx):
        return ask("TreasureBoxOpen",box_type=0,treasure_box_index=idx,loc_type=0)[0]
    assert ask("ChangeSceneChannel",scene_id=1,channel_label=1)[0].status==1
    prior=amount(uid,124)
    assert supply(17).items
    bonus=next_msg(stream,msg.MoonQuestGamePlayRewardNotice,pb.MoonQuestGamePlayRewardNotice)
    assert bonus.id==1120 and [(v.main_item.item_id,v.main_item.base_item.num) for v in bonus.rewards]==[(124,3)]
    assert amount(uid,124)==prior+3 and supply(17).items and amount(uid,124)==prior+3
    assert query(f"SELECT count(*) FROM of_native_chest_fragment_checks WHERE uid={uid} AND scene=1 AND idx=17")==["1"]
    def set_stack(item,n,tag):
        d=pb.ItemDetail();m=d.main_item;m.item_id=item;m.item_tag=tag;m.base_item.item_id=item;m.base_item.num=n
        query(f"INSERT INTO of_native_econ_items(uid,item_key,instance,payload) VALUES({uid},{item},false,decode('{d.SerializeToString().hex()}','hex')) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload")
    for item,n in ((5013001,3),(5013005,2),(491,1)):
        set_stack(item,n,29 if item==491 else 10)
    def effects():
        return {v.buff_id:v.end_time for g in ask("PlayerMainData")[0].player_buffs for v in g.buff_lst}
    first=next(sequence);before=int(time())
    result,frames=call(stream,"ItemUse",first,item_id=5013001,num=2)
    assert result.status==1 and frames.index(msg.PackNotice)<frames.index(msg.PlayerBuffNotice)<frames.index(msg.ServerSceneSyncDataNotice)
    assert abs(effects()[5013001]-before-1800)<10 and amount(uid,5013001)==1
    repeated,frames=call(stream,"ItemUse",first,item_id=5013001,num=2)
    assert repeated==result and msg.PlayerBuffNotice not in frames and amount(uid,5013001)==1
    assert ask("ItemUse",item_id=5013001,num=2)[0].status==13
    assert ask("ItemUse",item_id=5013005,num=1)[0].status==1
    assert set(effects())=={5013005}
    def dress():
        return ask("OutfitPresetUpdate",char_id=101001,preset=pb.OutfitPreset(hair=4013022,clothes=4100013))[0]
    assert dress().status!=1
    assert ask("ItemUse",item_id=491,num=1)[0].status==1 and dress().status==1
    query(f"UPDATE of_native_consumable_effects SET ends=floor(extract(epoch from clock_timestamp()))::bigint+4 WHERE uid={uid}")
    assert set(effects())=={491,5013005}
    assert ask("DungeonEnter",dungeon_id=11101,char1=101001)[0].status==1
    assert ask("CharacterDead",character_id=101001)[0].status==1
    from test_native_events import rpc
    types={msg.ServerSceneSyncDataNotice:pb.ServerSceneSyncDataNotice,msg.PlayerBuffNotice:pb.PlayerBuffNotice,msg.OutfitPresetUpdateNotice:pb.OutfitPresetUpdateNotice}
    rpc(other,"GetWeapon",next(sequence),notices=types)
    sleep(4.2)
    ask("PlayerPing",client_time_ms=839)
    _,frames=rpc(stream,"PlayerPing",next(sequence),notices=types,client_time_ms=840)
    removed=next(r for r in frames if isinstance(r,pb.PlayerBuffNotice))
    assert {(b.buff_id,b.end_time) for g in removed.player_buffs for b in g.buff_lst}=={(491,0),(5013005,0)}
    assert any(isinstance(r,pb.OutfitPresetUpdateNotice) for r in frames)
    views=[action.player for v in frames if isinstance(v,pb.ServerSceneSyncDataNotice) for d in v.data for action in d.server_data if action.action_type==pb.SceneActionType_UPDATE_FASHION]
    assert views and views[-1].team.char1.is_dead and views[-1].team.char1.outfit_preset.clothes==4011013 and not views[-1].food_buff_ids and not views[-1].global_buff_ids
    _,remote=rpc(other,"GetWeapon",next(sequence),notices=types)
    assert not any(d.player_id==uid for r in remote if isinstance(r,pb.ServerSceneSyncDataNotice) for d in r.data)
    assert ask("DungeonExit")[0].status==1
    main=ask("PlayerMainData")[0];role=next(c for c in main.characters if c.character_id==101001)
    assert not any(g.buff_lst for g in main.player_buffs) and role.outfit_presets[0].hair==4011012 and role.outfit_presets[0].clothes==4011013
    assert dress().status!=1 and query(f"SELECT count(*) FROM of_native_consumable_effects WHERE uid={uid}")==["0"]
    print("PASS outdoor chest source 1120 / one roll per supply cycle; paid food replacement, duplicate receipt, native timer, wardrobe expiry and persisted character defaults")


def wishes(pb,buyer,recipient,uid,target,call,query,amount):
    from itertools import count
    seq=count(65500)
    def rpc(s,m,**v):return call(s,m,next(seq),**v)[0]
    def create(board,key):
        assert rpc(recipient,"WishListOperate",operate_type=1,shop_id=board,grid_id=key).status==pb.StatusCode_OK
        return next(w for w in rpc(recipient,"WishListByFriendId",player_id=target).wish_list if (w.shop_id,w.grid_id)==(board,key))
    def send(w):return rpc(buyer,"WishListBuy",player_id=target,info=w)
    first=create(201,1)
    assert rpc(recipient,"WishListOperate",operate_type=1,shop_id=201,grid_id=1).status==pb.StatusCode_WISH_LIST_EXIST
    assert rpc(recipient,"WishListOperate",operate_type=2,shop_id=201,grid_id=1).status==pb.StatusCode_OK
    current=create(201,1)
    assert current.create_time>first.create_time and send(current).status==pb.StatusCode_FRIEND_NOT_EXIST
    assert rpc(buyer,"FriendAdd",player_id=target).status==pb.StatusCode_OK
    assert rpc(recipient,"FriendHandle",player_id=uid,is_agree=True).status==pb.StatusCode_OK
    assert send(current).status==pb.StatusCode_FRIEND_INTIMACY_NOT_ENOUGH
    query(f"UPDATE of_native_friends SET intimacy=1000 WHERE (owner,other_uid) IN (({uid},{target}),({target},{uid}))")
    assert send(current).status==pb.StatusCode_FRIEND_DAYS_NOT_ENOUGH
    query(f"UPDATE of_native_friend_since SET since=since-90000 WHERE a={min(uid,target)} AND b={max(uid,target)}")
    assert send(first).status==pb.StatusCode_WISH_LIST_NOT_EXIST
    before=amount(uid,108)
    assert send(current).status==pb.StatusCode_OK and send(current).status==pb.StatusCode_OK
    assert amount(uid,108)==before
    letters=[m for m in rpc(recipient,"GetMails").mails if m.sender=="罗塔售后部" and any(i.item_id==127 for i in m.items)]
    assert len(letters)==1,letters
    assert rpc(recipient,"OperateMails",operate_type=pb.MailOperateType_CLAIM,mail_id=letters[0].mail_id).status==pb.StatusCode_OK
    wallet=pb.ItemDetail()
    wallet.main_item.item_id=wallet.main_item.base_item.item_id=108
    wallet.main_item.item_tag=9
    wallet.main_item.base_item.num=10000
    query(f"INSERT INTO of_native_econ_items(uid,instance,item_key,payload) VALUES({uid},false,108,decode('{wallet.SerializeToString().hex()}','hex')) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload")
    w=create(900,1)
    listed=rpc(buyer,"WishListByShopId",shop_id=900,grid_id=1)
    assert [f.info.player_id for f in listed.info]==[target]
    paid=send(w)
    assert paid.status==pb.StatusCode_OK and paid.week_send_count==1 and send(w)==paid and amount(uid,108)==9700,paid
    for key in (2,3):assert send(create(900,key)).week_send_count==key
    w=create(900,4)
    assert send(w).status==pb.StatusCode_WISH_LIST_SEND_LIMIT
    query(f"UPDATE of_native_wish_weeks SET week='2000-01-03' WHERE uid={uid}")
    print("PASS native wish list membership, timestamp generation, virtual and paid gifts, friend age/intimacy, search, weekly quota and duplicate order")
    return w
