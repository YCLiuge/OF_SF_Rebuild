//! Seasonal dungeon metadata, per-role visits and server-timed scores.
use super::*;
use serde_json::Value;
use std::collections::BTreeMap;
pub(super) mod boards;
mod progress;
pub(crate) mod titles;
type Clock = (i32, i64, Option<i64>, Option<i64>);
struct Map {
    double: bool,
    challenge: bool,
}
struct Goal {
    kind: u32,
    params: Vec<u32>,
    target: u32,
    reward: u32,
}
struct Season {
    start: i64,
    end: i64,
    stages: BTreeMap<u32, Map>,
    goals: BTreeMap<u32, Goal>,
}
impl Season {
    fn active(&self) -> bool {
        let n = stamp() + 28800;
        (self.start..=self.end).contains(&n)
    }
}
impl Map {
    fn permits(&self, m: i32) -> bool {
        (0..4).contains(&m) && (m == 3) == self.challenge
    }
}
pub(super) struct Abyss {
    seasons: BTreeMap<u32, Season>,
    lookup: HashMap<u32, u32>,
}
impl Abyss {
    pub(super) fn load(root: &Path, goals: &HashMap<u32, Value>) -> Result<Self> {
        let read = |k: &str| catalog::rows(root, "Abyss", k);
        let stages = read("abyss_stage")?
            .into_iter()
            .map(|v| (catalog::num(&v, "i_d"), v))
            .collect::<HashMap<_, _>>();
        let rules = read("season_achieve")?
            .into_iter()
            .map(|v| (catalog::num(&v, "i_d"), v))
            .collect::<HashMap<_, _>>();
        let mut a = Self {
            seasons: Default::default(),
            lookup: Default::default(),
        };
        let parse = |v: &Value, f: i64| -> Result<i64> {
            if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
                crate::economy::calendar::parse(s).context("invalid abyss season time")
            } else {
                Ok(f)
            }
        };
        for row in read("abyss_season")? {
            let sid = catalog::num(&row, "i_d");
            let mut season = Season {
                start: parse(&row["start_time"], 0)?,
                end: parse(&row["end_time"], i64::MAX)?,
                stages: Default::default(),
                goals: Default::default(),
            };
            let group = &stages[&catalog::num(&row, "season_stage")];
            for m in group["abyss_stage_group_info"]
                .as_array()
                .context("abyss stages")?
            {
                let id = catalog::num(m, "dungeon_i_d");
                let flag = |k: &str| {
                    m[k].as_bool()
                        .unwrap_or_else(|| m[k].as_i64().unwrap_or(0) != 0)
                };
                season.stages.insert(
                    id,
                    Map {
                        double: flag("is_double_team"),
                        challenge: flag("is_challenge_dungeon"),
                    },
                );
                a.lookup.insert(id, sid);
            }
            let group = &rules[&catalog::num(&row, "season_achieve")];
            for g in group["season_achieve_group_info"]
                .as_array()
                .context("abyss goals")?
            {
                let id = catalog::num(g, "achieve_i_d");
                if let Some(r) = goals.get(&id) {
                    season.goals.insert(
                        id,
                        Goal {
                            kind: catalog::num(r, "new_achieve_condition"),
                            params: r["param"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|n| n.as_u64().map(|n| n as u32))
                                .collect(),
                            target: catalog::num(r, "count_param"),
                            reward: catalog::num(g, "reward_i_d"),
                        },
                    );
                }
            }
            a.seasons.insert(sid, season);
        }
        Ok(a)
    }
    fn map(&self, did: u32) -> Option<(&Season, &Map)> {
        let sid = self.lookup.get(&did)?;
        let season = self.seasons.get(sid)?;
        season.active().then(|| (season, &season.stages[&did]))
    }
    pub(super) fn enterable(&self, did: u32) -> Option<bool> {
        self.map(did).map(|(s, _)| s.start != 0)
    }
}
async fn slots(tx: &mut Tx<'_>, uid: i64, did: u32, mode: i32) -> Result<BTreeMap<i32, pb::Team>> {
    let rows: Vec<(i32, Vec<u8>)> = sqlx::query_as(
        "SELECT slot,team FROM of_native_abyss_teams WHERE uid=$1 AND did=$2 AND mode=$3",
    )
    .bind(uid)
    .bind(i64::from(did))
    .bind(mode)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|(i, b)| Ok((i, pb::Team::decode(b.as_slice())?)))
        .collect()
}
async fn clock(tx: &mut Tx<'_>, uid: i64, did: u32, visit: u32) -> Result<Option<Clock>> {
    Ok(sqlx::query_as("SELECT mode,started,half,elapsed FROM of_native_dungeon_clock WHERE uid=$1 AND did=$2 AND visit=$3").bind(uid).bind(i64::from(did)).bind(i64::from(visit)).fetch_optional(&mut **tx).await?)
}
fn entry_team(d: &pb::DungeonData) -> pb::Team {
    pb::Team {
        char1: d.char1,
        char2: d.char2,
        char3: d.char3,
    }
}
pub(super) async fn used_team(tx: &mut Tx<'_>, uid: i64, d: &pb::DungeonData) -> Result<pb::Team> {
    let raw:Option<Vec<u8>>=sqlx::query_scalar("SELECT t.team FROM of_native_dungeon_clock c JOIN of_native_abyss_teams t ON (t.uid,t.did,t.mode)=(c.uid,c.did,c.mode) AND t.slot=1 WHERE c.uid=$1 AND c.did=$2 AND c.visit=$3 AND c.half<0").bind(uid).bind(i64::from(d.dungeon_id)).bind(i64::from(d.enter_times)).fetch_optional(&mut **tx).await?;
    Ok(raw
        .as_deref()
        .map(pb::Team::decode)
        .transpose()?
        .unwrap_or_else(|| entry_team(d)))
}
fn team_ids(t: pb::Team) -> Vec<u32> {
    [t.char1, t.char2, t.char3]
        .into_iter()
        .filter(|id| *id != 0)
        .collect()
}
fn overlap(a: pb::Team, b: pb::Team) -> bool {
    [a.char1, a.char2, a.char3]
        .into_iter()
        .any(|id| id != 0 && [b.char1, b.char2, b.char3].contains(&id))
}
fn valid_start(first: pb::Team, saved: &BTreeMap<i32, pb::Team>, double: bool, label: &str) -> bool {
    // The first team can come directly from DungeonEnter even when only
    // the lower half has been saved. Check the actual pair before timing.
    valid_squad(first, label)
        && saved.get(&0).is_none_or(|t| *t == first)
        && saved.values().all(|&team| valid_squad(team, label))
        && (!double || saved.get(&1).is_some_and(|&second| !overlap(first, second)))
}

