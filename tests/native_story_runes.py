"""Native map-event victories and inscription claims in the disposable TLS realm."""
from itertools import count

from rust_native_tls import connection


def exercise(connect, dsn, pb):
    from test_game_realm import MsgId, next_msg
    from test_native_events import rpc
    from test_native_gacha import call

    peer, _ = connect(True, "map-runes")
    uid, sock = peer.player_id, peer.stream
    seq = count(32900)
    notices = {getattr(MsgId, name): getattr(pb, name)
               for name in ("QuestNotice", "PackNotice", "FlagUnlockAddNotice", "FlagUnLockRemoveNotice")}

    def ask(name, packet=None, **fields):
        return rpc(sock, name, next(seq) if packet is None else packet, notices=notices, **fields)

    def travel(scene, channel=1):
        rsp = call(sock, "ChangeSceneChannel", next(seq), scene_id=scene, channel_label=channel)
        assert rsp.status == 1, rsp
        return next_msg(sock, MsgId.SceneDataNotice, pb.SceneDataNotice).data

    def claim(qid, kind=2, packet=None):
        return ask("ClaimQuestReward", packet, quest_type=kind, quest_id=qid)

    def fight(point, state, expected=1):
        rsp, frames = ask("FlagBattleStateUpdate", battle_id=point, mission_type=0,
                          battle_state=state)
        assert rsp.status == expected, rsp
        return frames

    def updates(frames):
        return {q.quest_id: q for n in frames if isinstance(n, pb.QuestNotice) for q in n.quests}

    with connection(dsn) as sql:
        def store(q):
            sql(f"INSERT INTO of_native_journal_quests VALUES({uid},{q.quest_id},"
                f"decode('{q.SerializeToString().hex()}','hex')) ON CONFLICT(uid,quest) "
                f"DO UPDATE SET payload=excluded.payload")

        def read(qid):
            rows = sql(f"SELECT encode(payload,'hex') FROM of_native_journal_quests "
                       f"WHERE uid={uid} AND quest={qid}")
            return pb.Quest.FromString(bytes.fromhex(rows[0])) if rows else None

        def bag():
            return sql(f"SELECT encode(payload,'hex') FROM of_native_econ_items WHERE uid={uid} "
                       f"AND NOT instance AND item_key IN (101,190,20001) ORDER BY item_key")

        def level():
            entries = [pb.ItemDetail.FromString(bytes.fromhex(row)).main_item for row in bag()]
            return [item.inscription.level for item in entries if item.item_id == 20001]

        # Merely visiting or naming a side quest does not unlock it.
        travel(1)
        assert ask("AcceptQuest", quest_type=2, quest_id=301011)[0].status == 3
        assert claim(301011)[0].status == 1450 and read(301011) is None
        travel(100)
        # Seed only the preceding story. The real scene transition must
        # complete 101012, start its successor and grant two map slots.
        store(pb.Quest(quest_id=100021, status=3, complete_count=1, bonus_times=1))
        gate = pb.Quest(quest_id=101012, status=1, bonus_times=1)
        gate.conditions.add(condition_id=11010121, status=1)
        store(gate)
        travel(1)
        early, frames = claim(301011)
        assert early.status == 1450 and not early.items
        assert read(101012).status == 3 and read(101013).status == 1
        issued = updates(frames)
        assert all(issued[qid] == read(qid) and issued[qid].status == 1
                   for qid in (301011, 301012))
        assert {11003, 11004}.issubset({flag for n in frames if isinstance(n, pb.FlagUnlockAddNotice)
                                       for flag in n.flag_ids})
        assert read(301013) is None and claim(301013)[0].status == 1450
        assert {11003, 11004}.issubset(travel(1, 2).flag_ids)
        assert level() == []
        fight(110030, pb.Finish, 3)
        fight(110030, pb.Start)
        fight(110030, pb.Fail)
        assert claim(301011)[0].status == 1450

        for qid, point, target in ((301011, 110030, 1), (301012, 110040, 2)):
            fight(point, pb.Start)
            frames = fight(point, pb.Finish)
            done = updates(frames)[qid]
            assert done == read(qid) and done.status == 2 and not done.complete_count
            assert done.conditions[0].progress == 1 and done.conditions[0].status == 3
            assert [flag for n in frames if isinstance(n, pb.FlagUnLockRemoveNotice)
                    for flag in n.flag_ids] == [point // 10]
            if target == 1:
                flags = travel(1, 1).flag_ids
                assert 11003 not in flags and 11004 in flags
            assert level() == ([] if target == 1 else [1])
            assert claim(qid, 8)[0].status == 3
            packet = next(seq)
            result, frames = claim(qid, 2 if target == 1 else 0, packet)
            assert result.status == 1 and result.quest == read(qid), result
            assert result.quest.status == 3 and result.quest.complete_count == 1
            rewards = {x.main_item.item_id: x.main_item for x in result.items}
            assert rewards[101].base_item.num == 500 and rewards[190].base_item.num == 5
            assert rewards[20001].inscription.level == target
            assert [x.main_item.inscription.level for n in frames if isinstance(n, pb.PackNotice)
                    for x in n.items if x.main_item.item_id == 20001] == [target]
            assert level() == [target]
            snapshot = bag()
            for replay in (packet, next(seq)):
                repeated, frames = claim(qid, 2, replay)
                assert repeated.status == 207 and not repeated.items
                assert not any(isinstance(n, pb.PackNotice) for n in frames)
                assert bag() == snapshot
            assert read(301013) is None  # no chain of new grants on a claim

        sock.close()
        peer, main = connect(False, "map-runes")
        sock = peer.stream
        restored = {q.quest_id: q for q in main.quest_detail.quests}
        assert all(restored[qid].complete_count == 1 for qid in (301011, 301012))
        assert claim(301011)[0].status == 207 and level() == [2]
        # Simulate an old full-save receipt over a pending map quest. Even
        # without a per-event receipt it must not issue either reward pool.
        travel(100)
        travel(1)
        fight(110090, pb.Start)
        assert updates(fight(110090, pb.Finish))[301013].status == 2
        sql(f"INSERT INTO of_native_permanent_codes VALUES({uid},'OFFULLSAVE')")
        snapshot = bag()
        frozen, _ = claim(301013)
        assert frozen.status != 1 and not frozen.items and bag() == snapshot
        sock.close()
    print("PASS map unlock, typed first rewards, inscription Lv1/2, replay, reconnect and full-save guard")
