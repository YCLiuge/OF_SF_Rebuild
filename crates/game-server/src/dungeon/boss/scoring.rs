//! A team's result is final as soon as its 2709 is accepted. The remaining
//! boss HP, team list and used characters belong to the still-open challenge.
use super::*;

impl Course {
    // Stock PC uses trigger 1 and the zero-based monster slot, not the
    // template id. Only a configured single-boss stage can use slot zero.
    pub(super) fn retail_slot(&self, state: &pb::BossRushStageBattleInfo) -> bool {
        matches!(self.did, 940001..=940003 | 940101..=940103)
            && self.monster.is_some()
            && state.trigger_id == 1
            && matches!(
                state.monsters.as_slice(),
                [] | [pb::MonsterInfo { monster_id: 0, .. }]
            )
    }

    pub(super) fn first_team_delta(
        &self,
        stage: &pb::BossRushStageInfo,
        report: &pb::BossRushStageBattleInfo,
        checkpoint: &[u8],
    ) -> u64 {
        // Only the initial full-health spawn has an unambiguous baseline.
        let ([team], [monster]) = (stage.teams.as_slice(), report.monsters.as_slice()) else {
            return 0;
        };
        let hp = u64::from(monster.remain_hp);
        if !matches!(self.did, 940001..=940003 | 940101..=940103)
            || report.stage_index != stage.stage_index
            || !(self.retail_slot(report)
                || (report.trigger_id == 2001 && self.monster == Some(monster.monster_id)))
            || hp == 0
            || hp >= self.hp
            || stage.total_score != 0
            || stage.total_damage_hp != 0
            || stage.total_consume_time != 0
            || team.characters.is_empty()
            || team.total_damage_hp != 0
            || team.total_consume_time != 0
        {
            return 0;
        }
        if !checkpoint.is_empty() {
            let Ok(before) = pb::BossRushStageBattleInfo::decode(checkpoint) else {
                return 0;
            };
            if before.stage_index != stage.stage_index
                || before.trigger_id != 0
                || !before.monsters.is_empty()
            {
                return 0;
            }
        }
        self.hp - hp
    }
}

// Keep expiry previews and persisted records on the same rule. A saved
// result must agree with its recorded damage, even before the next login.
pub(super) fn supported_score(stage: &pb::BossRushStageInfo) -> bool {
    stage.total_score == stage.total_damage_hp
        && (stage.teams.is_empty()
            || stage
                .teams
                .iter()
                .try_fold(0u64, |sum, t| sum.checked_add(t.total_damage_hp))
                == Some(stage.total_score))
}

impl Run {
    pub(super) fn expired(&self, season: &Season, now: i64) -> bool {
        self.info.challenge_end_time != 0
            && (now / 1000 >= self.info.challenge_end_time
                || now < season.start
                || now >= season.end)
    }

    pub(super) fn record_scores(&mut self, courses: &[Course]) -> Vec<pb::BossRushStageInfo> {
        let mut records = Vec::new();
        for stage in &mut self.info.stage_infos {
            let Some(course) = courses.get(stage.stage_index as usize) else {
                continue;
            };
            let score = stage.total_score;
            // A migrated score must already exist in the stage, agree with
            // recorded damage and fit this season. Never derive it from a
            // pass flag, time spent, or an old saved checkpoint.
            if score <= stage.best_score || score > course.hp || !supported_score(stage) {
                continue;
            }
            stage.best_score = score;
            let mut record = stage.clone();
            // An old save may already have started the next team.
            record
                .teams
                .retain(|t| t.total_consume_time != 0 || t.total_damage_hp != 0);
            records.push(record);
        }
        // Some older saves include per-stage records but omit the sum.
        // Never reduce a pre-existing aggregate or add out-of-course values.
        let mut seen = HashSet::new();
        let total = self.info.stage_infos.iter().try_fold(0u64, |sum, stage| {
            let course = courses.get(stage.stage_index as usize)?;
            if stage.best_score > course.hp || !seen.insert(stage.stage_index) {
                return None;
            }
            sum.checked_add(stage.best_score)
        });
        if let Some(total) = total {
            self.info.best_total_score = self.info.best_total_score.max(total);
        }
        records
    }