#[test]
fn upper_team_from_entry_must_fit_both_saved_slots() {
    let first = pb::Team { char1: 101001, char2: 101002, char3: 0 };
    let mut saved = BTreeMap::new();
    assert!(valid_start(first, &saved, false, ""));
    assert!(!valid_start(first, &saved, true, ""));
    saved.insert(1, pb::Team { char1: 101003, char2: 0, char3: 101002 });
    assert!(!valid_start(first, &saved, true, ""));
    saved.get_mut(&1).unwrap().char3 = 0;
    assert!(valid_start(first, &saved, true, ""));
    saved.insert(0, first);
    assert!(valid_start(first, &saved, true, ""));
    assert!(!valid_start(pb::Team { char2: 0, ..first }, &saved, true, ""));
}
fn stars(timers: [u32; 3], elapsed: i64) -> u32 {
    timers
        .into_iter()
        .enumerate()
        .filter(|(_, s)| elapsed < 1000 * i64::from(*s))
        .map(|(i, _)| i as u32 + 1)
        .max()
        .unwrap_or(0)
}
impl Catalog {
    pub(super) async fn scored(
        &self,
        tx: &mut Tx<'_>,
        uid: i64,
        d: &pb::DungeonData,
        frames: &mut Frames,
    ) -> Result<()> {
        let did = d.dungeon_id;
        let Some((mode, _, _, Some(elapsed))) = clock(tx, uid, did, d.enter_times).await? else {
            return Ok(());
        };
        let counted:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_dungeon_facts WHERE uid=$1 AND did=$2 AND kind='finish' AND point=$3 AND template=0)").bind(uid).bind(i64::from(did)).bind(i64::from(d.enter_times)).fetch_one(&mut **tx).await?;
        if !counted {
            return Ok(());
        }
        let Some((season, _)) = self.abyss.map(did) else {
            return Ok(());
        };
        let sid = self.abyss.lookup[&did];
        let pairs = slots(tx, uid, did, mode).await?;
        let first = entry_team(d);
        let second = pairs.get(&1).map(Message::encode_to_vec);
        let changed = sqlx::query("INSERT INTO of_native_abyss_scores AS s(uid,season,mode,did,elapsed,stars,first_team,second_team) VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(uid,season,mode,did) DO UPDATE SET elapsed=excluded.elapsed,stars=excluded.stars,first_team=excluded.first_team,second_team=excluded.second_team WHERE s.elapsed NOT BETWEEN 1 AND 4294967295 OR excluded.elapsed<s.elapsed")
      .bind(uid).bind(i64::from(sid)).bind(mode).bind(i64::from(did)).bind(elapsed).bind(stars(self.stages[&did].timers,elapsed) as i32).bind(first.encode_to_vec()).bind(second).execute(&mut **tx).await?.rows_affected();
        sqlx::query("INSERT INTO of_native_dungeon_best AS s VALUES($1,$2,$3) ON CONFLICT(uid,did) DO UPDATE SET elapsed=least(s.elapsed,excluded.elapsed)").bind(uid).bind(i64::from(did)).bind(elapsed).execute(&mut **tx).await?;
        if changed != 0 && mode != pb::AbyssRankType::Challenge as i32 {
            let evaluation = progress::Evaluation::load(tx, uid, sid, season).await?;
            progress::notice(frames, evaluation.score_goals(season));
        }
        Ok(())
    }
    pub(super) async fn abyss_command(
        &self,
        db: &PgPool,
        s: &Scene,
        p: &Peer,
        q: &Packet,
    ) -> Result<bool> {
        let uid = i64::from(p.player.uid);
        let mut tx = db.begin().await?;
        // Imported accounts also have economy roots. Their original characters
        // can live solely in main_snapshot, just as on normal dungeon entry.
        let (level, world, session, fresh): (i32, i32, i64, bool) = sqlx::query_as(
            "SELECT level,coalesce(world_selected,0),coalesce(economic_session,epoch),main_snapshot IS NULL
             FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE",
        )
        .bind(uid)
        .bind(p.player.epoch)
        .fetch_one(&mut *tx)
        .await?;
        let active = s.dungeon(p);
        let mut frames = vec![];
        let mut switch = None;
        let receipt =
            (q.msg_id == 2113).then(|| crate::economy::payments::Receipt::new(uid, session, q));
        if let Some(r) = &receipt {
            if let Some(raw) = r.prior(&mut tx).await? {
                p.send(q.msg_id + 1, q.packet_id, raw.into())?;
                return Ok(true);
            }
        }
        let result = match q.msg_id {
            2115 => {
                let r = pb::AbyssTeamUpdateReq::decode(q.body.clone())?;
                let Some((_, m)) = self
                    .abyss
                    .map(r.dungeon_id)
                    .filter(|(_, m)| m.permits(r.bonus_type))
                else {
                    fail(p, q, 302)?;
                    return Ok(true);
                };
                let t = r.abyss_team.unwrap_or_default();
                let ids = team_ids(t);
                let other = slots(&mut tx, uid, r.dungeon_id, r.bonus_type).await?;
                let roster = crate::economy::gear::roster(&mut tx, uid, fresh).await?;
                if r.team_index > u32::from(m.double)
                    || !valid_squad(t, &p.resource_version)
                    || ids.iter().any(|id| !roster.contains_key(id))
                    || other
                        .get(&(1_i64 - i64::from(r.team_index)).try_into().unwrap_or(-1))
                        .is_some_and(|&v| overlap(v, t))
                {
                    fail(p, q, 3)?;
                    return Ok(true);
                }
                if active == Some(r.dungeon_id) {
                    let d = data(&mut tx, uid, r.dungeon_id).await?;
                    if clock(&mut tx, uid, r.dungeon_id, d.enter_times)
                        .await?
                        .is_some()
                    {
                        fail(p, q, 3)?;
                        return Ok(true);
                    }
                }
                sqlx::query("INSERT INTO of_native_abyss_teams VALUES($1,$2,$3,$4,$5) ON CONFLICT(uid,did,mode,slot) DO UPDATE SET team=excluded.team").bind(uid).bind(i64::from(r.dungeon_id)).bind(r.bonus_type).bind(r.team_index as i32).bind(t.encode_to_vec()).execute(&mut *tx).await?;
                pb::AbyssTeamUpdateRsp { status: 1 }.encode_to_vec()
            }
            2117 | 1347 => {
                let Some(did) = active else {
                    fail(p, q, if q.msg_id == 1347 { 305 } else { 3 })?;
                    return Ok(true);
                };
                let d = data(&mut tx, uid, did).await?;
                let c = clock(&mut tx, uid, did, d.enter_times).await?;
                if q.msg_id == 2117 {
                    let r = pb::AbyssTeamSwitchReq::decode(q.body.clone())?;
                    let Some((mode, _, Some(half), None)) = c.filter(|v| v.0 == r.bonus_type)
                    else {
                        fail(p, q, 3)?;
                        return Ok(true);
                    };
                    let Some(second) = slots(&mut tx, uid, did, mode).await?.remove(&1) else {
                        fail(p, q, 3)?;
                        return Ok(true);
                    };
                    if !valid_squad(second, &p.resource_version) {
                        fail(p, q, 3)?;
                        return Ok(true);
                    }
                    if half > 0 {
                        sqlx::query(
                            "UPDATE of_native_dungeon_clock SET half=-half WHERE uid=$1 AND did=$2",
                        )
                        .bind(uid)
                        .bind(i64::from(did))
                        .execute(&mut *tx)
                        .await?;
                    }
                    let mut main = pb::PlayerMainDataRsp {
                        team: Some(second),
                        ..Default::default()
                    };
                    let roster = crate::economy::gear::roster(&mut tx, uid, fresh).await?;
                    if team_ids(second).iter().any(|id| !roster.contains_key(id)) {
                        fail(p, q, 3)?;
                        return Ok(true);
                    }
                    main.characters = roster.into_values().collect();
                    let gear = crate::economy::gear::team_inventory(&mut tx, uid, &main).await?;
                    let mut team = Scene::appearance(&main, &gear).team.unwrap_or_default();
                    life::enter(&mut tx, uid, did, d.enter_times, &mut team).await?;
                    // Both halves use the scene's authored Born poses. A repeated switch
                    // should return the current lead position after the player has moved.
                    self.stages[&did].place_team(&mut team);
                    if half < 0 {
                        if let (Some(lead), Some(current)) = (team.char1.as_mut(), s.dungeon_lead(p)) {
                            lead.pos = current.pos;
                            lead.rot = current.rot;
                        }
                    }
                    switch = Some((did, team.clone()));
                    pb::AbyssTeamSwitchRsp {
                        status: 1,
                        team: Some(team),
                    }
                    .encode_to_vec()
                } else {
                    let r = pb::DungeonOperateReq::decode(q.body.clone())?;
                    let stage = &self.stages[&did];
                    let map = self.abyss.map(did);
                    if map.map_or(r.bonus_type != 0, |(_, m)| !m.permits(r.bonus_type)) {
                        fail(p, q, 3)?;
                        return Ok(true);
                    }
                    if stage.mission == 8 && map.is_none() {
                        fail(p, q, 302)?;
                        return Ok(true);
                    }
                    let double = map.is_some_and(|(_, m)| m.double);
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)?
                        .as_millis() as i64;
                    let mut rsp = pb::DungeonOperateRsp {
                        status: 1,
                        ..Default::default()
                    };
                    if r.operate_type == 0 {
                        if let Some(v) = c {
                            if v.0 != r.bonus_type || v.3.is_some() {
                                fail(p, q, 3)?;
                                return Ok(true);
                            }
                        } else {
                            let pair = slots(&mut tx, uid, did, r.bonus_type).await?;
                            if !valid_start(entry_team(&d), &pair, double, &p.resource_version) {
                                fail(p, q, 3)?;
                                return Ok(true);
                            }
                            sqlx::query("INSERT INTO of_native_dungeon_clock VALUES($1,$2,$3,$4,$5,NULL,NULL) ON CONFLICT(uid,did) DO UPDATE SET visit=excluded.visit,mode=excluded.mode,started=excluded.started,half=NULL,elapsed=NULL").bind(uid).bind(i64::from(did)).bind(i64::from(d.enter_times)).bind(r.bonus_type).bind(now).execute(&mut *tx).await?;
                        }
                    } else if let Some((_, start, half, previous)) =
                        c.filter(|v| r.operate_type == 1 && v.0 == r.bonus_type)
                    {
                        let mut elapsed = previous.unwrap_or((now - start).max(1));
                        if elapsed > i64::from(u32::MAX) {
                            fail(p, q, 3)?;
                            return Ok(true);
                        }
                        let first = double && half.is_none();
                        if first {
                            sqlx::query("UPDATE of_native_dungeon_clock SET half=$3 WHERE uid=$1 AND did=$2").bind(uid).bind(i64::from(did)).bind(elapsed).execute(&mut *tx).await?;
                        } else if double && half.is_some_and(|n| n > 0) {
                            elapsed = half.unwrap();
                        } else {
                            if previous.is_none() {
                                sqlx::query("UPDATE of_native_dungeon_clock SET elapsed=$3 WHERE uid=$1 AND did=$2").bind(uid).bind(i64::from(did)).bind(elapsed).execute(&mut *tx).await?;
                            }
                            rsp.star = stars(stage.timers, elapsed);
                            self.scored(&mut tx, uid, &d, &mut frames).await?;
                        }
                        rsp.consume_time = elapsed as u64;
                    } else {
                        fail(p, q, 3)?;
                        return Ok(true);
                    }
                    rsp.encode_to_vec()
                }
            }
            2111 | 2113 | 2119 | 2661 => {
                self.abyss_board(&mut tx, s, p, q, world as u32, level as u32, &mut frames)
                    .await?
            }
            _ => unreachable!(),
        };
        if let Some(r) = receipt.filter(|_| pb::CharacterDeadRsp::decode(result.as_slice()).is_ok_and(|v|v.status==1)) {
            r.save(&mut tx, &result).await?;
        }
        tx.commit().await?;
        if let Some((did, team)) = switch {
            s.start_instance(p, did, team)?;
        }
        for (id, pid, raw) in frames {
            p.send(id, pid, raw.into())?;
        }
        p.send(q.msg_id + 1, q.packet_id, result.into())?;
        Ok(true)
    }
}
