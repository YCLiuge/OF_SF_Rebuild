"""Play the entire prologue through real Rust TCP, with process restarts."""
from argparse import ArgumentParser
from contextlib import closing, contextmanager, ExitStack
import json
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory, TemporaryFile
from time import monotonic, sleep, time
from urllib.parse import urlsplit, urlunsplit
from uuid import uuid4

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from archive_retirement import ROOT, connection
from archive_roundtrip import test_ports
from of_rebuild import load_legacy


def prologue_mechanisms(resources):
    """Derive wire IDs from conditions, not the resource-group IDs swapped in story 4."""
    def data(name):
        return json.loads((resources / "data" / (name + ".json")).read_bytes())

    story = data("Story")
    chapter = next(row for row in story["story_chapter"]["datas"] if row["i_d"] == 10000)
    heads = {row["quest_i_d"] for row in story["story"]["datas"] if row["i_d"] in chapter["story_list"]}
    quests = data("Quest")
    groups = {row["condition_set_group_i_d"] for row in quests["quest"]["datas"]
              if row.get("quest_group") in heads}
    conditions = {key for group in quests["condition_set_group"]["datas"] if group["i_d"] in groups
                  for option in group["quest_condition_set"] for key in option["achieve_condition_i_d"]}
    return {goal["param"][0] for goal in data("Achieve")["achieve"]["datas"]
            if goal.get("i_d") in conditions and goal.get("new_achieve_condition") == 40}


