"""Live prayer progress on the disposable realm used by rust_native_fullsave."""
from rust_native_tls import connection


def exercise(connect, dsn, pb):
    from test_game_realm import MsgId, next_msg
    from test_native_events import rpc
    from test_native_gacha import call

    notices = {getattr(MsgId, name): getattr(pb, name) for name in (
        "QuestNotice", "DailyTaskUpdateNotice", "PlayerUnlockFunctionNotice",
        "CollectMoonInfoUpdateNotice",
    )}

    def request(sock, name, packet, **fields):
        return rpc(sock, name, packet, notices=notices, **fields)

    def travel(sock, packet, scene, channel=1):
        changed = call(sock, "ChangeSceneChannel", packet, scene_id=scene, channel_label=channel)
        assert changed.status == 1, changed
        return next_msg(sock, MsgId.SceneDataNotice, pb.SceneDataNotice).data

    def changes(frames):
        return {q.quest_id: q for n in frames if isinstance(n, pb.QuestNotice) for q in n.quests}

    def battle(sock, packet, state):
        return request(sock, "BattleEncounterStateUpdate", packet, encounter_id=1073, battle_state=state)

    owner, _ = connect(True, "pray-owner")
    guest, _ = connect(True, "pray-guest")
    uid, sock = guest.player_id, guest.stream
    sock.settimeout(45)
    with connection(dsn) as sql:
        def saved(qid):
            raw, = sql(f"SELECT encode(payload,'hex') FROM of_native_prayer_quests "
                       f"WHERE uid={uid} AND quest={qid}")
            return pb.Quest.FromString(bytes.fromhex(raw))

        # A normal first victory issues prayers. It must not also complete a
        # newly drawn encounter task in the very same request.
        travel(owner.stream, 4697, 1)
        assert battle(owner.stream, 4698, pb.Start)[0].status == 1
        first, issued = battle(owner.stream, 4699, pb.Finish)
        assert first.status == 1
        initial, = [n for n in issued if isinstance(n, pb.DailyTaskUpdateNotice)]
        assigned = changes(issued)
        assert len(initial.tasks) == 4
        assert all(assigned[qid].status == 1 and not assigned[qid].conditions[0].progress
                   for qid in initial.tasks.values())

        assert sql(f"SELECT count(*) FROM of_native_prayer WHERE uid={uid}") == ["0"]
        reply, frames = request(sock, "UseRedemptionCode", 4700, code="OFFULLSAVE")
        assert reply.status == 1
        hud, = [n for n in frames if isinstance(n, pb.DailyTaskUpdateNotice)]
        assert len(hud.tasks) == 4 and len(set(hud.tasks.values())) == 4
        journal = changes(frames)
        for qid in hud.tasks.values():
            assert journal[qid] == saved(qid) and journal[qid].status == 1
        assert sum(100000046 in n.unlock_functions for n in frames
                   if isinstance(n, pb.PlayerUnlockFunctionNotice)) <= 1
        assert any(isinstance(n, pb.CollectMoonInfoUpdateNotice) for n in frames)
        assert request(sock, "UseRedemptionCode", 4700, code="OFFULLSAVE") == (reply, [])

        # Fix the random draw without reconnecting. The two encounter tasks use
        # the same event but different maps. The fourth goal is a different event.
        goals = {522003: 15220031, 523006: 15230061, 523007: 15230071, 524001: 15240011}
        sql(f"UPDATE of_native_prayer SET selected=ARRAY[{','.join(map(str, goals))}]::bigint[] "
            f"WHERE uid={uid}")
        sql(f"DELETE FROM of_native_prayer_quests WHERE uid={uid}")
        for qid, condition in goals.items():
            q = pb.Quest(quest_id=qid, status=1, bonus_times=1)
            q.conditions.add(condition_id=condition, status=1)
            sql(f"INSERT INTO of_native_prayer_quests VALUES({uid},{qid},"
                f"decode('{q.SerializeToString().hex()}','hex'))")

        travel(sock, 4701, 1)
        assert battle(sock, 4702, pb.Finish)[0].status == 3
        assert battle(sock, 4703, pb.Start)[0].status == 1
        assert saved(523006).status == 1
        victory, frames = battle(sock, 4704, pb.Finish)
        assert victory.status == 1
        assert changes(frames)[523006] == saved(523006)
        assert saved(523006).status == 2 and saved(523006).conditions[0].progress == 1
        assert saved(523007).status == saved(524001).status == 1
        assert battle(sock, 4704, pb.Finish) == (victory, [])

        assert request(sock, "DoLikes", 4705)[0].status != 1
        assert saved(522003).status == 1
        travel(owner.stream, 4706, 9999, owner.player_id)
        travel(sock, 4707, 9999, owner.player_id)
        liked, frames = request(sock, "DoLikes", 4708)
        assert liked.status == 1 and liked.like_nums == 1
        assert changes(frames)[522003] == saved(522003)
        assert saved(522003).status == 2 and saved(522003).conditions[0].progress == 1
        assert request(sock, "DoLikes", 4708) == (liked, [])
        assert sql(f"SELECT likes FROM of_native_home_visitors WHERE visitor={uid} "
                   f"AND owner={owner.player_id}") == ["1"]
        for packet, qid in enumerate((522003, 523006), 4710):
            assert call(sock, "ClaimQuestReward", packet, quest_type=7, quest_id=qid).status == 1
            assert call(sock, "ClaimQuestReward", packet + 10, quest_type=7, quest_id=qid).status == 207

        sock.close()
        _, main = connect(False, "pray-guest")
        assert set(main.daily_task.tasks.values()) == set(goals)
        restored = {q.quest_id: q.status for q in main.quest_detail.quests if q.quest_id in goals}
        assert restored == {522003: 3, 523006: 3, 523007: 1, 524001: 1}
    print("PASS live full-save prayers, map-specific victories, home likes, replay and restored claims")
