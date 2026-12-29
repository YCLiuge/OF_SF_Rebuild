//! Boss Rush stores the live phase and native team/checkpoint payloads with the player's scores.
use super::*;
use serde_json::Value;
use sha2::{Digest, Sha256};

mod board;
#[cfg(test)]
mod tests;

struct Course {
    did: u32,
    day: u32,
    hp: u64,
    monster: Option<u32>,
}
impl Course {
    // The relay has one boss per stage. An omitted or stale checkpoint must
    // not respawn it at full health after the previous team's damage counted.
    fn checkpoint(
        &self,
        stage: &pb::BossRushStageInfo,
        mut saved: pb::BossRushStageBattleInfo,
    ) -> pb::BossRushStageBattleInfo {
        saved.stage_index = stage.stage_index;
        if let (Some(monster_id), Ok(remain_hp)) = (
            self.monster,
            u32::try_from(self.hp.saturating_sub(stage.total_damage_hp)),
        ) {
            if stage.total_damage_hp > 0 || !saved.monsters.is_empty() {
                saved.trigger_id = 2001;
                saved.monsters = vec![pb::MonsterInfo {
                    monster_id,
                    remain_hp,
                }];
            }
        }
        saved
    }

    fn settle_team(
        &self,
        stage: &mut pb::BossRushStageInfo,
        request: pb::BossRushLeaveStageReq,
        elapsed_ms: i64,
        limit_ms: i64,
        checkpoint: &mut Vec<u8>,
    ) -> Result<bool, i32> {
        let Some(team) = stage.teams.last_mut() else {
            return Err(471);
        };
        let saved = if let Some(v) = request.battle_info {
            let mut seen = HashSet::new();
            if v.stage_index != stage.stage_index
                || v.monsters.len() > 64
                || v.monsters.iter().any(|m| {
                    m.monster_id == 0
                        || u64::from(m.remain_hp) > self.hp
                        || !seen.insert(m.monster_id)
                })
            {
                return Err(3);
            }
            v
        } else {
            pb::BossRushStageBattleInfo::decode(checkpoint.as_slice()).map_err(|_| 3)?
        };
        // A victorious 2709 may omit damage or round the final hit down.
        // Only the last team's share is outstanding after earlier relays.
        let remaining = self.hp.saturating_sub(stage.total_damage_hp);
        let damage = if request.win {
            remaining
        } else {
            request.total_damage_hp.min(remaining)
        };
        // A zero-time, zero-damage team is the client's resume marker.
        let elapsed = elapsed_ms.clamp(1, limit_ms.max(1));
        team.total_consume_time = elapsed;
        team.total_damage_hp = damage;
        stage.total_damage_hp += damage;
        stage.total_score += damage;
        stage.total_consume_time += elapsed;
        *checkpoint = self.checkpoint(stage, saved).encode_to_vec();
        // A previous best may already have set is_passed on a replay.
        let cleared = stage.total_damage_hp >= self.hp;
        stage.is_passed |= cleared;
        Ok(cleared)
    }
}
struct Season {
    start: i64,
    end: i64,
    show: i64,
    cost: u32,
    stock: i64,
    duration: i64,
    courses: Vec<Course>,
    goals: BTreeMap<u32, (u64, u32)>,
    baseline: Vec<(u64, u64, i64)>,
    prizes: Vec<(i64, i64, u32)>,
}
impl Season {
    // Legacy saves can contain just the stages the player visited, in visit
    // order. The client and the battle handlers both index a full stage list.
    fn align(&self, info: &mut pb::BossRushInfo) -> bool {
        let len = self.courses.len();
        if info.stage_infos.len() != len
            || info
                .stage_infos
                .iter()
                .enumerate()
                .any(|(i, s)| s.stage_index != i as i32)
        {
            let mut slots = vec![None; len];
            for stage in &info.stage_infos {
                let Some(slot) = slots.get_mut(stage.stage_index as usize) else {
                    return false;
                };
                if slot.replace(stage.clone()).is_some() {
                    return false;
                }
            }
            info.stage_infos = slots
                .into_iter()
                .enumerate()
                .map(|(i, slot)| {
                    slot.unwrap_or_else(|| pb::BossRushStageInfo {
                        stage_index: i as i32,
                        ..Default::default()
                    })
                })
                .collect();
        }
        info.start_time = self.start;
        info.end_time = self.end;
        info.show_rank_time = self.show;
        if info.challenge_end_time > 0 {
            info.challenge_end_time = info.challenge_end_time.min(self.end / 1000);
        } else {
            info.current_stage_index = -1;
        }
        true
    }
}
pub(super) struct Boss(BTreeMap<u32, Season>);
fn n(v: &Value, k: &str) -> u32 {
    catalog::num(v, k)
}
impl Boss {
    pub(super) fn load(root: &Path, goals: &HashMap<u32, Value>) -> Result<Self> {
        let group = |name: &str| -> Result<HashMap<u32, Value>> {
            Ok(catalog::rows(root, "BossRush", name)?
                .into_iter()
                .map(|v| (n(&v, "i_d"), v))
                .collect())
        };
        let course = group("boss_rush_stage")?;
        let ach = group("boss_rush_achieve")?;
        let stuff = group("boss_rush_rank_stuff")?;
        let ranks = group("boss_rush_rank")?;
        let monsters: HashMap<u32, u32> = catalog::rows(root, "Dungeon", "dungeon")?
            .into_iter()
            .filter(|row| n(row, "new_mission_type") == 13)
            .filter_map(|row| {
                let [id] = row["monster_i_ds"].as_array()?.as_slice() else {
                    return None;
                };
                let id = u32::try_from(id.as_u64()?).ok()?;
                (id != 0).then(|| (n(&row, "i_d"), id))
            })
            .collect();
        let list = |v: Value| v.as_array().cloned().unwrap_or_default();
        let mut seasons = BTreeMap::new();
        for v in catalog::rows(root, "BossRush", "boss_rush_season")? {
            let date = |k: &str| -> Result<i64> {
                Ok(
                    (crate::economy::calendar::parse(v[k].as_str().context("boss rush time")?)
                        .context("bad boss rush time")?
                        - 28800)
                        * 1000,
                )
            };
            let stages = list(course[&n(&v, "season_stage")]["boss_rush_stage_group_info"].clone())
                .into_iter()
                .map(|r| Course {
                    did: n(&r, "dungeon_i_d"),
                    day: n(&r, "begin_day").max(1),
                    hp: r["max_h_p"].as_u64().unwrap_or_default(),
                    monster: monsters.get(&n(&r, "dungeon_i_d")).copied(),
                })
                .collect();
            let cond = list(ach[&n(&v, "season_achieve")]["boss_rush_achieve_group_info"].clone())
                .into_iter()
                .filter_map(|r| {
                    let id = n(&r, "achieve_i_d");
                    let g = goals.get(&id)?;
                    (n(g, "new_achieve_condition") == 178)
                        .then(|| (id, (u64::from(n(g, "count_param")), n(&r, "reward_i_d"))))
                })
                .collect();
            let baseline = stuff
                .get(&n(&v, "season_rank_add"))
                .into_iter()
                .flat_map(|r| list(r["boss_rush_rank_stuff_info"].clone()))
                .map(|r| {
                    (
                        u64::from(n(&r, "score_min")),
                        u64::from(n(&r, "score_max")),
                        i64::from(n(&r, "num")),
                    )
                })
                .collect();
            let prizes = ranks
                .get(&n(&v, "season_rank_reward"))
                .into_iter()
                .flat_map(|r| list(r["boss_rush_rank_group_info"].clone()))
                .filter_map(|r| {
                    Some((
                        r["rank_range"][0].as_i64()?,
                        r["rank_range"][1].as_i64()?,
                        n(&r, "reward_i_d"),
                    ))
                })
                .collect();
            seasons.insert(
                n(&v, "i_d"),
                Season {
                    start: date("start_time")?,
                    end: date("end_time")?,
                    show: date("show_rank_time")?,
                    cost: n(&v, "battle_cost_item"),
                    stock: i64::from(n(&v, "cost_item_recover")),
                    duration: i64::from(n(&v, "battle_time")),
                    courses: stages,
                    goals: cond,
                    baseline,
                    prizes,
                },
            );
        }
        Ok(Self(seasons))
    }
}
pub(super) async fn import(tx: &mut Tx<'_>, uid: i64, v: &Value) -> Result<()> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    for r in v["boss"].as_array().into_iter().flatten() {
        let (sid, raw, phase, battle, checkpoint, receipt, best): (
            u32,
            String,
            String,
            i64,
            String,
            String,
            Vec<(i32, String)>,
        ) = serde_json::from_value(r.clone())?;
        let info = pb::BossRushInfo::decode(STANDARD.decode(raw)?.as_slice())?;
        anyhow::ensure!(info.season_id == sid, "BossRush season mismatch");
        let run = Run {
            info,
            phase,
            battle,
            checkpoint: STANDARD.decode(checkpoint)?,
            receipt: STANDARD.decode(receipt)?,
        };
        pb::BossRushStageBattleInfo::decode(run.checkpoint.as_slice())?;
        run.save(tx, uid).await?;
        for (stage, raw) in best {
            let b = STANDARD.decode(raw)?;
            let parsed = pb::BossRushStageInfo::decode(b.as_slice())?;
            anyhow::ensure!(parsed.stage_index == stage, "BossRush best stage mismatch");
            sqlx::query("INSERT INTO of_native_boss_best VALUES($1,$2,$3,$4)")
                .bind(uid)
                .bind(i64::from(sid))
                .bind(stage)
                .bind(b)
                .execute(&mut **tx)
                .await?;
        }
    }
    for r in v["boss_claims"].as_array().into_iter().flatten() {
        let (sys, key): (String, String) = serde_json::from_value(r.clone())?;
        board::claim(tx, uid, &sys, &key).await?;
    }
    Ok(())
}
struct Run {
    info: pb::BossRushInfo,
    phase: String,
    battle: i64,
    checkpoint: Vec<u8>,
    receipt: Vec<u8>,
}
fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
fn bad(code: i32) -> Vec<u8> {
    pb::CharacterDeadRsp { status: code }.encode_to_vec()
}
impl Run {
    async fn load(tx: &mut Tx<'_>, uid: i64, sid: u32, c: &Season, t: i64) -> Result<Option<Self>> {
        let raw:Option<(Vec<u8>,String,i64,Vec<u8>,Vec<u8>)>=sqlx::query_as("SELECT info,phase,battle,checkpoint,receipt FROM of_native_boss_runs WHERE uid=$1 AND season=$2").bind(uid).bind(i64::from(sid)).fetch_optional(&mut **tx).await?;
        if let Some((b, phase, battle, checkpoint, receipt)) = raw {
            let mut r = Self {
                info: pb::BossRushInfo::decode(b.as_slice())?,
                phase,
                battle,
                checkpoint,
                receipt,
            };
            if r.info.season_id != sid || !c.align(&mut r.info) {
                return Ok(None);
            }
            if r.info.challenge_end_time != 0
                && (t / 1000 >= r.info.challenge_end_time || t < c.start)
            {
                r.finish(tx, uid, c).await?;
                r.save(tx, uid).await?;
            }
            return Ok(Some(r));
        }
        let info = pb::BossRushInfo {
            season_id: sid,
            current_stage_index: -1,
            start_time: c.start,
            end_time: c.end,
            show_rank_time: c.show,
            stage_infos: (0..c.courses.len())
                .map(|i| pb::BossRushStageInfo {
                    stage_index: i as i32,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let r = Self {
            info,
            phase: String::new(),
            battle: 0,
            checkpoint: vec![],
            receipt: vec![],
        };
        r.save(tx, uid).await?;
        Ok(Some(r))
    }
    async fn save(&self, tx: &mut Tx<'_>, uid: i64) -> Result<()> {
        let info = &self.info;
        let projection: u64 = info
            .stage_infos
            .iter()
            .map(|v| v.best_score.max(v.total_score))
            .sum();
        sqlx::query("INSERT INTO of_native_boss_runs VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT(uid,season) DO UPDATE SET info=excluded.info,phase=excluded.phase,battle=excluded.battle,checkpoint=excluded.checkpoint,receipt=excluded.receipt,best=excluded.best,potential=excluded.potential,ends=excluded.ends")
      .bind(uid).bind(i64::from(info.season_id)).bind(info.encode_to_vec()).bind(&self.phase).bind(self.battle).bind(&self.checkpoint).bind(&self.receipt).bind(i64::try_from(info.best_total_score)?).bind(i64::try_from(projection)?).bind(info.challenge_end_time).execute(&mut **tx).await?;
        Ok(())
    }
    fn finish_scores(&mut self) -> Vec<pb::BossRushStageInfo> {
        let info = &mut self.info;
        let mut records = Vec::new();
        for stage in &mut info.stage_infos {
            if stage.total_score > stage.best_score {
                stage.best_score = stage.total_score;
                records.push(stage.clone());
            }
            stage.total_score = 0;
            stage.total_damage_hp = 0;
            stage.total_consume_time = 0;
            stage.teams.clear();
        }
        info.best_total_score = info.stage_infos.iter().map(|v| v.best_score).sum();
        info.used_characters.clear();
        info.challenge_end_time = 0;
        info.current_stage_index = -1;
        self.phase = "idle".into();
        records
    }
    async fn finish(&mut self, tx: &mut Tx<'_>, uid: i64, cfg: &Season) -> Result<()> {
        for stage in self.finish_scores() {
            sqlx::query("INSERT INTO of_native_boss_best VALUES($1,$2,$3,$4) ON CONFLICT(uid,season,stage) DO UPDATE SET data=excluded.data")
                .bind(uid)
                .bind(i64::from(self.info.season_id))
                .bind(stage.stage_index)
                .bind(stage.encode_to_vec())
                .execute(&mut **tx)
                .await?;
        }
        let info = &self.info;
        let keys: Vec<_> = cfg.goals.keys().copied().map(i64::from).collect();
        if info.best_total_score > 0 {
            sqlx::query("INSERT INTO of_native_econ_achievements AS a(uid,achievement,count) SELECT $1,unnest($2::bigint[]),$3 ON CONFLICT(uid,achievement) DO UPDATE SET count=greatest(a.count,excluded.count)").bind(uid).bind(keys).bind(i64::try_from(info.best_total_score)?).execute(&mut **tx).await?;
        }
        Ok(())
    }
}
async fn recover(tx: &mut Tx<'_>, uid: i64, c: &Season, t: i64, frames: &mut Frames) -> Result<()> {
    if c.cost == 0 || c.stock == 0 {
        return Ok(());
    }
    let day = &crate::economy::calendar::format(t / 1000 + 10800)[..10];
    let key = format!("{}:{day}", c.cost);
    let fresh = sqlx::query(
        "INSERT INTO of_native_boss_claims VALUES($1,'ticket',$2) ON CONFLICT DO NOTHING",
    )
    .bind(uid)
    .bind(key)
    .execute(&mut **tx)
    .await?
    .rows_affected()
        > 0;
    if fresh {
        let mut trade =
            crate::economy::payments::Trade::load(tx, uid, &[i64::from(c.cost)]).await?;
        let n = c.stock - trade.balance(c.cost);
        if n > 0 {
            trade
                .change(c.cost, n)
                .map_err(|n| anyhow::anyhow!("invalid Boss Rush ticket {n}"))?;
            frames.push((1400, 0, trade.save(tx, uid).await?.encode_to_vec()));
        }
    }
    Ok(())
}
impl Catalog {
    pub(super) async fn boss(&self, db: &PgPool, s: &Scene, p: &Peer, q: &Packet) -> Result<bool> {
        let uid = i64::from(p.player.uid);
        let mut tx = db.begin().await?;
        let (level, world, session, fresh): (i32, i32, i64, bool) = sqlx::query_as(
            "SELECT level,coalesce(world_selected,0),coalesce(economic_session,epoch),main_snapshot IS NULL
             FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE",
        )
        .bind(uid)
        .bind(p.player.epoch)
        .fetch_one(&mut *tx)
        .await?;
        let mut frames = Vec::new();
        let receipt =
            (q.msg_id == 2717).then(|| crate::economy::payments::Receipt::new(uid, session, q));
        if let Some(prior) = &receipt {
            if let Some(b) = prior.prior(&mut tx).await? {
                p.send(q.msg_id + 1, q.packet_id, b.into())?;
                return Ok(true);
            }
        }
        let t = now();
        let reply = if matches!(q.msg_id, 2711 | 2713) {
            self.boss_board(&mut tx, s, p, q, t).await?
        } else {
            let wanted = match q.msg_id {
                2701 => pb::BossRushInfoReq::decode(q.body.clone())?.season_id,
                2703 => pb::BossRushStartChallengeReq::decode(q.body.clone())?.season_id,
                2705 => pb::BossRushEnterStageReq::decode(q.body.clone())?.season_id,
                2707 => pb::BossRushStartBattleReq::decode(q.body.clone())?.season_id,
                2709 => pb::BossRushLeaveStageReq::decode(q.body.clone())?.season_id,
                2715 => pb::BossRushTerminateChallengeReq::decode(q.body.clone())?.season_id,
                2717 => pb::BossRushQuestRewardReq::decode(q.body.clone())?.season_id,
                _ => unreachable!(),
            };
            let current = if q.msg_id == 2701 && wanted == 0 {
                self.boss_config
                    .0
                    .iter()
                    .find(|(_, c)| (c.start..c.end).contains(&t))
                    .map(|(&id, s)| (id, s))
            } else {
                self.boss_config.0.get(&wanted).map(|s| (wanted, s))
            };
            let reply = if let Some((sid, c)) = current {
                let Some(mut run) = Run::load(&mut tx, uid, sid, c, t).await? else {
                    p.send(q.msg_id + 1, q.packet_id, bad(12).into())?;
                    return Ok(true);
                };
                self.boss_move(
                    &mut tx,
                    p,
                    q,
                    &mut run,
                    c,
                    t,
                    level as u32,
                    world as u32,
                    fresh,
                    &mut frames,
                )
                .await?
            } else {
                bad(if wanted == 0 && q.msg_id == 2701 {
                    1
                } else if matches!(q.msg_id, 2705 | 2707) {
                    471
                } else {
                    12
                })
            };
            if q.msg_id == 2701 {
                self.boss_letters(&mut tx, uid, t, world as u32, level as u32, &mut frames)
                    .await?;
            }
            reply
        };
        if let Some(r) = receipt
            .filter(|_| pb::CharacterDeadRsp::decode(reply.as_slice()).is_ok_and(|v| v.status == 1))
        {
            r.save(&mut tx, &reply).await?;
        }
        tx.commit().await?;
        for (id, pid, raw) in frames {
            p.send(id, pid, raw.into())?;
        }
        p.send(q.msg_id + 1, q.packet_id, reply.into())?;
        Ok(true)
    }
    #[allow(clippy::too_many_arguments)]
    async fn boss_move(
        &self,
        tx: &mut Tx<'_>,
        p: &Peer,
        q: &Packet,
        run: &mut Run,
        c: &Season,
        t: i64,
        level: u32,
        world: u32,
        fresh: bool,
        frames: &mut Frames,
    ) -> Result<Vec<u8>> {
        let uid = i64::from(p.player.uid);
        let sid = run.info.season_id;
        let active = run.info.challenge_end_time != 0
            && (0..c.courses.len() as i32).contains(&run.info.current_stage_index);
        let index = run.info.current_stage_index as usize;
        // A reconnect can resume a saved checkpoint without sending a new
        // 2705. Keep the run intact until a compatible session resumes it.
        if active && matches!(q.msg_id, 2707 | 2709)
            && matches!(run.phase.as_str(), "entered" | "fighting")
            && run.info.stage_infos.get(index).and_then(|s| s.teams.last())
                .is_some_and(|team| team.characters.iter()
                    .any(|&id| !crate::profile::roster::available(id, &p.resource_version)))
        {
            return Ok(bad(470));
        }
        let mut changed = true;
        let result = match q.msg_id {
            2701 => {
                if (run.info.start_time..run.info.end_time).contains(&t) {
                    recover(tx, uid, c, t, frames).await?;
                }
                let mut info = run.info.clone();
                info.total_rank_ratio = if info.best_total_score > 0 {
                    board::ratio(tx, uid, sid, c, t).await?
                } else {
                    0
                };
                changed = false;
                pb::BossRushInfoRsp {
                    status: 1,
                    info: Some(info),
                }
                .encode_to_vec()
            }
            2703 => {
                let r = pb::BossRushStartChallengeReq::decode(q.body.clone())?;
                let Some(st) = c.courses.get(r.stage_index as usize) else {
                    return Ok(bad(12));
                };
                if !(run.info.start_time..run.info.end_time).contains(&t)
                    || (t + 28800000) / 86400000 - (run.info.start_time + 28800000) / 86400000 + 1
                        < i64::from(st.day)
                {
                    return Ok(bad(310));
                }
                let Some(d) = self.stages.get(&st.did) else {
                    return Ok(bad(310));
                };
                if level < d.level {
                    return Ok(bad(3));
                }
                if run.info.challenge_end_time > 0 {
                    if run.info.current_stage_index != r.stage_index {
                        return Ok(bad(470));
                    }
                } else {
                    recover(tx, uid, c, t, frames).await?;
                    if c.cost != 0 {
                        match crate::economy::payments::pay(tx, uid, &[(c.cost, 1)].into()).await? {
                            Ok(pack) => frames.push((1400, 0, pack.encode_to_vec())),
                            Err(code) => return Ok(bad(code)),
                        }
                    }
                    run.info.current_stage_index = r.stage_index;
                    run.info.challenge_end_time = (t / 1000 + c.duration).min(run.info.end_time / 1000);
                    run.info.used_characters.clear();
                    run.phase = "ready".into();
                    run.checkpoint.clear();
                    run.receipt.clear();
                }
                pb::BossRushStartChallengeRsp {
                    status: 1,
                    season_id: sid,
                    stage_info: Some(run.info.stage_infos[r.stage_index as usize].clone()),
                }
                .encode_to_vec()
            }
            2705 => {
                let r = pb::BossRushEnterStageReq::decode(q.body.clone())?;
                if r.characters.iter().any(|&id| !crate::profile::roster::available(id, &p.resource_version)) {
                    return Ok(bad(3));
                }
                if !active {
                    return Ok(bad(471));
                };
                let stage = &mut run.info.stage_infos[index];
                if matches!(run.phase.as_str(), "entered" | "fighting") {
                    if stage
                        .teams
                        .last()
                        .is_none_or(|v| v.characters != r.characters)
                    {
                        return Ok(bad(470));
                    }
                } else {
                    let cap = self.stages[&c.courses[index].did].max_members;
                    let roster = crate::economy::gear::roster(tx, uid, fresh).await?;
                    if r.characters.is_empty()
                        || r.characters.len() > cap as usize
                        || r.characters.iter().collect::<HashSet<_>>().len() != r.characters.len()
                        || r.characters.iter().any(|n| !roster.contains_key(n))
                    {
                        return Ok(bad(3));
                    }
                    if r.characters
                        .iter()
                        .any(|n| run.info.used_characters.contains(n))
                    {
                        return Ok(bad(1727));
                    }
                    stage.teams.push(pb::BossRushSeasonDetailStageTeam {
                        characters: r.characters.clone(),
                        ..Default::default()
                    });
                    run.info.used_characters.extend(r.characters);
                    run.phase = "entered".into();
                    run.receipt.clear();
                }
                let saved = pb::BossRushStageBattleInfo::decode(run.checkpoint.as_slice())?;
                let snap = c.courses[index].checkpoint(stage, saved);
                run.checkpoint = snap.encode_to_vec();
                pb::BossRushEnterStageRsp {
                    status: 1,
                    season_id: sid,
                    battle_info: Some(snap),
                }
                .encode_to_vec()
            }
            2707 => {
                if !active || !matches!(run.phase.as_str(), "entered" | "fighting") {
                    return Ok(bad(471));
                }
                if run.phase == "entered" {
                    run.battle = t;
                    run.phase = "fighting".into();
                }
                pb::BossRushStartBattleRsp {
                    status: 1,
                    season_id: sid,
                    stage_index: index as i32,
                    battle_start_time: run.battle,
                }
                .encode_to_vec()
            }
            2709 => {
                let r = pb::BossRushLeaveStageReq::decode(q.body.clone())?;
                let signature = Sha256::digest(r.encode_to_vec());
                if run.receipt.starts_with(&signature) {
                    return Ok(run.receipt[32..].to_vec());
                }
                if !active || run.phase != "fighting" {
                    return Ok(bad(471));
                }
                let stage = &mut run.info.stage_infos[index];
                let cfg = &c.courses[index];
                let cleared = match cfg.settle_team(
                    stage,
                    r,
                    t.saturating_sub(run.battle),
                    self.stages[&cfg.did].fight_ms,
                    &mut run.checkpoint,
                ) {
                    Ok(cleared) => cleared,
                    Err(code) => return Ok(bad(code)),
                };
                if cleared {
                    run.finish(tx, uid, c).await?;
                } else {
                    run.phase = "ready".into();
                }
                run.save(tx, uid).await?;
                let rsp = pb::BossRushLeaveStageRsp {
                    status: 1,
                    stage_best_score: run.info.stage_infos[index].best_score,
                    best_total_score: run.info.best_total_score,
                    total_rank_ratio: board::ratio(tx, uid, sid, c, t).await?,
                }
                .encode_to_vec();
                run.receipt = signature.to_vec();
                run.receipt.extend(&rsp);
                rsp
            }
            2715 => {
                if active {
                    run.finish(tx, uid, c).await?;
                } else if run.phase != "idle" {
                    return Ok(bad(471));
                }
                pb::BossRushTerminateChallengeRsp {
                    status: 1,
                    season_id: sid,
                }
                .encode_to_vec()
            }
            2717 => {
                let r = pb::BossRushQuestRewardReq::decode(q.body.clone())?;
                let Some(&(target, reward)) = c.goals.get(&r.achieve_id).filter(|(g, _)| *g > 0)
                else {
                    return Ok(bad(12));
                };
                if run.info.best_total_score < target {
                    return Ok(bad(2));
                }
                let amounts = self.rewards(reward, world, level);
                if amounts.is_empty() {
                    return Ok(bad(12));
                }
                if !board::claim(tx, uid, "quest", &format!("{sid}:{}", r.achieve_id)).await? {
                    return Ok(bad(207));
                }
                let (rewards, f) = match crate::economy::activity_rewards(tx, uid, &amounts).await?
                {
                    Ok(r) => r,
                    Err(code) => {
                        sqlx::query("DELETE FROM of_native_boss_claims WHERE uid=$1 AND system='quest' AND key=$2").bind(uid).bind(format!("{sid}:{}",r.achieve_id)).execute(&mut **tx).await?;
                        return Ok(bad(code));
                    }
                };
                frames.extend(f);
                changed = false;
                pb::BossRushQuestRewardRsp {
                    status: 1,
                    season_id: sid,
                    achieve_id: r.achieve_id,
                    rewards,
                }
                .encode_to_vec()
            }
            _ => unreachable!(),
        };
        if changed {
            run.save(tx, uid).await?
        }
        Ok(result)
    }
}
