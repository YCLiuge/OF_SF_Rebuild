"""Home residents on ordinary, imported and OFFULLSAVE profiles."""
import json
from concurrent.futures import ThreadPoolExecutor
from threading import Barrier


def race_guest(owner, visitor, seat, call):
    """A human sitter and a display character must never share one seat."""
    def enter(client, message, packet, **fields):
        gate.wait(timeout=10)
        return call(client, message, packet, **fields).status

    chair = dict(chair_id=seat["furniture_id"], seat_id=seat["seat_id"])
    with ThreadPoolExecutor(max_workers=2) as pool:
        for seq in range(850, 882, 4):
            gate = Barrier(2)
            display = pool.submit(enter, owner, "GardenPlaceCharacter", seq, **seat)
            human = pool.submit(enter, visitor, "SceneSitChair", seq+1, is_sit=True, **chair)
            outcome = display.result(timeout=15), human.result(timeout=15)
            assert outcome in {(1, 581), (1709, 1)}, outcome
            if outcome[0] == 1:
                assert call(owner, "GardenPlaceCharacter", seq+2, is_remove=True, **seat).status == 1
            else:
                assert call(visitor, "SceneSitChair", seq+3, is_sit=False, **chair).status == 1


def exercise(serving, character, go, place, stock, query, resources, pb, ids):
    from test_native_gacha import call
    from test_native_permanent_codes import redeem
    from test_game_realm import next_msg

    table = json.loads((resources / "Character.json").read_bytes())
    tiers = {row["i_d"]:row["achieve_reward_info"] for row in table["character_achieve_reward"]["datas"]}
    tracks = {row["i_d"]:tiers[row["achieve_reward_i_d"]] for row in table["character"]["datas"]}
    awards = {row["i_d"]:row["achieve_info"] for row in table["character_achieve"]["datas"]}
    badges = {row["i_d"]:[a["achieve_i_d"] for a in awards[row["character_achieve_i_d"]]]
              for row in table["character"]["datas"]}
    chair = 5043910
    fid = 770900
    with serving():
        a, owner, start, _ = character(0, True)
        b, visitor, _, _ = character(1, True)
        with a, b:
            a.settimeout(50)
            cid = next(c.character_id for c in start.characters if c.character_id != start.team.char1)
            medal = tracks[cid][4]["unlock_item_i_d"]
            go(a,owner)
            stock(query,owner,chair,1)
            assert place(a,chair,fid,810).status == 1
            seat = dict(character_id=cid, furniture_id=-fid, seat_id=0)
            assert call(a,"GardenPlaceCharacter",811,**seat).status == 1703
            reply, _ = redeem(a,"OFFULLSAVE",812)
            assert reply.status == 1
            go(a,owner)
            assert call(b,"FriendAdd",813,player_id=owner).status == 1
            assert call(a,"FriendHandle",814,player_id=visitor,is_agree=True).status == 1
            go(b,owner)
            earned = call(a,"GetCharacterAchievementList",815,character_id=cid)
            assert earned.status == 1 and len(earned.rewarded_id_lst) >= 5
            balance = query(f"SELECT count(*) FROM of_native_econ_inventory WHERE uid={owner} AND NOT instance AND item_key={medal}")
            placed = call(a,"GardenPlaceCharacter",816,**seat)
            print("Full save: earned",len(earned.rewarded_id_lst),"tier claims",len(earned.has_rewarded_ids),"inventory rows",balance,"placement",placed.status, flush=True)
            assert placed.status == 1,placed
            guest_view = next_msg(b,ids.GardenPlaceCharacterNotice,pb.GardenPlaceCharacterNotice)
            assert guest_view.character.character_id == cid and guest_view.character.furniture_id == -fid
            assert call(b,"SceneSitChair",817,chair_id=-fid,seat_id=0,is_sit=True).status == 581
            assert call(a,"UpdateTeam",818,char1=cid).status == 1707
            assert call(a,"GardenPlaceCharacter",840,is_remove=True,**seat).status == 1
            race_guest(a, b, seat, call)
            assert call(a,"GardenPlaceCharacter",841,**seat).status == 1

        # One ordinary profile. Inventory, claimed IDs and legacy receipts can
        # describe the same four medals. They are not twelve distinct awards.
        player, uid, main, _ = character(2, True)
        with player:
            role = next(c for c in main.characters if c.character_id != main.team.char1)
            rid = role.character_id
            keys = badges[rid]
            target = tracks[rid][4]
            item = target["unlock_item_i_d"]
            go(player, uid)
            stock(query, uid, chair, 1)
            assert place(player, chair, fid+1, 820).status == 1
            where = dict(character_id=rid, furniture_id=-(fid+1), seat_id=0)

            def resident(seq, status, remove=False):
                got = call(player, "GardenPlaceCharacter", seq, is_remove=remove, **where)
                assert got.status == status, (seq, got)

            def save(ids):
                role.rewarded_achievement_id_lst[:] = ids
                encoded = role.SerializeToString().hex()
                query(f"INSERT INTO of_native_econ_characters VALUES({uid},{rid},decode('{encoded}','hex')) "
                      "ON CONFLICT(uid,character_id) DO UPDATE SET payload=excluded.payload")

            def claim(actor, kind, key):
                query(f"INSERT INTO of_native_world_receipts VALUES({uid},'{kind}','{actor}:{key}') "
                      "ON CONFLICT DO NOTHING")

            stock(query, uid, item, 5)
            resident(821, 1)
            resident(822, 1, True)
            stock(query, uid, item, 4)
            save(keys[:3]+[keys[0],keys[1]])
            for key in keys[1:4]:
                claim(rid, "chr_badge", key)
            claim(main.team.char1, "chr_achieve", target["num"])
            resident(823, 1703)
            claim(rid, "chr_badge", keys[4])
            resident(824, 1)
            resident(825, 1705)
            resident(826, 1, True)
            save([])
            resident(827, 1703)
            claim(rid, "chr_achieve", target["num"])
            resident(828, 1)
            resident(829, 1, True)
            raw = query(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory WHERE uid={uid} "
                        f"AND NOT instance AND item_key={item}")[0]
            assert pb.ItemDetail.FromString(bytes.fromhex(raw)).main_item.base_item.num == 4
    with serving():
        c, uid, main, _ = character(0, False)
        with c:
            assert uid == owner and list(main.placed_characters) == [cid]
            snap = go(c, owner)
            assert [(x.character_id,x.furniture_id,x.seat_id) for x in snap.placed_characters] == [(cid,-fid,0)]
            assert call(c,"GardenPlaceCharacter",819,is_remove=True,**seat).status == 1
            assert not go(c,owner).placed_characters
    print("PASS home resident: stock, merged and duplicate awards, legacy tier, full save, visitor, occupied seat, leader, restart, recall")
