"""Profession objectives over the original wire, on rust_native_fullsave's disposable realm."""
from itertools import count

from rust_native_tls import connection


# Cooking, Fishing, Make and Achieve sheets. The two 30100 skills are distinct
# courses. At cooking level 4 event 75 replaces the level 3 study objective.
COOK_STUDY = 100110302  # event 24
FISH_STUDY = 100210302  # event 29
MAKE_STUDY = 100410104  # event 53
EAT = 100110403         # 100 proficiency per serving, 30 awards per day
BOOK = 150120011        # five lifetime preparations of recipe 5012001
DISH = 5013001


def _seed(sql, uid, pb):
    # This save already has career totals and a ledger from the previous day.
    # Its next cooking course should just clear the 10,000 proficiency gate.
    sql(f"""INSERT INTO of_native_life_base(uid,kind,level,proficiency)
            VALUES ({uid},1,3,9450),({uid},2,3,0),({uid},3,1,0)
            ON CONFLICT(uid,kind) DO UPDATE SET level=excluded.level,proficiency=excluded.proficiency""")
    sql(f"""INSERT INTO of_native_econ_achievements(uid,achievement,count)
            VALUES ({uid},{BOOK},5),({uid},{COOK_STUDY},73),({uid},{FISH_STUDY},73),
                   ({uid},{MAKE_STUDY},73),({uid},{EAT},73)
            ON CONFLICT(uid,achievement) DO UPDATE SET count=excluded.count""")
    sql(f"""INSERT INTO of_native_life_daily(uid,day,goal,initial)
            SELECT {uid},to_char((now() AT TIME ZONE 'Asia/Shanghai') -
                make_interval(days=>1,hours=>cutover),'YYYY-MM-DD'),goal,22
            FROM (VALUES ({COOK_STUDY},5),({FISH_STUDY},4),({MAKE_STUDY},4),({EAT},5))
                 AS old(goal,cutover)""")
    for item, tag, quantity in ((101, 9, 20000), (102, 9, 1000), (DISH, 10, 50)):
        detail = pb.ItemDetail()
        main = detail.main_item
        main.item_id = main.base_item.item_id = item
        main.item_tag = tag
        main.base_item.num = quantity
        sql(f"""INSERT INTO of_native_econ_items(uid,instance,item_key,payload)
                VALUES ({uid},false,{item},decode('{detail.SerializeToString().hex()}','hex'))
                ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload""")