    pub(super) async fn publish_scores(
        &mut self,
        tx: &mut Tx<'_>,
        uid: i64,
        season: &Season,
        frames: &mut Frames,
    ) -> Result<bool> {
        let previous = self.info.best_total_score;
        let records = self.record_scores(&season.courses);
        if records.is_empty() && self.info.best_total_score == previous {
            return Ok(false);
        }
        for stage in records {
            sqlx::query(
                "INSERT INTO of_native_boss_best VALUES($1,$2,$3,$4)
                ON CONFLICT(uid,season,stage) DO UPDATE SET data=excluded.data",
            )
            .bind(uid)
            .bind(i64::from(self.info.season_id))
            .bind(stage.stage_index)
            .bind(stage.encode_to_vec())
            .execute(&mut **tx)
            .await?;
        }
        let keys: Vec<_> = season.goals.keys().copied().map(i64::from).collect();
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "INSERT INTO of_native_econ_achievements AS a(uid,achievement,count)
             SELECT $1,unnest($2::bigint[]),$3
             ON CONFLICT(uid,achievement) DO UPDATE SET count=excluded.count
             WHERE a.count < excluded.count RETURNING achievement,count",
        )
        .bind(uid)
        .bind(keys)
        .bind(i64::try_from(self.info.best_total_score)?)
        .fetch_all(&mut **tx)
        .await?;
        if !rows.is_empty() {
            let notice = pb::AchieveNotice {
                status: 1,
                achieves: rows
                    .into_iter()
                    .map(|(id, count)| pb::Achieve {
                        achieve_id: id as u32,
                        count: count as u64,
                    })
                    .collect(),
            };
            frames.push((1720, 0, notice.encode_to_vec()));
        }
        Ok(true)
    }

    pub(super) fn stale_reply(&self, stage_hint: Option<i32>) -> Option<pb::BossRushLeaveStageRsp> {
        let mut reply = pb::BossRushLeaveStageRsp::decode(self.receipt.get(32..)?).ok()?;
        if reply.status != 1 {
            return None;
        }
        let previous = reply;
        let stages = &self.info.stage_infos;
        let saved_index = || {
            if self.checkpoint.is_empty() {
                return None;
            }
            let snap = pb::BossRushStageBattleInfo::decode(self.checkpoint.as_slice()).ok()?;
            stages.get(snap.stage_index as usize)
        };
        let stage = stage_hint
            .and_then(|i| stages.get(i as usize))
            .or_else(|| stages.get(self.info.current_stage_index as usize))
            .or_else(saved_index)
            .or_else(|| {
                // Old terminated rounds sometimes no longer have a cursor
                // or snapshot. An initially empty receipt can be attributed
                // only when a single stage accounts for the whole score.
                if previous.best_total_score != 0 {
                    return None;
                }
                let mut scored = stages.iter().filter(|s| s.best_score > 0);
                let only = scored.next()?;
                (scored.next().is_none() && only.best_score == self.info.best_total_score)
                    .then_some(only)
            });
        if let Some(s) = stage {
            reply.stage_best_score = reply.stage_best_score.max(s.best_score);
        }
        reply.best_total_score = reply.best_total_score.max(self.info.best_total_score);
        (reply != previous).then_some(reply)
    }

    pub(super) async fn refresh_receipt(
        &mut self,
        tx: &mut Tx<'_>,
        uid: i64,
        season: &Season,
        t: i64,
        stage_hint: Option<i32>,
    ) -> Result<()> {
        let Some(mut reply) = self.stale_reply(stage_hint) else {
            return Ok(());
        };
        reply.total_rank_ratio = board::ratio(tx, uid, self.info.season_id, season, t).await?;
        // Keep the original request signature. All later retries receive
        // this same payload, even if other players move in the rankings.
        self.receipt.truncate(32);
        reply.encode(&mut self.receipt)?;
        self.save(tx, uid).await
    }
}

impl Catalog {
    pub(super) async fn repair_own_scores(
        &self,
        tx: &mut Tx<'_>,
        uid: i64,
        t: i64,
        frames: &mut Frames,
    ) -> Result<()> {
        let pending: Vec<i64> = sqlx::query_scalar(
            "SELECT season FROM of_native_boss_runs WHERE uid=$1 AND potential > best",
        )
        .bind(uid)
        .fetch_all(&mut **tx)
        .await?;
        for sid in pending {
            if let Some(cfg) = self.boss_config.0.get(&(sid as u32)) {
                Run::load(tx, uid, sid as u32, cfg, t, frames).await?;
            }
        }
        Ok(())
    }
}

impl Run {
    pub(super) async fn info_with_record(
        &self,
        tx: &mut Tx<'_>,
        uid: i64,
        season: &Season,
    ) -> Result<pb::BossRushInfo> {
        let mut info = self.info.clone();
        if info.challenge_end_time != 0
            || info.current_stage_index != -1
            || info.best_total_score == 0
            || self.checkpoint.is_empty()
        {
            return Ok(info);
        }
        // A retained stock-PC slot is a display hint only. An editor checkpoint
        // or a missing slot must preserve the historical empty-team response.
        let Ok(snap) = pb::BossRushStageBattleInfo::decode(self.checkpoint.as_slice()) else {
            return Ok(info);
        };
        if !season
            .courses
            .get(snap.stage_index as usize)
            .is_some_and(|c| {
                c.retail_slot(&snap)
                    && matches!(snap.monsters.as_slice(), [m] if u64::from(m.remain_hp) <= c.hp)
            })
            || !info.used_characters.is_empty()
            || info
                .stage_infos
                .iter()
                .try_fold(0u64, |n, s| n.checked_add(s.best_score))
                != Some(info.best_total_score)
        {
            return Ok(info);
        }
        // The stock client's highest-score dialog reads 2702 directly.
        // Do not put historical members on the live roster or persist them.
        let rows: Vec<(i32, Vec<u8>)> =
            sqlx::query_as("SELECT stage,data FROM of_native_boss_best WHERE uid=$1 AND season=$2")
                .bind(uid)
                .bind(i64::from(info.season_id))
                .fetch_all(&mut **tx)
                .await?;
        for (index, raw) in rows {
            let (Some(stage), Some(course), Ok(best)) = (
                info.stage_infos.get_mut(index as usize),
                season.courses.get(index as usize),
                pb::BossRushStageInfo::decode(raw.as_slice()),
            ) else {
                continue;
            };
            let score = stage.best_score;
            let mut seen = HashSet::new();
            if stage.stage_index != index
                || best.stage_index != index
                || score == 0
                || score > course.hp
                || !stage.teams.is_empty()
                || stage.total_score != 0
                || stage.total_damage_hp != 0
                || stage.total_consume_time != 0
                || best.best_score != score
                || best.total_score != score
                || best.total_damage_hp != score
                || best
                    .teams
                    .iter()
                    .try_fold(0u64, |n, t| n.checked_add(t.total_damage_hp))
                    != Some(score)
                || best.teams.iter().any(|t| {
                    !(1..=3).contains(&t.characters.len())
                        || t.total_consume_time < 0
                        || t.characters.iter().any(|&id| id == 0 || !seen.insert(id))
                })
            {
                continue;
            }
            stage.teams = best.teams;
        }
        Ok(info)
    }
}