def run(args):
    load_legacy(args.legacy)
    sys.path.insert(0, str(args.legacy / "tests"))
    from test_game_realm import pb, MsgId, encode, receive, login, join, next_msg
    from test_observed_initialization import initialize

    game, http = test_ports()
    base = os.environ["OFSF_DATABASE_URL"]
    database = "native_story_" + uuid4().hex
    dsn = urlunsplit(urlsplit(base)._replace(path="/" + database))
    env = dict(os.environ, OFSF_DATABASE_URL=dsn, OF_ACCOUNT_REGISTRATION="open", OFSF_REQUIRE_ACCOUNT_CHALLENGE="0")
    user = {"username": "story-test", "password": secrets.token_urlsafe(24)}
    visitor = {"username":"name-check","nickname":"Taken","password":secrets.token_urlsafe(20)}
    login_items = {}
    login_capacities = []
    expected_mechanisms = prologue_mechanisms(args.legacy / "resources")
    advanced_mechanisms = set()

    def post(action, payload):
        with closing(http_client()) as c:
            c.request("POST", "/local/v1/accounts/" + action, json.dumps(payload), {"Content-Type": "application/json"})
            reply = c.getresponse()
            assert reply.status in (200, 201), (action, reply.status)
            return json.load(reply)

    def http_client():
        from http.client import HTTPConnection
        return HTTPConnection("127.0.0.1", http, timeout=20)

    @contextmanager
    def restart(binary, new=False, version="5000-01-01-00-00-00"):
        with TemporaryFile() as log:
            host = subprocess.Popen([str(binary), "--game", f"127.0.0.1:{game}", "--http", f"127.0.0.1:{http}",
                                     "--resources", str(args.legacy / "resources")], env=env, stdout=log, stderr=subprocess.STDOUT)
            try:
                end = monotonic() + 50
                while monotonic() < end and host.poll() is None:
                    try:
                        with closing(http_client()) as c:
                            c.request("GET", "/healthz")
                            if c.getresponse().status == 200:
                                break
                    except OSError:
                        sleep(.1)
                else:
                    log.seek(0)
                    raise AssertionError(log.read()[-1000:].decode(errors="replace"))
                auth = post("register" if new else "login", user)
                ticket = post("launch", {"slot": auth["slot"], "ticket": auth["ticket"]})["ticket"]
                c, _, uid = login(game, ticket, reconnect=True, resource_version=version)
                with closing(c):
                    if new:
                        assert request(c,"ChangeNickName",701,nick_name="\u200b",birthday="")[0].status == 3
                        assert request(c,"ChangeNickName",702,nick_name="景",birthday="1900-2-29")[0].status == 3
                        post("register", visitor)
                        assert request(c,"ChangeNickName",703,nick_name="ＴＡＫＥＮ")[0].status == 9
                        assert request(c,"ChangeNickName",704,nick_name="测试角色",birthday="2000-2-29")[0].nick_name == "测试角色"
                    c.sendall(encode(MsgId.PlayerMainDataReq,b"",3))
                    frames=[]
                    tracker=[]
                    login_items.clear()
                    login_capacities.clear()
                    for _ in range(256):
                        h,body=receive(c)
                        frames.append(h.msg_id)
                        if h.msg_id == MsgId.PackNotice:
                            pack = pb.PackNotice.FromString(body)
                            if pack.is_clear_temp_pack:
                                login_capacities.append(pack.temp_pack_max_size)
                            if not pack.is_clear_temp_pack:
                                for detail in pack.items:
                                    item = detail.main_item
                                    if item.WhichOneof("item") == "base_item":
                                        login_items[item.item_id] = item.base_item.num
                        if h.msg_id==1720:
                            tracker.append((len(frames)-1,[a.achieve_id for a in pb.AchieveNotice.FromString(body).achieves]))
                        if h.msg_id==1006: main=pb.PlayerMainDataRsp.FromString(body)
                        if h.msg_id==1016: scene=pb.SceneDataNotice.FromString(body)
                        if h.msg_id==4538:
                            assert h.packet_id==3 and pb.PetWarehouseLimitNotice.FromString(body).warehouse_limit>0
                        if h.msg_id==1208 and pb.ServerSceneSyncDataNotice.FromString(body).data[0].server_data[0].action_type==20: break
                    assert frames[0]==1006 and frames[-1]==1208
                    assert frames[-2:]==[1208,1208] and (1128 in frames)==new
                    # Each enabled regular, invite or recall activity publishes its
                    # tracker immediately before its own notice during refresh.
                    activity=(MsgId.ActivityRegularDataNotice,MsgId.ActivityInviteNotice,MsgId.ActivityRecallNotice,MsgId.ActivityQuestDataNotice)
                    ordered=[k for i,k in enumerate(frames) if k in (2584,1016,2010,1720,1940,4538)
                             and not (k==1720 and frames[i+1] in activity and i<frames.index(2584))]
                    assert ordered==[2584,1016,2010,1720,1940,4538], (frames,tracker)
                    assert main.player_name==scene.data.players[0].player_name=="测试角色" and main.birthday=="2000-02-29"
                    hidden={102003,102004,103001,202003,202004,302001,402001,403003,403004}
                    supplied={v.character_id for v in main.characters}
                    assert (hidden<=supplied) if version.startswith("5000") else supplied.isdisjoint(hidden)
                    assert 100000040 not in main.unlock_functions
                    yield c, uid, main, scene
            finally:
                host.terminate()
                host.wait(timeout=15)

    def request(c, kind, n, *, pack_notices=None, **kw):
        req = getattr(pb, kind + "Req")(**kw)
        c.sendall(encode(getattr(MsgId, kind + "Req"), req.SerializeToString(), n))
        notices = []
        for _ in range(256):
            head, body = receive(c)
            if head.msg_id == getattr(MsgId, kind + "Rsp") and head.packet_id == n:
                reply = getattr(pb, kind + "Rsp").FromString(body)
                if kind == "NpcTalk" and req.talk_type == 1 and reply.status == 1 and MsgId.QuestNotice in notices:
                    assert notices.count(MsgId.QuestNotice) == 1
                    advanced_mechanisms.add(req.id)
                return reply, notices
            if pack_notices is not None and head.msg_id == MsgId.PackNotice:
                pack_notices.append(pb.PackNotice.FromString(body))
            notices.append(head.msg_id)
        raise AssertionError(kind)

    def move(c, x, z, y=0):
        req = pb.PlayerSceneRecordReq()
        actor = req.data.char_recorder_data_lst.add(char_id=101001)
        actor.pos.x, actor.pos.z, actor.pos.y = x, z, y
        c.sendall(encode(MsgId.PlayerSceneRecordReq, req.SerializeToString(), 0))
        next_msg(c, MsgId.PlayerSceneSyncDataNotice, pb.PlayerSceneSyncDataNotice)

    def supply_chest(c, index, packet, *, cooldown=None):
        before = int(time())
        opened,_ = request(c,"TreasureBoxOpen",packet,treasure_box_index=index,loc_type=0,box_type=0)
        assert opened.status == 1
        if cooldown is not None:
            assert before + cooldown <= opened.next_refresh_time // 1000 <= int(time()) + cooldown
        return opened.next_refresh_time

    with TemporaryDirectory() as tmp, ExitStack() as cleanup:
        binary = Path(tmp) / args.server.name
        shutil.copyfile(args.server, binary)
        binary.chmod(0o755)
        admin = cleanup.enter_context(connection(base))
        admin("CREATE DATABASE " + database)
        cleanup.callback(admin, "DROP DATABASE " + database + " WITH (FORCE)")
        query = cleanup.enter_context(connection(dsn))
        def supply(role,amounts):
            templates=json.loads((args.legacy/"resources/data/Item.json").read_bytes())["item"]["datas"]
            for d in templates:
                item=d.get("i_d")
                if item not in amounts:
                    continue
                raw=pb.ItemDetail(extra_quality=d.get("quality",0))
                raw.main_item.item_id=raw.main_item.base_item.item_id=item
                raw.main_item.item_tag=d.get("new_bag_item_tag",0)
                raw.main_item.base_item.num=amounts[item]
                blob=raw.SerializeToString().hex()
                query(f"INSERT INTO of_native_econ_items VALUES({role},false,{item},decode('{blob}','hex')) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload")
        def quantity(role, item):
            rows = query(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory WHERE uid={role} AND NOT instance AND item_key={item}")
            return pb.ItemDetail.FromString(bytes.fromhex(rows[0])).main_item.base_item.num if rows else 0
        story = {"quest_type": 1, "quest_id": 1000001}
        with restart(binary, new=True) as (c, uid, _, scene):
            assert scene.data.scene_id == 100
            def newcomer(n,param,tier=False,aid=1001):
                return request(c,"ActivityQuestReward",n,activity_id=aid,param=param,is_progress=tier)
            assert newcomer(810,1,aid=999)[0].status==2
            assert newcomer(811,1,True)[0].status==13
            assert newcomer(812,7)[0].status==2
            assert newcomer(813,80100107)[0].status==2
            assert newcomer(814,80100999)[0].status==3
            # Give this disposable role the original day-one condition counts.
            defs=json.loads((args.legacy/"resources/data/Achieve.json").read_bytes())["achieve"]["datas"]
            values=[(d["i_d"],d["count_param"]) for d in defs if 80100101<=d.get("i_d",0)<=80100110]
            assert len(values)==10
            tuples=",".join(f"({uid},{k},{v})" for k,v in values)
            query(f"INSERT INTO of_native_econ_achievements VALUES {tuples} ON CONFLICT(uid,achievement) DO UPDATE SET count=excluded.count")
            prize,signals=newcomer(815,80100107)
            assert prize.status==1 and [i.main_item.item_id for i in prize.rewards]==[1010,6001]
            assert 1400 in signals and 1990 in signals
            assert newcomer(815,80100107)==(prize,[])
            assert newcomer(816,80100107)[0].status==207
            day,_=newcomer(817,1)
            assert day.status==1 and day.param==1 and newcomer(818,1)[0].status==207
            tier,_=newcomer(819,1,True)
            assert tier.status==1 and tier.is_progress and tier.reward_id==2 and tier.rewards[0].main_item.item_id==110
            assert newcomer(820,1,True)[0].status==207
            assert request(c,"ManualFlagUnlock",821,flag_id=15101)[0].status==1460
            assert request(c,"ManualFlagReward",822,flag_id=15101)[0].status==1460
            assert request(c,"UnlockWorldLevel",706,world_level=1)[0].status==pb.StatusCode_WORLD_LEVEL_ACHIEVE_NOT_FINISH
            credential=post("login",visitor)
            ticket=post("launch",{"slot":credential["slot"],"ticket":credential["ticket"]})["ticket"]
            other,visitor_id,posters=initialize(game,ticket)
            with closing(other):
                assert not posters.poster_illustrations and visitor_id!=uid
                assert request(c,"WishListByFriendId",709,player_id=visitor_id)[0].status==pb.StatusCode_FRIEND_NOT_EXIST
            first, _ = request(c,"GetCollectItemIds",710)
            second, delivered = request(c,"GetCollectItemIds",711)
            assert first.status==1 and list(first.item_ids)==sorted(set(first.item_ids)) and first==second
            assert 102003 in first.item_ids and 1400 in delivered
            assert 1400 not in request(c,"GetCollectItemIds",712)[1]
            assert request(c, "AcceptQuest", 5, **story)[0].status == 3
            assert request(c, "AreaUnlock", 6, area_id=101)[0].area.area_state == 1
            assert request(c, "Tutorial", 7, tutorial_id=1)[0].status == 1
            for number, item in enumerate((10800001, 10800002), start=1):
                found = request(c, "Collecting", 30 + number, item_id=item)[0]
                assert found.status == 1 and found.collections[0].level == number + 1
                assert request(c, "Collecting", 40 + number, item_id=item)[0].status == 1441
            for monster in (1206, 1206, 1022):
                dead = request(c, "MonsterDead", 50, monster_id=monster, monster_index=0)[0]
                assert dead.status == 1 and not dead.HasField("drop_item")
            assert request(c, "MonsterDead", 51, monster_id=1206, monster_index=1)[0].status == 3
            def chest(idx, kind, expected):
                common = dict(loc_type=0, box_type=kind)
                opened = request(c, "TreasureBoxOpen", 60, treasure_box_index=idx, **common)[0]
                assert opened.status == 1 and opened.items[0].main_item.base_item.num == expected
                taken = request(c, "TreasureBoxPickup", 61, box_index=idx, pick_index=-1, **common)[0]
                assert taken.status == 1 and taken.items[0].main_item.base_item.num == expected
                assert not request(c, "TreasureBoxPickup", 62, box_index=idx, pick_index=-1, **common)[0].items
            chest(0, 0, 10)
            chest(1, 0, 10)
            for reward_id, amount in ((1001, 100), (1002, 1000)):
                gift = request(c, "GamePlayReward", 55, reward_id=reward_id, num=1)[0]
                assert gift.status == 1 and gift.dynamic_treasure_box_info.box_id == reward_id + 2000
                retry = request(c, "GamePlayReward", 56, reward_id=reward_id, num=1)[0]
                assert retry == gift  # one unclaimed chest per template
                chest(gift.dynamic_treasure_box_info.index, 1, amount)
            assert request(c, "Tutorial", 8, tutorial_id=9)[0].status == 1
            assert request(c, "Tutorial", 9, tutorial_id=9)[0].status == 1
        with restart(binary,version="Modded-测试资源") as (c, same, main, scene):
            assert uid == same and scene.data.scene_id == 100 and any(a.area_id == 101 and a.area_state == 1 for a in scene.data.areas)
            assert {v.box_id for v in scene.data.treasure_boxes if not v.rewards} == {30001, 30002}
            assert set(next(g for g in scene.data.collections if g.type == 8).item_map) == {10800001, 10800002}
            assert any(q.quest_id == 100011 for q in main.quest_detail.quests)
            assert request(c, "ChangeSceneChannel", 11, scene_id=9999)[0].status == 1
            next_msg(c, MsgId.SceneDataNotice, pb.SceneDataNotice)
            for reward, expected in ((1001, pb.StatusCode_BAD_REQ), (1002, pb.StatusCode_BAD_REQ),
                                     (4000, pb.StatusCode_CFG_NOT_FOUND)):
                refused = request(c, "GamePlayReward", 70, reward_id=reward, num=1)[0]
                assert refused.status == expected and not refused.items
                assert not refused.HasField("dynamic_treasure_box_info")
            assert not request(c, "GamePlayReward", 12, reward_id=1003, num=1)[0].items
            assert request(c, "AcceptQuest", 13, **story)[0].quest.quest_id == 100011
            assert request(c, "NpcTalk", 14, id=11000111)[0].status == 3
            move(c, 1992, -2666)
            assert request(c, "NpcTalk", 15, id=11000111)[0].status == 1
            assert request(c, "NpcTalk", 16, id=11000121)[0].status == 3
            move(c, 2570, -2187)
            assert request(c, "NpcTalk", 17, id=11000121)[0].status == 1
            assert MsgId.PackNotice not in request(c, "NpcTalk", 18, id=11000121)[1]
            assert request(c, "ClaimQuestReward", 19, **story)[0].status == 3
        with restart(binary) as (c, _, main, scene):
            assert scene.data.scene_id == 9999
            known, pending = request(c,"GetCollectItemIds",713)
            assert known.status==1 and 1400 not in pending
            assert request(c,"PlayerPing",714,client_time_ms=123)[0].client_time_ms==123
            _, ready=request(c,"GetCollectItemIds",715)
            assert ready[0]==1600 and 1400 in ready
            assert 1400 not in request(c,"GetCollectItemIds",716)[1]
            assert {q.quest_id: q.status for q in main.quest_detail.quests if q.quest_id in (100011,100012,100013)} == {100011:3,100012:3,100013:1}
            draw, events = request(c, "Gacha", 20, gacha_id=2000, is_single=True)
            assert draw.status == 1 and draw.items[0].main_item.character.character_id == 102001
            assert events.index(MsgId.PackNotice) < events.index(MsgId.QuestNotice)
            duplicate, events = request(c, "Gacha", 20, gacha_id=2000, is_single=True)
            assert duplicate == draw and MsgId.PackNotice not in events
            reward, _ = request(c, "ClaimQuestReward", 21, **story)
            assert reward.status == 1 and reward.quest.quest_id == 100013 and reward.items
        with restart(binary) as (c, _, main, _):
            assert any(1000001 in ch.rewarded_story_ids for ch in main.quest_detail.chapters)
            assert request(c, "ClaimQuestReward", 22, **story)[0].status == 207
            assert request(c, "GachaRecord", 23, gacha_id=2000, page=1)[0].records[0].item_id == 102001
            chapter_two={"quest_type":1,"quest_id":1000002}
            assert request(c,"AcceptQuest",730,**chapter_two)[0].quest.quest_id==100021
            assert request(c,"ClaimQuestReward",731,**chapter_two)[0].status==3
            def mechanism(n,which):
                return request(c,"NpcTalk",n,id=which,talk_type=1)[0].status
            assert mechanism(732,1000211)==3
            move(c,1793,-1787)
            assert mechanism(733,1000211)==1
            assert request(c,"AcceptQuest",734,**chapter_two)[0].quest.quest_id==100022
            assert request(c,"ChangeSceneChannel",735,scene_id=1)[0].status==1
            next_msg(c, MsgId.SceneDataNotice, pb.SceneDataNotice)
            first_chest = supply_chest(c,12,896,cooldown=14400)
            assert mechanism(736,1000221)==1
            assert request(c,"ManualFlagUnlock",823,flag_id=15101)[0].flag.flag_id==15101
            assert any(f.flag_id==15101 and f.status==0 for f in request(c,"ManualList",824)[0].flags)
            manual,_=request(c,"ManualFlagReward",825,flag_id=15101)
            assert manual.status==1 and manual.flag.status==1 and manual.items
            assert request(c,"ManualFlagReward",826,flag_id=15101)[0].status==1462
            opened=request(c,"AreaUnlock",737,area_id=1001)[0]
            assert opened.status==1 and {b.item_id:b.num for b in opened.area.items}=={1:300,102:10,101:1000},opened
            assert not request(c,"AreaUnlock",738,area_id=1001)[0].area.items
            move(c,-4218,3442)
            assert mechanism(739,1000241)==1
            move(c,-3215,1483)
            assert mechanism(740,1000251)==1
            assert request(c,"ChangeSceneChannel",741,scene_id=9999)[0].status==1
            next_msg(c,MsgId.SceneDataNotice,pb.SceneDataNotice)
            won=request(c,"ClaimQuestReward",742,**chapter_two)[0]
            assert won.status==1 and won.quest.quest_id==100026 and won.items,won
            assert {i.main_item.item_id:i.main_item.base_item.num for i in won.items}=={1:300,101:325,102:50,190:5}
            assert request(c,"ClaimQuestReward",743,**chapter_two)[0].status==207
            chapter_three=dict(quest_id=1000003,quest_type=1)
            assert request(c,"AcceptQuest",750,**chapter_three)[0].quest.quest_id==100031
            assert request(c,"NpcTalk",751,id=11000311)[0].status==3
            move(c,-2538,-2614,278)
            talk, notices=request(c,"NpcTalk",752,id=11000311)
            assert talk.status==1 and notices.count(1718)==1,(talk,notices)
            assert request(c,"AcceptQuest",753,**chapter_three)[0].quest.quest_id==100033
            pages=request(c,"AbilityBadgeList",754)[0].ability_badge_pages
            assert len(pages)==8 and all(page.active_box_ids and not page.is_reward for page in pages)
            assert not request(c,"AbilityBadgePageBoxActive",755,page=1,box_id=31)[0].items
            page_reward=request(c,"AbilityBadgePageReward",756,page=1)[0]
            assert page_reward.status==1 and [(i.main_item.item_id,i.main_item.base_item.num) for i in page_reward.items]==[(110,10)]
            assert request(c,"AbilityBadgePageReward",757,page=1)[0].status==1393
            assert request(c,"AbilityBadgeAchieveReward",758,achieve_ids=[0])[0].status==12
            assert request(c,"PlayerAbilityLevelUp",759,ability_id=1010)[0].status==1340
            supply(uid,{102000001:1,103:60,100000008:1,301:1})
            for lvl in range(1,4):
                seq=835+lvl
                packets = []
                upgraded,updates=request(c,"PlayerAbilityLevelUp",seq,ability_id=1010,pack_notices=packets)
                assert upgraded.status==1 and upgraded.ability.level==lvl and 1400 in updates
                amounts={i.main_item.item_id:i.main_item.base_item.num for i in upgraded.items}
                assert amounts == {103:60-sum((10,20,30)[:lvl]),110001010+lvl:1}
                assert [{i.main_item.item_id:i.main_item.base_item.num for i in p.items} for p in packets] == [amounts]
                assert all(quantity(uid, item) == 1 for item in range(110001011,110001011+lvl))
                assert request(c,"PlayerAbilityLevelUp",seq,ability_id=1010)==(upgraded,[])
            assert request(c,"PlayerAbilityLevelUp",839,ability_id=1010)[0].status==1341
            # Legacy pages may have retained permanent items while losing their
            # activation records. A mixed reward must still deliver its tool.
            base_capacity = request(c,"TempPackSort",899)[0].temp_pack.max_size
            query(f"INSERT INTO of_native_badge_pages VALUES({uid},2,ARRAY[1,31,34]::bigint[]),"
                  f"({uid},3,'{{}}'::bigint[]),({uid},4,'{{}}'::bigint[]) "
                  "ON CONFLICT(uid,page) DO UPDATE SET nodes=excluded.nodes")
            supply(uid, {302:3, 303:4, 304:5, 110020701:2, 120030011:0, 120030012:0,
                         120040005:0, 120040007:0})
            def activate(seq, page, box):
                return request(c, "AbilityBadgePageBoxActive", seq, page=page, box_id=box)[0]
            assert activate(920, 2, 38).status == 1
            assert quantity(uid, 302) == 1 and quantity(uid, 110020701) == 2
            assert request(c,"TempPackSort",921)[0].temp_pack.max_size == base_capacity
            mixed = activate(922, 2, 4)
            assert mixed.status == 1 and [i.main_item.item_id for i in mixed.items] == [1001001]
            assert quantity(uid, 302) == 0 and quantity(uid, 100000014) == 1
            assert not activate(923, 2, 4).items

            # Earn the live tree manuals through their own prerequisites. Neither
            # an unrelated page nor an unearned manual can unlock the ability.
            for seq, page, box, ability in [(924, 3, 35, 30120), (926, 4, 14, 40070)]:
                assert activate(seq, page, box).status == 1392
                assert request(c, "PlayerAbilityLevelUp", seq+1, ability_id=ability)[0].status == 1340
            assert activate(928, 3, 31).status == 1 and quantity(uid, 100001005) == 1
            for seq, page, before, box, manual, ability in [
                (930, 3, 34, 35, 120030012, 30120),
                (934, 4, 11, 14, 120040007, 40070),
            ]:
                assert activate(seq, page, before).status == 1
                unlocked = activate(seq+1, page, box)
                assert unlocked.status == 1 and [i.main_item.item_id for i in unlocked.items] == [manual]
                listed, notices = request(c, "PlayerAbilityList", seq+2)
                assert 1616 in notices and {a.ability_id:a.level for a in listed.ability_list}[ability] == 0
                assert not activate(seq+3, page, box).items
                assert quantity(uid, 300+page) == 0 and quantity(uid, manual) == 1

            supply(uid,{102000002:1,102000003:1,102000004:1,103:150})
            # Movement is evaluated by the client from the effect item. Ensure
            # its scene-limited sprint bonus stays distinct from the global one.
            movement = {30110:(110031101, 106, [1,3]), 30120:(110031201, 106, []),
                        40070:(110040701, 102, [])}
            effect_rows = json.loads((args.legacy/"resources/data/PlayerAbility.json").read_bytes())
            effects = {row.get("i_d"):row for row in effect_rows["player_ability"]["datas"]}
            upgrades = (1020,1020,1030,1030,1040,1040,1040,30110,30120,30120,40040,40040,40070,40070)
            for seq,ability in enumerate(upgrades,940):
                packets = []
                response,_ = request(c,"PlayerAbilityLevelUp",seq,ability_id=ability,pack_notices=packets)
                assert response.status == 1
                level = response.ability.level
                if ability == 1040:
                    assert any(p.temp_pack_max_size == base_capacity + level for p in packets)
                    assert request(c,"TempPackSort",960+level)[0].temp_pack.max_size == base_capacity + level
                if ability in movement:
                    first, kind, scenes = movement[ability]
                    effect = first + level - 1
                    assert effects[effect]["new_unlock_ability_type"] == kind
                    assert effects[effect].get("scene_i_ds", []) == scenes
                    assert any(d.main_item.item_id == effect and d.main_item.base_item.num == 1
                               for notice in packets for d in notice.items)
            assert quantity(uid, 103) == 8
            for item in (110031101,110031201,110031202,110040401,110040402,110040701,110040702):
                assert quantity(uid,item) == 1
            # A migrated partial tree must respect adjacency, grant its first
            # unlocked node once, and survive a subsequent native restart.
            supply(uid, {101000000:0})
            query(f"INSERT INTO of_native_badge_pages VALUES({uid},1,'{{}}'::bigint[]) ON CONFLICT(uid,page) DO UPDATE SET nodes=excluded.nodes")
            assert not request(c,"AbilityBadgeList",840,scene_id=1)[0].ability_badge_pages[0].active_box_ids
            node,_=request(c,"AbilityBadgePageBoxActive",841,page=1,box_id=31)
            assert node.status==1 and [i.main_item.item_id for i in node.items]==[101000000]
            assert not request(c,"AbilityBadgePageBoxActive",842,page=1,box_id=31)[0].items
            assert mechanism(760,1000341)==3
            assert request(c,"ChangeSceneChannel",761,scene_id=1)[0].status==1
            next_msg(c,MsgId.SceneDataNotice,pb.SceneDataNotice)
            assert supply_chest(c,12,910) == first_chest
            second_chest = supply_chest(c,13,911,cooldown=12960)
            assert request(c,"AcceptQuest",762,**chapter_three)[0].quest.quest_id==100034
            assert mechanism(763,1000351)==3
            assert request(c,"NpcTalk",764,id=1000341,talk_type=0)[0].status==3
            # The client's physics event can precede its movement packet at the landing point.
            move(c,-517,3179)
            jump, notices = request(c,"NpcTalk",765,id=1000341,talk_type=1)
            assert jump.status==1 and notices.count(MsgId.QuestNotice)==1, (jump, notices)
            move(c,-517,3179,911)
            fifth = request(c,"AcceptQuest",770,**chapter_three)[0].quest
            assert fifth.quest_id==100035 and fifth.status==1
            assert request(c,"NpcTalk",765,id=1000341,talk_type=1)==(jump,[])
            again, notices = request(c,"NpcTalk",769,id=1000341,talk_type=1)
            assert again.status==1 and MsgId.QuestNotice not in notices
            assert request(c,"AcceptQuest",771,**chapter_three)[0].quest==fifth
            assert request(c,"ClaimQuestReward",772,**chapter_three)[0].status==3
            assert mechanism(766,1000351)==1
            third_reward = request(c,"ClaimQuestReward",767,**chapter_three)[0]
            assert third_reward.status==1 and third_reward.quest.quest_id==100035 and third_reward.items

            chapter_four = dict(quest_id=1000004, quest_type=1)
            assert request(c, "AcceptQuest", 850, **chapter_four)[0].quest.quest_id == 100041
            assert mechanism(851, 1000421) == 3
            assert mechanism(852, 1000411) == 1
            assert request(c, "AcceptQuest", 853, **chapter_four)[0].quest.quest_id == 100042
            assert request(c, "ChangeSceneChannel", 854, scene_id=9999)[0].status == 1
            next_msg(c, MsgId.SceneDataNotice, pb.SceneDataNotice)
            assert mechanism(855, 1000421) == 3
            assert request(c, "ChangeSceneChannel", 856, scene_id=1)[0].status == 1
            next_msg(c, MsgId.SceneDataNotice, pb.SceneDataNotice)
            assert request(c, "NpcTalk", 857, id=1000421, talk_type=0)[0].status == 3

            # The movement batch still reflects the approach when the client
            # emits the arrival event. The next position arrives after it.
            move(c, -4570, 2910, 258)
            arrival, events = request(c, "NpcTalk", 858, id=1000421, talk_type=1)
            assert arrival.status == 1 and events.count(MsgId.QuestNotice) == 1, (arrival, events)
            move(c, -4390, 3049, 268)
            assert request(c, "AcceptQuest", 859, **chapter_four)[0].quest.quest_id == 100043
            assert request(c, "NpcTalk", 858, id=1000421, talk_type=1) == (arrival, [])
            repeat, events = request(c, "NpcTalk", 860, id=1000421, talk_type=1)
            assert repeat.status == 1 and MsgId.QuestNotice not in events
            assert mechanism(861, 1000431) == 3
            assert mechanism(862, 1000451) == 1
            assert mechanism(863, 1000431) == 3
            move(c, -4016, 573, -19)
            assert mechanism(864, 1000431) == 1
            assert mechanism(865, 1000441) == 3
            move(c, -2766, 201, -19)
            assert mechanism(866, 1000441) == 1
            fourth_reward = request(c, "ClaimQuestReward", 867, **chapter_four)[0]
            assert fourth_reward.status == 1 and fourth_reward.quest.quest_id == 100045 and fourth_reward.items
            assert request(c, "ClaimQuestReward", 868, **chapter_four)[0].status == 207

            def story_scene(n, scene_id):
                assert request(c, "ChangeSceneChannel", n, scene_id=scene_id)[0].status == 1
                return next_msg(c, MsgId.SceneDataNotice, pb.SceneDataNotice).data

            chapter_five = dict(quest_id=1000005, quest_type=1)
            assert request(c, "AcceptQuest", 869, **chapter_five)[0].quest.quest_id == 100051
            story_scene(870, 9999)
            move(c, -2538, -2614, 278)
            assert request(c, "NpcTalk", 871, id=11000511)[0].status == 1
            assert 11021 not in story_scene(872, 1).flag_ids
            branch = request(c, "AcceptQuest", 873, **chapter_five)[0].quest
            assert branch.quest_id == 100053 and branch.status == 1
            assert [goal.condition_id for goal in branch.conditions] == [11000531, 11000532]
            assert mechanism(874, 1000532) == 3
            # SceneBattle001 flag 11021 is neither a permanent scene marker
            # nor the gathering position. Check approach, exit and re-entry.
            assert request(c, "FlagBattleStateUpdate", 875, battle_id=110210, battle_state=pb.Start)[0].status == 3
            move(c, -3750, -4958, -39)
            assert list(next_msg(c, MsgId.FlagUnlockAddNotice, pb.FlagUnlockAddNotice).flag_ids) == [11021]
            move(c, -3650, -4958, -39)
            assert MsgId.FlagUnLockRemoveNotice not in request(c, "AcceptQuest", 1080, **chapter_five)[1]
            move(c, -3600, -4958, -39)
            assert list(next_msg(c, MsgId.FlagUnLockRemoveNotice, pb.FlagUnLockRemoveNotice).flag_ids) == [11021]
            move(c, -3750, -4958, -39)
            assert list(next_msg(c, MsgId.FlagUnlockAddNotice, pb.FlagUnlockAddNotice).flag_ids) == [11021]
            assert request(c, "FlagBattleStateUpdate", 876, battle_id=110210, battle_state=pb.Start)[0].status == 1
            assert request(c, "AcceptQuest", 1081, **chapter_five)[0].quest == branch
            win, events = request(c, "FlagBattleStateUpdate", 877, battle_id=110210, battle_state=pb.Finish)
            assert win.status == 1 and events.count(MsgId.QuestNotice) == events.count(MsgId.FlagUnLockRemoveNotice) == 1
            assert request(c, "FlagBattleStateUpdate", 877, battle_id=110210, battle_state=pb.Finish) == (win, [])
            assert request(c, "AcceptQuest", 879, **chapter_five)[0].quest.quest_id == 100054
            assert mechanism(1082, 1000541) == 3
            # A late second route doesn't advance the retreat or the reward.
            move(c, -1997, -3775, -18)
            repeat, events = request(c, "NpcTalk", 878, id=1000532, talk_type=1)
            assert repeat.status == 1 and MsgId.QuestNotice not in events
            assert request(c, "ClaimQuestReward", 1083, **chapter_five)[0].status == 3
            # The battle branch must also reach the retreat. Test a descending
            # sample above the platform, wrong map, wrong event type and replay.
            story_scene(1100, 9999)
            move(c, -4825, -7538, 955)
            assert mechanism(1101, 1000541) == 3
            story_scene(1102, 1)
            move(c, -4825, -7770, 1180)
            assert request(c, "NpcTalk", 1103, id=1000541, talk_type=0)[0].status == 3
            arrived, events = request(c, "NpcTalk", 1104, id=1000541, talk_type=1)
            assert arrived.status == 1 and events.count(MsgId.QuestNotice) == 1
            assert request(c, "NpcTalk", 1105, id=1000541, talk_type=1) == (arrived, [])
            assert request(c, "AcceptQuest", 1106, **chapter_five)[0].quest.quest_id == 100055
            assert request(c, "ClaimQuestReward", 1107, **chapter_five)[0].status == 3

        # Replay old journal shapes in the disposable DB before claiming anything.
        def seed_branch(*completed):
            old = pb.Quest.FromString(branch.SerializeToString())
            for goal in old.conditions:
                if goal.condition_id in completed:
                    goal.status, goal.progress = 3, 1
            raw = old.SerializeToString().hex()
            query(f"DELETE FROM of_native_journal_quests WHERE uid={uid} AND quest IN (100054,100055)")
            query(f"UPDATE of_native_journal_quests SET payload=decode('{raw}','hex') WHERE uid={uid} AND quest=100053")

        # First check a win present only in the authoritative battle ledger.
        seed_branch()
        with restart(binary) as (c, _, main, _):
            saved = {q.quest_id: q for q in main.quest_detail.quests}
            assert saved[100053].status == 3 and saved[100054].status == 1
            assert [g.progress for g in saved[100053].conditions] == [1, 0]
        query(f"DELETE FROM of_native_field_counters WHERE uid={uid} AND scene=1 AND kind='flag_wins' AND point=110210")
        for finished in [(11000531,), (11000532,), (11000531, 11000532)]:
            seed_branch(*finished)
            with restart(binary) as (c, _, main, _):
                saved = {q.quest_id: q for q in main.quest_detail.quests}
                assert saved[100053].status == 3 and saved[100053].complete_count == 1
                assert {g.condition_id for g in saved[100053].conditions if g.progress} == set(finished)
                assert saved[100054].status == 1 and 100055 not in saved
                assert request(c, "ClaimQuestReward", 1084, **chapter_five)[0].status == 3

        seed_branch()
        with restart(binary) as (c, _, main, scene):
            saved = {q.quest_id: q for q in main.quest_detail.quests}
            assert saved[100053] == branch and 100054 not in saved
            if scene.data.scene_id != 1:
                story_scene(1085, 1)
            move(c, -2297, -3775, -18)
            gather, events = request(c, "NpcTalk", 1086, id=1000532, talk_type=1)
            assert gather.status == 1 and events.count(MsgId.QuestNotice) == 1
            assert request(c, "NpcTalk", 1086, id=1000532, talk_type=1) == (gather, [])
            assert request(c, "AcceptQuest", 1087, **chapter_five)[0].quest.quest_id == 100054
            move(c, -4025, -4958, -39)
            blocked, events = request(c, "FlagBattleStateUpdate", 1091, battle_id=110210, battle_state=pb.Start)
            assert blocked.status == 3 and MsgId.FlagUnlockAddNotice not in events
            assert mechanism(1088, 1000541) == 3
            assert request(c, "ClaimQuestReward", 1089, **chapter_five)[0].status == 3
            # The client may detect the landing before the movement batch
            # catches up. Its last feet sample can be above or below the ledge.
            move(c, -4545, -7538, 0)
            approach, events = request(c, "NpcTalk", 880, id=1000541, talk_type=1)
            assert approach.status == 1 and events.count(MsgId.QuestNotice) == 1, (approach, events)
            move(c, -4825, -7538, 955)
            assert request(c, "NpcTalk", 1108, id=1000541, talk_type=1) == (approach, [])
            assert request(c, "AcceptQuest", 881, **chapter_five)[0].quest.quest_id == 100055
            story_scene(882, 9999)
            move(c, -2538, -2614, 278)
            assert request(c, "NpcTalk", 883, id=11000551)[0].status == 1
            reward, _ = request(c, "ClaimQuestReward", 884, **chapter_five)
            assert reward.status == 1 and reward.quest.quest_id == 100055
            assert {i.main_item.item_id: i.main_item.base_item.num for i in reward.items} == {
                1: 350, 102: 50, 101: 400, 190: 6, 100000024: 1, 104: 1}
            assert request(c, "ClaimQuestReward", 1090, **chapter_five)[0].status == 207

            chapter_six = dict(quest_id=1000006, quest_type=1)
            assert request(c, "AcceptQuest", 885, **chapter_six)[0].quest.quest_id == 100061
            move(c, -2801, -2291, 240)
            assert request(c, "NpcTalk", 886, id=11000611)[0].status == 1
            assert 11021 not in story_scene(887, 1).flag_ids
            assert request(c, "AcceptQuest", 888, **chapter_six)[0].quest.quest_id == 100063

            def drinks():
                rows = query(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory WHERE uid={uid} AND item_key=190 AND NOT instance")
                return pb.ItemDetail.FromString(bytes.fromhex(rows[0])).main_item.base_item.num if rows else 0

            supplies = drinks()
            move(c, 3750, -2115, 6)
            reach, events = request(c, "NpcTalk", 889, id=1000631, talk_type=1)
            assert reach.status == 1 and events.count(MsgId.QuestNotice) == 1, (reach, events)
            move(c, 4047, -2115, 6)
            assert drinks() == supplies + 10
            assert request(c, "NpcTalk", 889, id=1000631, talk_type=1) == (reach, [])
            repeat, events = request(c, "NpcTalk", 890, id=1000631, talk_type=1)
            assert repeat.status == 1 and MsgId.QuestNotice not in events and drinks() == supplies + 10
            assert request(c, "AcceptQuest", 891, **chapter_six)[0].quest.quest_id == 100064
            # Complete the remaining stories through their real transition
            # events. Only ingredients for the recipe are fixture inventory.
            def stage(n, story_id, expected):
                result, _ = request(c, "AcceptQuest", n, quest_type=1, quest_id=story_id)
                assert result.status == 1 and result.quest.quest_id == expected, (story_id, expected, result)
                return result.quest

            def claim(n, story_id):
                result, _ = request(c, "ClaimQuestReward", n, quest_type=1, quest_id=story_id)
                assert result.status == 1 and result.items, (story_id, result)
                assert request(c, "ClaimQuestReward", n + 1, quest_type=1, quest_id=story_id)[0].status == 207

            def talk(n, actor, x, z, y=0):
                move(c, x, z, y)
                assert request(c, "NpcTalk", n, id=actor)[0].status == 1, actor

            def arrive(n, trigger, x, z, y):
                move(c, x, z, y)
                reply, events = request(c, "NpcTalk", n, id=trigger, talk_type=1)
                assert reply.status == 1 and events.count(MsgId.QuestNotice) == 1, (trigger, reply, events)
                assert request(c, "NpcTalk", n + 1, id=trigger, talk_type=1) == (reply, [])

            for n, phase in enumerate((pb.Start, pb.Finish), 1110):
                assert request(c, "FlagBattleStateUpdate", n, battle_id=110300, battle_state=phase)[0].status == 1
            stage(1112, 1000006, 100065)
            story_scene(1113, 9999)
            talk(1114, 11000661, -2801, -2291, 240)
            claim(1115, 1000006)

            stage(1120, 1000007, 100071)
            talk(1121, 11000711, -2538, -2614, 278)
            story_scene(1122, 1)
            stage(1123, 1000007, 100073)
            # All three distinct triggers are required. Replays must not
            # advance the remaining conditions or grant the chapter early.
            for i, (trigger, x, z, y) in enumerate(((1000731, 4890, -7383, 702),
                                                    (1000732, 213, 7776, 549),
                                                    (1000733, -7386, 7312, 709))):
                n = 1124 + 3 * i
                arrive(n, trigger, x, z, y)
                current = stage(n + 2, 1000007, 100073 if i < 2 else 100074)
                if i < 2:
                    assert sum(g.progress for g in current.conditions) == i + 1
            shot, _ = request(c, "FlagBattleStateUpdate", 1133, battle_id=1002,
                              battle_state=pb.Start, mission_type=pb.EMissionType_ScenicSpot)
            assert shot.status == 1
            stage(1134, 1000007, 100075)
            assert mechanism(1135, 1000751) == 3
            arrive(1136, 1000751, -1002, -2998, 3780)
            claim(1138, 1000007)

            stage(1140, 1000008, 100081)
            story_scene(1141, 9999)
            talk(1142, 11000811, -2801, -2291, 240)
            talk(1143, 11000821, 1992, -2666)
            stage(1144, 1000008, 100083)
            arrive(1145, 1000831, 4589, 1166, -586)
            talk(1147, 11000841, 2570, -2187)
            talk(1148, 11000851, 140, 4044)
            stage(1149, 1000008, 100086)
            supply(uid, {6026: 1, 6027: 5, 6028: 3})
            # Recipe 6029 has 100% success, so this event is deterministic.
            cooked, _ = request(c, "CookingFood", 1150, food_id=6029)
            assert cooked.status == 1 and cooked.life_common_result.is_success, cooked
            talk(1151, 11000871, 140, 4044)
            talk(1152, 11000881, -2538, -2614, 278)
            stage(1153, 1000008, 100089)
            for i, marker in enumerate((1000891, 1000901, 1000981)):
                arrive(1154 + 2 * i, marker, 2954, 5203, -594)
            claim(1160, 1000008)
            assert advanced_mechanisms == expected_mechanisms, advanced_mechanisms ^ expected_mechanisms

            stage(1162, 1000009, 100091)
            talk(1163, 11000911, -2538, -2614, 278)
            story_scene(1164, 1)
            stage(1165, 1000009, 100093)
            points = json.loads((args.legacy / "resources/data/StoryMapPoints.json").read_bytes())
            for n, crystal in enumerate(points["1"]["3"], 1200):
                found, events = request(c, "Collecting", n, item_id=crystal)
                assert found.status == 1, (crystal, found)
                if MsgId.QuestNotice in events and request(
                        c, "AcceptQuest", n + 400, quest_type=1, quest_id=1000009)[0].quest.quest_id == 100094:
                    break
            stage(1901, 1000009, 100094)
            story_scene(1902, 9999)
            talk(1903, 11000941, -2538, -2614, 278)
            claim(1904, 1000009)
        # Old deployments drained previous tiers and could lose fixed node items.
        supply(uid,{110001011:0,110001012:0,110001021:2,110001030:0,110001041:0,110001042:0,
                    110031201:0,110040401:0,110040701:0,101000004:0,110010701:0,110020701:0})
        imported = pb.PlayerAbilityListRsp(status=1)
        imported.ability_list.add(ability_id=1020,level=3)
        snapshot = imported.SerializeToString().hex()
        query(f"INSERT INTO of_native_panel_state(uid,abilities,gallery,tiers,wishes) VALUES({uid},decode('{snapshot}','hex'),'','','')")
        repaired = {110001011:1,110001012:1,110001013:1,110001021:2,110001022:1,110001023:1,
                    110001024:0,110001030:1,110001031:1,110001032:0,110001041:1,110001042:1,110001043:1,
                    110031201:1,110031202:1,110031203:0,110040401:1,110040402:1,110040403:0,
                    110040701:1,110040702:1,110040703:0,
                    101000004:1,110010701:0,110020701:1}
        with restart(binary) as (c,_,main,_):
            assert {item:login_items.get(item,0) for item in repaired} == repaired
            assert {item:quantity(uid,item) for item in repaired} == repaired
            abilities = {a.ability_id:a.level for a in request(c,"PlayerAbilityList",770)[0].ability_list}
            assert {k:abilities[k] for k in (1010,1020,1030,1040,30120,40070)} == {
                1010:3,1020:3,1030:2,1040:3,30120:2,40070:2}
            # Three earned 1040 tiers, less the inactive first-page slot.
            assert login_capacities[0] == base_capacity + 3 - 1
            assert request(c,"TempPackSort",964)[0].temp_pack.max_size == login_capacities[0]
            assert any(set(range(1000001, 1000010)) <= set(ch.rewarded_story_ids) for ch in main.quest_detail.chapters)
            branch_done = next(q for q in main.quest_detail.quests if q.quest_id == 100053)
            assert branch_done.status == 3 and [g.progress for g in branch_done.conditions] == [0, 1]
            assert request(c, "ClaimQuestReward", 1092, **chapter_five)[0].status == 207
            done = {q.quest_id for q in main.quest_detail.quests if q.status == 3 and q.complete_count == 1}
            assert {100054, 100055, 100064, 100073, 100075, 100083, 100089, 100090, 100098, 100094} <= done
            assert request(c,"ClaimQuestReward",773,**chapter_three)[0].status==207
            assert any(f.flag_id==15101 and f.status==1 for f in request(c,"ManualList",827)[0].flags)
            assert request(c,"ActivityQuestReward",828,activity_id=1001,param=1,is_progress=True)[0].status==207
            page=request(c,"AbilityBadgeList",768,scene_id=1)[0].ability_badge_pages[0]
            assert page.is_reward and list(page.active_box_ids)==[31]
            assert {q.quest_id for q in main.quest_detail.quests if 100021<=q.quest_id<=100026 and q.status==3}==set(range(100021,100027))
            assert request(c,"ChangeSceneChannel",744,scene_id=1)[0].status==1
            snapshot=next_msg(c,MsgId.SceneDataNotice,pb.SceneDataNotice)
            assert any(a.area_id==1001 and a.area_state==1 for a in snapshot.data.areas)
            assert supply_chest(c,12,912) == first_chest
            assert supply_chest(c,13,913) == second_chest
            supply_chest(c,14,914,cooldown=12960)
        assert query(f"SELECT step||':'||awarded||':'||claimed FROM of_native_intro WHERE uid={uid}") == ["4:true:true"]
        assert query("SELECT count(*) FROM of_native_econ_recruit_log WHERE source_origin='tutorial'") == ["1"]
        legacy_step=pb.Quest(quest_id=101066,status=3,complete_count=1)
        legacy_step.conditions.add(status=3)
        payload=legacy_step.SerializeToString().hex()
        query(f"INSERT INTO of_native_journal_quests VALUES({uid},101066,decode('{payload}','hex')) ON CONFLICT(uid,quest) DO UPDATE SET payload=excluded.payload")
        supply(uid,{100000040:0})
        receipt=f"SELECT count(*) FROM of_native_goal_claims WHERE uid={uid} AND system='story_step_reward' AND key=101066"
        query(f"UPDATE of_native_players SET imported_quest_receipt=true,story_repair_due=true WHERE uid={uid}")
        with restart(binary):
            assert query(receipt)==["0"]
            assert {item:login_items.get(item,0) for item in repaired} == repaired
        query(f"UPDATE of_native_players SET imported_quest_receipt=false,story_repair_due=true WHERE uid={uid}")
        with restart(binary):
            assert query(receipt)==["1"]
        supply(uid,{100000040:0})
        query(f"UPDATE of_native_players SET story_repair_due=true WHERE uid={uid}")
        with restart(binary):
            assert query(receipt)==["1"]
            raw=query(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory WHERE uid={uid} AND item_key=100000040 AND NOT instance")[0]
            assert pb.ItemDetail.FromString(bytes.fromhex(raw)).main_item.base_item.num==0
    print(f"PASS nine prologue stories, {len(advanced_mechanisms)} configured mechanisms, both retreat routes, "
          "legacy recovery, handbook, recruitment, newcomer rewards, star-tree effects and chest refresh.")


if __name__ == "__main__":
    cli = ArgumentParser(description=__doc__)
    cli.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    cli.add_argument("--server", type=Path, default=ROOT / "target/debug" / ("of-game-server.exe" if os.name=="nt" else "of-game-server"))
    run(cli.parse_args())
