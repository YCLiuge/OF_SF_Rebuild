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
fn victory_credits_remaining_hp_and_closes_the_relay_before_returning_scores() {
    let c = course();
    for (prior, reported) in [(0, 0), (120_000, 2_479_999), (120_000, 0)] {
        let mut stage = pb::BossRushStageInfo::default();
        let mut checkpoint = vec![];
        let mut roster = vec![];
        if prior != 0 {
            stage.teams.push(team(101001));
            roster.push(101001);
            assert!(!c
                .settle_team(&mut stage, leave(prior), 9, 180_000, &mut checkpoint)
                .unwrap());
        }
        stage.teams.push(team(101002));
        roster.push(101002);
        let mut victory = leave(reported);
        victory.win = true;
        if reported != 0 {
            victory.battle_info = Some(pb::BossRushStageBattleInfo {
                stage_index: 0,
                trigger_id: 2001,
                monsters: vec![pb::MonsterInfo {
                    monster_id: 1306,
                    remain_hp: 0,
                }],
            });
        }
        assert!(c
            .settle_team(&mut stage, victory, 1234, 180_000, &mut checkpoint)
            .unwrap());
        assert_eq!(stage.teams.last().unwrap().total_damage_hp, c.hp - prior);
        assert_eq!(stage.total_damage_hp, c.hp);
        assert!(stage.is_passed);
        let mut run = Run {
            info: pb::BossRushInfo {
                season_id: 1001,
                best_total_score: 75,
                current_stage_index: 0,
                challenge_end_time: 3600,
                stage_infos: vec![
                    stage,
                    pb::BossRushStageInfo {
                        stage_index: 1,
                        best_score: 75,
                        ..Default::default()
                    },
                ],
                used_characters: roster,
                ..Default::default()
            },
            phase: "fighting".into(),
            battle: 42,
            checkpoint,
            receipt: vec![],
        };
        let records = run.record_scores(&[course(), course()]);
        run.close_round();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].best_score, c.hp);
        assert_eq!(
            records[0]
                .teams
                .iter()
                .map(|t| t.total_damage_hp)
                .sum::<u64>(),
            c.hp
        );
        assert_eq!(run.info.stage_infos[0].best_score, c.hp);
        assert!(run.info.stage_infos[0].is_passed);
        assert_eq!(run.info.best_total_score, c.hp + 75);
        assert_eq!(run.info.current_stage_index, -1);
        assert_eq!(run.info.challenge_end_time, 0);
        assert!(run.info.used_characters.is_empty());
        assert!(run.info.stage_infos[0].teams.is_empty());
        assert_eq!(run.phase, "idle");
        assert!(run.record_scores(&[course(), course()]).is_empty());
        assert_eq!(run.info.best_total_score, c.hp + 75);
    }
}

fn pending_run(score: u64) -> Run {
    let mut first = team(101001);
    first.total_damage_hp = score;
    first.total_consume_time = 20;
    let stage = pb::BossRushStageInfo {
        total_score: score,
        total_damage_hp: score,
        total_consume_time: 20,
        teams: vec![first],
        ..Default::default()
    };
    let checkpoint = course()
        .checkpoint(&stage, Default::default())
        .encode_to_vec();
    Run {
        info: pb::BossRushInfo {
            season_id: 1001,
            current_stage_index: 0,
            challenge_end_time: 500,
            used_characters: vec![101001],
            stage_infos: vec![stage],
            ..Default::default()
        },
        phase: "ready".into(),
        battle: 120_000,
        checkpoint,
        receipt: vec![],
    }
}

