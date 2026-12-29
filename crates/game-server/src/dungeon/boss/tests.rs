use super::*;

fn course() -> Course {
    Course {
        did: 940001,
        day: 1,
        hp: 2_600_000,
        monster: Some(1306),
    }
}

fn team(id: u32) -> pb::BossRushSeasonDetailStageTeam {
    pb::BossRushSeasonDetailStageTeam {
        characters: vec![id],
        ..Default::default()
    }
}

fn leave(damage: u64) -> pb::BossRushLeaveStageReq {
    pb::BossRushLeaveStageReq {
        season_id: 1001,
        total_damage_hp: damage,
        ..Default::default()
    }
}

#[test]
fn relay_uses_cumulative_damage_when_the_checkpoint_is_missing_or_stale() {
    let c = course();
    let mut stage = pb::BossRushStageInfo {
        teams: vec![team(101001)],
        ..Default::default()
    };
    let mut saved = Vec::new();
    assert!(c.checkpoint(&stage, Default::default()).monsters.is_empty());
    c.settle_team(&mut stage, leave(120_000), 1_234, 180_000, &mut saved)
        .unwrap();
    let mut snap = pb::BossRushStageBattleInfo::decode(saved.as_slice()).unwrap();
    assert_eq!((snap.stage_index, snap.trigger_id), (0, 2001));
    assert_eq!(
        snap.monsters,
        [pb::MonsterInfo {
            monster_id: 1306,
            remain_hp: 2_480_000
        }]
    );
    // Re-entering from an earlier save must repair the same handoff.
    assert_eq!(c.checkpoint(&stage, Default::default()), snap);
    snap.monsters[0].remain_hp = 35;
    let mut req = leave(40_000);
    req.battle_info = Some(snap);
    stage.teams.push(team(101002));
    c.settle_team(&mut stage, req, 200_000, 180_000, &mut saved)
        .unwrap();
    assert_eq!(stage.total_consume_time, 181_234);
    assert_eq!(stage.total_score, 160_000);
    assert_eq!(stage.total_damage_hp, 160_000);
    let next = pb::BossRushStageBattleInfo::decode(saved.as_slice()).unwrap();
    assert_eq!(next.monsters[0].remain_hp, 2_440_000);
    stage.teams.push(team(101003));
    c.settle_team(&mut stage, leave(0), 0, 180_000, &mut saved)
        .unwrap();
    assert_eq!(stage.teams[2].total_consume_time, 1);
    assert_eq!(stage.total_consume_time, 181_235);
    assert_eq!(
        pb::BossRushStageBattleInfo::decode(saved.as_slice()).unwrap(),
        next
    );
    stage.teams.push(team(101004));
    c.settle_team(&mut stage, leave(u64::MAX), 3, 180_000, &mut saved)
        .unwrap();
    assert_eq!(stage.total_score, c.hp);
    assert_eq!(stage.teams[3].total_damage_hp, 2_440_000);
    assert_eq!(
        pb::BossRushStageBattleInfo::decode(saved.as_slice())
            .unwrap()
            .monsters[0]
            .remain_hp,
        0
    );
}

#[test]
fn relay_rejects_bad_checkpoints_before_changing_either_score_or_team() {
    let c = course();
    let mut stage = pb::BossRushStageInfo {
        stage_index: 1,
        teams: vec![team(101001)],
        ..Default::default()
    };
    let before = stage.clone();
    let boss = pb::MonsterInfo {
        monster_id: 1306,
        remain_hp: 1,
    };
    for (stage_index, monsters) in [
        (0, vec![boss]),
        (1, vec![boss, boss]),
        (
            1,
            vec![pb::MonsterInfo {
                monster_id: 0,
                ..boss
            }],
        ),
        (
            1,
            vec![pb::MonsterInfo {
                remain_hp: 2_600_001,
                ..boss
            }],
        ),
    ] {
        let mut req = leave(100);
        req.battle_info = Some(pb::BossRushStageBattleInfo {
            stage_index,
            trigger_id: 2001,
            monsters,
        });
        let mut saved = vec![];
        assert_eq!(
            c.settle_team(&mut stage, req, 1, 180_000, &mut saved),
            Err(3)
        );
        assert_eq!(stage, before);
        assert!(saved.is_empty());
    }
}

#[test]
fn imported_season_preserves_scores_at_their_actual_indices_and_limits_the_deadline() {
    let season = Season {
        start: 100_000,
        end: 900_000,
        show: 300_000,
        cost: 131,
        stock: 3,
        duration: 3600,
        courses: vec![course(), course(), course()],
        goals: BTreeMap::new(),
        baseline: vec![],
        prizes: vec![],
    };
    let old = pb::BossRushStageInfo {
        stage_index: 2,
        best_score: 135_791,
        ..Default::default()
    };
    let mut info = pb::BossRushInfo {
        best_total_score: old.best_score,
        stage_infos: vec![old.clone()],
        end_time: 3_000_000,
        current_stage_index: 2,
        challenge_end_time: 2_300,
        ..Default::default()
    };
    assert!(season.align(&mut info));
    assert_eq!(info.stage_infos.len(), 3);
    assert_eq!(info.stage_infos[0].best_score, 0);
    assert_eq!(info.stage_infos[1].stage_index, 1);
    assert_eq!(info.stage_infos[2], old);
    assert_eq!(info.best_total_score, old.best_score);
    assert_eq!(
        (info.start_time, info.end_time, info.show_rank_time),
        (100_000, 900_000, 300_000)
    );
    assert_eq!(info.challenge_end_time, 900);
    info.challenge_end_time = 500;
    assert!(season.align(&mut info));
    assert_eq!(info.challenge_end_time, 500);
    info.stage_infos.push(old);
    let before = info.clone();
    assert!(!season.align(&mut info));
    assert_eq!(info, before);
}