def _role(connect, sql, pb, full):
    from test_game_realm import MsgId
    from test_native_events import rpc

    notices = {getattr(MsgId, name): getattr(pb, name) for name in (
        "LifeAchieveNotice", "LifeProficiencyNotice", "LifeSkillLevelUpNotice",
        "PackNotice", "PlayerBuffNotice",
    )}
    name = "life-all" if full else "life-reg"
    peer, _ = connect(True, name)
    sock, uid = peer.stream, peer.player_id
    sock.settimeout(45)
    packets = count(4800)

    def ask(method, *, status=1, replay=False, **fields):
        packet = next(packets)
        result, frames = rpc(sock, method, packet, notices=notices, **fields)
        assert result.status == status, (name, method, fields, result)
        if replay:
            assert rpc(sock, method, packet, notices=notices, **fields) == (result, []), (name, method)
        return result, frames

    def progress(frames, kind, goal, today, proficiency):
        changed = [(group.life_type, entry.achieve_id, entry.count)
                   for msg in frames if isinstance(msg, pb.LifeAchieveNotice)
                   for group in msg.life_achieves for entry in group.life_achieve_]
        assert changed == [(kind, goal, today)], (name, changed)
        gains = [(msg.life_proficiency.life_type, msg.life_proficiency.proficiency_value)
                 for msg in frames if isinstance(msg, pb.LifeProficiencyNotice)]
        assert gains == ([] if proficiency is None else [(kind, proficiency)]), (name, goal, gains)

    def panel(kind, level, xp, goal, today):
        info, frames = ask("GetLifeInfo", life_type=kind)
        summary, later = ask("GetLifeAchieve", life_type=kind)
        assert not frames and not later
        assert info.life_achieve == summary.life_achieve
        base = info.life_base_info
        assert (base.life_type, base.level, base.proficiency_value) == (kind, level, xp), (name, base)
        entries = {a.achieve_id: a.count for a in summary.life_achieve.life_achieve_}
        assert entries.get(goal, 0) == today, (name, goal, entries.get(goal), today)
        if kind == 1:
            assert entries[BOOK] == 5
            assert BOOK in summary.life_achieve.rewarded_life_achieve_id_lst
        return info

    def study(kind, skill, *, timed):
        args = dict(life_type=kind, skill_id=skill)
        started, frames = ask("LifeSkillLevelUp", replay=True, **args)
        pending, = started.life_skills.life_skill_info
        assert pending.lv == 0 and pending.start_study_time > 0
        assert not any(isinstance(n, (pb.LifeAchieveNotice, pb.LifeProficiencyNotice,
                                      pb.LifeSkillLevelUpNotice)) for n in frames)
        if timed:
            # Only the disposable appointment expires. The real panel request settles it.
            sql(f"UPDATE of_native_life_study SET due=1 "
                f"WHERE uid={uid} AND kind={kind} AND skill={skill} AND due>0")
            _, frames = ask("GetLifeSkill", life_type=kind)
        else:
            _, frames = ask("LifeSkillLevelUp", is_force_study=True, replay=True, **args)
        changes = [(group.life_type, row.skill_id, row.lv, row.start_study_time)
                   for n in frames if isinstance(n, pb.LifeSkillLevelUpNotice)
                   for group in n.life_skills for row in group.life_skill_info]
        assert changes == [(kind, skill, 1, 0)], (name, changes)
        return frames

    _seed(sql, uid, pb)
    prize = dict(life_type=1, achieve_id=BOOK)
    if full:
        ask("UseRedemptionCode", code="OFFULLSAVE", replay=True)
    else:
        claimed, _ = ask("GetLifeAchievementReward", replay=True, **prize)
        assert list(claimed.rewarded_achieve_ids) == [BOOK] and claimed.items
    assert not ask("GetLifeAchievementReward", status=207, **prize)[1]

    # Exercise both ways of finishing each course across the two accounts.
    for kind, skill, level, initial, goal in (
        (1, 30100, 3, 9450, COOK_STUDY), (2, 30100, 3, 0, FISH_STUDY),
        (3, 34100, 1, 0, MAKE_STUDY),
    ):
        panel(kind, level, initial, goal, 0)
        frames = study(kind, skill, timed=(kind == 2) == full)
        progress(frames, kind, goal, 1, initial + 600)
        panel(kind, level, initial + 600, goal, 1)
        assert sql(f"SELECT count FROM of_native_econ_achievements "
                   f"WHERE uid={uid} AND achievement={goal}") == ["74"]

    upgraded, _ = ask("LifeLeveUp", life_type=1, replay=True)
    assert (upgraded.life_base_info.level, upgraded.life_base_info.proficiency_value) == (4, 50)
    panel(1, 4, 50, EAT, 0)
    frames = study(1, 30200, timed=False)
    assert not any(isinstance(n, (pb.LifeAchieveNotice, pb.LifeProficiencyNotice)) for n in frames)
    assert sql(f"SELECT count FROM of_native_econ_achievements "
               f"WHERE uid={uid} AND achievement={COOK_STUDY}") == ["74"]
    assert not ask("ItemUse", status=13, item_id=DISH, num=51)[1]
    panel(1, 4, 50, EAT, 0)

    # Cross the cap inside a single packet. Consumption continues to count
    # after the cap, but the same packet must never charge or award twice.
    for quantity, today, award in ((3, 3, 350), (29, 32, 3050), (2, 34, None)):
        _, frames = ask("ItemUse", item_id=DISH, num=quantity, replay=True)
        progress(frames, 1, EAT, today, award)
        panel(1, 4, award if award is not None else 3050, EAT, today)

    # Age only this role's daily ledgers, preserving all lifetime counters.
    sql(f"UPDATE of_native_life_daily SET day=to_char(day::date-2,'YYYY-MM-DD') WHERE uid={uid}")
    panel(1, 4, 3050, EAT, 0)
    _, frames = ask("ItemUse", item_id=DISH, num=2, replay=True)
    progress(frames, 1, EAT, 2, 3250)
    assert sql(f"SELECT count FROM of_native_econ_achievements "
               f"WHERE uid={uid} AND achievement={EAT}") == ["109"]
    raw, = sql(f"SELECT encode(payload,'hex') FROM of_native_econ_items "
               f"WHERE uid={uid} AND NOT instance AND item_key={DISH}")
    assert pb.ItemDetail.FromString(bytes.fromhex(raw)).main_item.base_item.num == 14
    sock.close()
    restored, _ = connect(False, name)
    sock = restored.stream
    assert restored.player_id == uid
    panel(1, 4, 3250, EAT, 2)
    assert not ask("GetLifeAchievementReward", status=207, **prize)[1]
    sock.close()


def exercise(connect, dsn, pb):
    with connection(dsn) as sql:
        for full in (False, True):
            _role(connect, sql, pb, full)
    print("PASS ordinary and OFFULLSAVE profession days, training, level changes, food, replay and book claims")