#[test]
fn each_team_improves_the_public_best_without_closing_or_doubling_the_run() {
    let mut run = pending_run(120_000);
    let checkpoint = run.checkpoint.clone();
    let first = run.record_scores(&[course()]);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].best_score, 120_000);
    assert_eq!(run.info.best_total_score, 120_000);
    assert_eq!(run.info.stage_infos[0].total_score, 120_000);
    assert_eq!(run.info.stage_infos[0].teams, first[0].teams);
    assert_eq!(run.info.used_characters, [101001]);
    assert_eq!(run.info.current_stage_index, 0);
    assert_eq!(run.info.challenge_end_time, 500);
    assert_eq!(run.checkpoint, checkpoint);
    assert_eq!(run.phase, "ready");
    assert!(!run.info.stage_infos[0].is_passed);
    assert!(run.record_scores(&[course()]).is_empty());

    let stage = &mut run.info.stage_infos[0];
    stage.teams.push(team(101002));
    assert!(!course()
        .settle_team(stage, leave(40_000), 40, 180_000, &mut run.checkpoint)
        .unwrap());
    let second = run.record_scores(&[course()]);
    assert_eq!(second[0].teams.len(), 2);
    assert_eq!(second[0].best_score, 160_000);
    assert_eq!(run.info.best_total_score, 160_000);
    run.close_round();
    assert_eq!(run.info.best_total_score, 160_000);
    assert_eq!(run.info.stage_infos[0].best_score, 160_000);
    assert_eq!(run.info.stage_infos[0].total_score, 0);
    assert!(run.info.used_characters.is_empty());
    assert!(run.record_scores(&[course()]).is_empty());
}

#[test]
fn old_scores_need_recorded_damage_and_replays_can_refresh_once() {
    let mut run = pending_run(120_000);
    run.receipt = vec![9; 32];
    let old = pb::BossRushLeaveStageRsp {
        status: 1,
        ..Default::default()
    };
    old.encode(&mut run.receipt).unwrap();
    assert!(run.stale_reply(Some(0)).is_none());
    run.info.stage_infos[0].teams.push(team(101002));
    let best = run.record_scores(&[course()]);
    assert_eq!(best[0].teams.len(), 1);
    assert_eq!(run.info.stage_infos[0].teams.len(), 2);
    let fixed = run.stale_reply(Some(0)).unwrap();
    assert_eq!(
        (fixed.stage_best_score, fixed.best_total_score),
        (120_000, 120_000)
    );
    run.receipt.truncate(32);
    fixed.encode(&mut run.receipt).unwrap();
    assert_eq!(&run.receipt[..32], &[9; 32]);
    assert!(run.stale_reply(Some(0)).is_none());
    run.close_round();
    run.checkpoint.clear();
    run.receipt.truncate(32);
    old.encode(&mut run.receipt).unwrap();
    assert_eq!(run.stale_reply(None), Some(fixed));
    run.receipt.truncate(32);
    pb::BossRushLeaveStageRsp {
        best_total_score: 120_000,
        ..old
    }
    .encode(&mut run.receipt)
    .unwrap();
    assert_eq!(run.stale_reply(Some(0)), Some(fixed));
    for case in 0..4 {
        let mut other = pending_run(120_000);
        let stage = &mut other.info.stage_infos[0];
        match case {
            0 => stage.total_score = 0,
            1 => stage.total_damage_hp = 10,
            2 => stage.teams[0].total_damage_hp = 100,
            _ => other = pending_run(course().hp + 1),
        }
        assert!(other.record_scores(&[course()]).is_empty());
        assert_eq!(other.info.best_total_score, 0);
    }
}

fn hp_report(monster_id: u32, remain_hp: u32) -> pb::BossRushLeaveStageReq {
    pb::BossRushLeaveStageReq {
        battle_info: Some(pb::BossRushStageBattleInfo {
            trigger_id: 2001,
            monsters: vec![pb::MonsterInfo {
                monster_id,
                remain_hp,
            }],
            ..Default::default()
        }),
        ..leave(0)
    }
}

#[test]
fn fresh_single_boss_hp_delta_is_bounded_to_the_first_team() {
    for c in [
        course(),
        Course {
            did: 940101,
            day: 1,
            hp: 25_000_000,
            monster: Some(1015),
        },
    ] {
        let mut stage = pb::BossRushStageInfo {
            teams: vec![team(101001)],
            ..Default::default()
        };
        let mut saved = Vec::new();
        let req = hp_report(c.monster.unwrap(), c.hp as u32 - 80_000);
        assert!(!c
            .settle_team(&mut stage, req.clone(), 100, 180_000, &mut saved)
            .unwrap());
        assert_eq!(stage.total_score, 80_000);
        assert_eq!(stage.total_damage_hp, 80_000);
        assert_eq!(stage.teams[0].total_damage_hp, 80_000);
        let expected = saved.clone();
        stage.teams.push(team(101002));
        assert!(!c
            .settle_team(&mut stage, req, 200, 180_000, &mut saved)
            .unwrap());
        assert_eq!(stage.total_score, 80_000);
        assert_eq!(stage.teams[1].total_damage_hp, 0);
        assert_eq!(saved, expected);
    }
}

