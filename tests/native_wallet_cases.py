"""Original-client assertions on an isolated PostgreSQL realm."""
def check_recovery(rpc, sock, uid, query, pb):
    def stored(item):
        raw = query(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory WHERE uid={uid} AND NOT instance AND item_key={item}")[0]
        return pb.ItemDetail.FromString(bytes.fromhex(raw))

    def hold(item, amount):
        data = stored(item)
        data.main_item.base_item.num = amount
        query(f"""INSERT INTO of_native_econ_items(uid,instance,item_key,payload)
                  VALUES({uid},false,{item},decode('{data.SerializeToString().hex()}','hex'))
                  ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload""")

    def age(kind, key, seconds):
        query(f"""INSERT INTO of_native_recovery VALUES({uid},'{kind}','{key}',(floor(extract(epoch FROM now()))::bigint-{seconds})::text)
                  ON CONFLICT(uid,kind,key) DO UPDATE SET value=excluded.value""")

    def amount(item):
        return stored(item).main_item.base_item.num

    assert rpc(sock,"PlayerVitality").items[0].main_item.base_item.num == 150
    assert rpc(sock,"PlayerVitalityBuy").status == 1360
    assert rpc(sock,"PlayerEnergyInfo").energy_item.main_item.base_item.num == 800
    assert rpc(sock,"PlayerEnergyBuy").status == 2
    assert rpc(sock,"BuyGameCoin").status == 3
    assert rpc(sock,"BuyGameCoin",buy_count=1).status == 2
    hold(10,15)
    age("recovery_clock","vitality",1205)
    assert rpc(sock,"PlayerVitality").items[0].main_item.base_item.num == 17
    before = amount(102)
    paid = rpc(sock,"PlayerVitalityBuy",packet=7711)
    assert (paid.status,paid.vitality_buy_num,paid.items[0].main_item.base_item.num)==(1,1,77)
    assert rpc(sock,"PlayerVitalityBuy",packet=7711)==paid
    assert amount(102)==before-50
    hold(11,100)
    energy=rpc(sock,"PlayerEnergyBuy",packet=7712)
    assert (energy.status,energy.energy_buy_num,energy.items[0].main_item.base_item.num)==(1,1,300)
    assert rpc(sock,"PlayerEnergyBuy",packet=7712)==energy
    assert amount(102)==before-80
    hold(117,1)
    age("pc_daily_wallet","last_coin",21605)
    coins=rpc(sock,"BuyGameCoin",packet=7713,buy_count=100)
    assert coins.status==1 and [x.main_item.base_item.num for x in coins.item_details]==[before-95,6],coins
    assert rpc(sock,"BuyGameCoin",packet=7713,buy_count=100)==coins
    assert amount(102)==before-95 and amount(117)==6
    query(f"UPDATE of_native_recovery SET value=split_part(value,'/',1)||'/6' WHERE uid={uid} AND kind='recovery_buy'")
    assert rpc(sock,"PlayerVitalityBuy").status==1361
    assert rpc(sock,"PlayerEnergyBuy").status==865
    query(f"UPDATE of_native_recovery SET value='2000-01-01/6' WHERE uid={uid} AND kind='recovery_buy'")
    assert rpc(sock,"PlayerEnergyInfo").energy_buy_num==0
    hold(102,0)
    assert rpc(sock,"PlayerEnergyBuy").status==13
    assert amount(11)==300 and rpc(sock,"PlayerEnergyInfo").energy_buy_num==0
    potion=pb.ItemDetail()
    potion.main_item.item_id=180
    potion.main_item.item_tag=pb.EBagItemTag_Vitality
    potion.main_item.base_item.item_id=180
    potion.main_item.base_item.num=3
    query(f"""INSERT INTO of_native_econ_items(uid,instance,item_key,payload)
              VALUES({uid},false,180,decode('{potion.SerializeToString().hex()}','hex'))
              ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload""")
    drank=rpc(sock,"ItemUse",packet=7714,item_id=180,num=3)
    assert drank.status==1 and drank.items[0].main_item.base_item.num==90,drank
    assert rpc(sock,"ItemUse",packet=7714,item_id=180,num=3)==drank
    assert amount(10)==167 and amount(180)==0

def check_posters(rpc,sock,uid,query,pb):
    for instance in (49001,49002,49003):
        p=pb.ItemDetail()
        p.main_item.item_id=10010
        p.main_item.item_tag=5
        obj=p.main_item.poster
        obj.poster_id,obj.instance_id,obj.star=10010,instance,1
        query(f"INSERT INTO of_native_econ_items(uid,instance,item_key,payload) VALUES({uid},true,{instance},decode('{p.SerializeToString().hex()}','hex'))")
    query(f"INSERT INTO of_native_econ_owned VALUES({uid},10010) ON CONFLICT DO NOTHING")
    assert rpc(sock,"PosterStarUp",poster_instance_id=49001,cost_poster_instance_id=[49002,49002]).status==3
    upgraded=rpc(sock,"PosterStarUp",packet=7730,poster_instance_id=49001,cost_poster_instance_id=[49002,49003])
    assert upgraded.status==1 and upgraded.star==3 and list(upgraded.cost_poster_instance_id)==[49002,49003],upgraded
    assert rpc(sock,"PosterStarUp",packet=7730,poster_instance_id=49001,cost_poster_instance_id=[49002,49003])==upgraded
    assert query(f"SELECT count(*) FROM of_native_econ_inventory WHERE uid={uid} AND instance AND item_key IN(49002,49003)")==["0"]
    assert any(x.poster_illustration_id==10010 and x.status==pb.NotReward for x in rpc(sock,"PosterIllustrationList").poster_illustrations)
    claim=rpc(sock,"PosterIllustrationReward",packet=7731,poster_illustration_id=10010)
    assert claim.status==1 and claim.items[0].main_item.base_item.num==15,claim
    assert rpc(sock,"PosterIllustrationReward",packet=7731,poster_illustration_id=10010).status==382
    assert any(x.poster_illustration_id==10010 and x.status==pb.Reward for x in rpc(sock,"PosterIllustrationList").poster_illustrations)

def check_archive_quota(rpc,sock,uid,query):
    existing=int(query(f"SELECT count(*) FROM of_native_archive WHERE uid={uid}")[0])
    query(f"""INSERT INTO of_native_archive(uid,key,value)
              SELECT {uid},convert_to('quota-'||n,'UTF8'),''::bytea FROM generate_series(1,{1024-existing}) n""")
    assert rpc(sock,"SetArchiveInfo",key="extra.display",value="no room").status==2
    put=rpc(sock,"SetArchiveInfo",packet=7720,key="ui.density",value="after-full")
    assert put.status==1
    assert rpc(sock,"SetArchiveInfo",packet=7720,key="ui.density",value="after-full")==put
    assert rpc(sock,"GetArchiveInfo",key="ui.density").value=="after-full"
    assert query(f"SELECT count(*) FROM of_native_archive WHERE uid={uid}")==["1024"]


def check_prayer(rpc,sock,uid,query,pb,resources):
    import json
    import random
    def stock(item,num=None):
        raw=query(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory WHERE uid={uid} AND NOT instance AND item_key={item}")[0]
        detail=pb.ItemDetail.FromString(bytes.fromhex(raw))
        if num is None:
            return detail.main_item.base_item.num
        detail.main_item.base_item.num=num
        query(f"""INSERT INTO of_native_econ_items(uid,instance,item_key,payload) VALUES({uid},false,{item},decode('{detail.SerializeToString().hex()}','hex'))
                  ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload""")
    query(f"INSERT INTO of_native_prayer(uid) VALUES({uid}) ON CONFLICT DO NOTHING")
    stock(124,310)
    stock(125,55)
    paid=rpc(sock,"DailyTaskExchange",packet=7740)
    assert (paid.status,paid.today_converted,paid.exchange_times_left)==(1,4,3),paid
    assert paid.rewards[0].main_item.base_item.num==1
    assert rpc(sock,"DailyTaskExchange",packet=7740)==paid
    assert (stock(124),stock(125))==(70,56)
    all_=rpc(sock,"DailyTaskExchange",packet=7741,exchange_all=True)
    assert (all_.today_converted,all_.exchange_times_left,all_.rewards[0].main_item.base_item.num)==(4,0,3)
    assert rpc(sock,"DailyTaskExchange").status==1701
    assert (stock(124),stock(125))==(70,59)
    state=query(f"SELECT day||'/'||array_to_string(selected,',') FROM of_native_prayer WHERE uid={uid}")[0]
    day,ids=state.split("/")
    ids=list(map(int,ids.split(",")))
    raw=json.loads((resources/"data/Quest.json").read_bytes())
    groups={g["i_d"]:g for g in raw["condition_set_group"]["datas"]}
    candidates=[q["i_d"] for q in raw["quest"]["datas"] if q.get("new_type")==7 and q.get("reward")==2000600 and
                len([cid for phase in groups[q["condition_set_group_i_d"]]["quest_condition_set"] for cid in phase["achieve_condition_i_d"]])==1]
    excluded={522007,523011,523012,523013,523014,523015,523018}
    assert ids==random.Random(f"OF_SF/prayer/{uid}/{day}").sample(sorted(set(candidates)-excluded),4)
    assert rpc(sock,"ClaimQuestReward",quest_type=7,quest_id=ids[0]).status==1450
    def completed(n):
        raw=query(f"SELECT encode(payload,'hex') FROM of_native_prayer_quests WHERE uid={uid} AND quest={n}")[0]
        q=pb.Quest.FromString(bytes.fromhex(raw))
        q.status=2
        q.conditions[0].status=2
        query(f"UPDATE of_native_prayer_quests SET payload=decode('{q.SerializeToString().hex()}','hex') WHERE uid={uid} AND quest={n}")
    completed(ids[0])
    won=rpc(sock,"ClaimQuestReward",quest_type=7,quest_id=ids[0])
    assert won.status==1 and won.items and won.quest.complete_count==1,won
    assert rpc(sock,"ClaimQuestReward",quest_type=7,quest_id=ids[0]).status==207
    completed(ids[1])
    query(f"UPDATE of_native_prayer SET day='2000-01-01' WHERE uid={uid}")
    rpc(sock,"DailyTaskExchange")
    boxes=rpc(sock,"GetMails").mails
    missed=[m for m in boxes if m.model_id==20 and m.title=="祈愿任务奖励"]
    assert len(missed)==1 and missed[0].items