#[test]
fn stale_or_ambiguous_hp_does_not_award_damage_or_a_kill() {
    let c = course();
    for case in 0..8 {
        let mut stage = pb::BossRushStageInfo {
            teams: vec![team(101001)],
            ..Default::default()
        };
        let mut saved = Vec::new();
        let mut req = hp_report(1306, 35);
        let snap = req.battle_info.as_mut().unwrap();
        match case {
            0 => snap.trigger_id = 1,
            1 => snap.monsters[0].monster_id = 1015,
            2 => snap.monsters[0].remain_hp = 0,
            3 => snap.monsters[0].remain_hp = c.hp as u32,
            4 => saved = snap.encode_to_vec(),
            5 => snap.monsters.clear(),
            6 => req.battle_info = None,
            _ => req.total_damage_hp = 12_345,
        }
        assert!(!c
            .settle_team(&mut stage, req, 100, 180_000, &mut saved)
            .unwrap());
        assert_eq!(stage.total_score, if case == 7 { 12_345 } else { 0 });
        assert!(!stage.is_passed);
    }
}

#[test]
fn unfinished_replay_keeps_the_previous_clear_but_does_not_end_the_current_run() {
    let c = course();
    let mut stage = pb::BossRushStageInfo {
        best_score: c.hp,
        is_passed: true,
        teams: vec![team(101001)],
        ..Default::default()
    };
    let mut checkpoint = vec![];
    assert!(!c
        .settle_team(&mut stage, leave(70), 54, 180_000, &mut checkpoint)
        .unwrap());
    assert_eq!(stage.total_score, 70);
    assert!(stage.is_passed);
    assert_eq!(stage.best_score, c.hp);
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
        req.win = true;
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
    let mut pending = pending_run(120_000);
    assert!(pending.expired(&season, 99_999));
    assert!(!pending.expired(&season, 499_999));
    assert!(pending.expired(&season, 500_000));
    pending.info.challenge_end_time = 1_000;
    assert!(pending.expired(&season, 900_000));
    let _ = pending.record_scores(&season.courses);
    pending.close_round();
    assert_eq!(pending.info.best_total_score, 120_000);
    assert_eq!(pending.info.challenge_end_time, 0);
    assert!(!pending.expired(&season, 900_001));
    info.challenge_end_time = 500;
    assert!(season.align(&mut info));
    assert_eq!(info.challenge_end_time, 500);
    info.stage_infos.push(old);
    let before = info.clone();
    assert!(!season.align(&mut info));
    assert_eq!(info, before);
}

fn retail_damage(damage: u64, hp: u32) -> pb::BossRushLeaveStageReq {
    let mut req = hp_report(0, hp);
    req.season_id = 1008;
    req.total_damage_hp = damage;
    req.battle_info.as_mut().unwrap().trigger_id = 1;
    // Zero-valued slot and stage are absent on the retail protobuf wire.
    pb::BossRushLeaveStageReq::decode(req.encode_to_vec().as_slice()).unwrap()
}

#[test]
fn two_retail_teams_report_individual_damage_and_cumulative_remaining_hp() {
    let c = Course {
        did: 940101,
        day: 1,
        hp: 25_000_000,
        monster: Some(1015),
    };
    for (first, second) in [(42, 180), (62, 92)] {
        let mut saved = Vec::new();
        let mut stage = pb::BossRushStageInfo::default();
        for (actor, hit, total) in [(301002, first, first), (301003, second, first + second)] {
            stage.teams.push(team(actor));
            let hp = (c.hp - total) as u32;
            let req = retail_damage(hit, hp);
            assert!(!c
                .settle_team(&mut stage, req, 3_108, 180_000, &mut saved)
                .unwrap());
            assert_eq!((stage.total_damage_hp, stage.total_score), (total, total));
            assert_eq!(stage.teams.last().unwrap().total_damage_hp, hit);
            let snap = pb::BossRushStageBattleInfo::decode(saved.as_slice()).unwrap();
            assert_eq!((snap.stage_index, snap.trigger_id), (0, 1));
            assert_eq!(
                snap.monsters,
                [pb::MonsterInfo {
                    monster_id: 0,
                    remain_hp: hp
                }]
            );
        }
    }
}

#[test]
fn retail_slot_survives_a_later_damage_report_without_monster_identity() {
    let c = Course {
        did: 940101,
        day: 1,
        hp: 25_000_000,
        monster: Some(1015),
    };
    for battle_info in [None, Some(pb::BossRushStageBattleInfo::default())] {
        let mut saved = Vec::new();
        let mut stage = pb::BossRushStageInfo::default();
        stage.teams.push(team(301002));
        c.settle_team(
            &mut stage,
            retail_damage(62, 24_999_938),
            1_000,
            180_000,
            &mut saved,
        )
        .unwrap();
        stage.teams.push(team(301003));
        let req = pb::BossRushLeaveStageReq {
            season_id: 1008,
            battle_info,
            ..leave(92)
        };
        assert!(!c
            .settle_team(&mut stage, req, 2_000, 180_000, &mut saved)
            .unwrap());
        assert_eq!(stage.total_score, 154);
        let snap = pb::BossRushStageBattleInfo::decode(saved.as_slice()).unwrap();
        assert_eq!(snap.trigger_id, 1);
        assert_eq!(
            snap.monsters,
            [pb::MonsterInfo {
                monster_id: 0,
                remain_hp: 24_999_846
            }]
        );
    }
}

#[test]
fn retail_slot_is_limited_to_the_known_stage_and_replay_does_not_spend_a_relay() {
    let mut c = Course {
        did: 940101,
        day: 1,
        hp: 25_000_000,
        monster: Some(1015),
    };
    let mut stage = pb::BossRushStageInfo {
        teams: vec![team(301002)],
        ..Default::default()
    };
    let mut saved = Vec::new();
    let original = stage.clone();
    let req = retail_damage(42, 24_999_958);
    for (trigger, count, hp, did) in [
        (2001, 1, 1, 940101),
        (1, 2, 1, 940101),
        (1, 1, 25_000_001, 940101),
        (1, 1, 1, 940104),
    ] {
        c.did = did;
        let mut bad = req.clone();
        let state = bad.battle_info.as_mut().unwrap();
        state.trigger_id = trigger;
        state.monsters = vec![
            pb::MonsterInfo {
                monster_id: 0,
                remain_hp: hp
            };
            count
        ];
        assert_eq!(
            c.settle_team(&mut stage, bad, 123, 180_000, &mut saved),
            Err(3)
        );
        assert_eq!(stage, original);
        assert!(saved.is_empty());
    }
    c.did = 940101;
    c.settle_team(&mut stage, req.clone(), 123, 180_000, &mut saved)
        .unwrap();
    stage.teams.push(team(301003));
    let before = (stage.clone(), saved.clone());
    assert_eq!(
        c.settle_team(&mut stage, req, 123, 180_000, &mut saved),
        Err(471)
    );
    assert_eq!((stage, saved), before);
}
#[test]
fn restored_stage_bests_repair_a_missing_sum_without_trusting_mismatched_team_damage() {
    let mut r = pending_run(400);
    r.info.stage_infos[0].best_score = 400;
    assert!(r.record_scores(&[course()]).is_empty());
    assert_eq!(r.info.best_total_score, 400);
    r.info.stage_infos[0].total_damage_hp += 1;
    assert!(!scoring::supported_score(&r.info.stage_infos[0]));
    r.info.best_total_score = 0;
    r.info.stage_infos[0].best_score = course().hp + 1;
    assert!(r.record_scores(&[course()]).is_empty());
    assert_eq!(r.info.best_total_score, 0);
}
