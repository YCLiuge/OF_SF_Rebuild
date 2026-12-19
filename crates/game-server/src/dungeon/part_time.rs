//! Five national daily job cards. Day and week boundaries are 05:00 Asia/Shanghai.
use super::*;
use crate::economy::payments::Receipt;
use std::sync::{atomic::Ordering, OnceLock};
const IDS: [u32; 5] = [500103, 500108, 500110, 500101, 500114];
const KINDS: [u32; 5] = [80, 61, 63, 86, 46];
type DbResult<T> = std::result::Result<T, sqlx::Error>;
struct Definition {
    goal: u32,
    target: u32,
    reward: u32,
}
struct Rules {
    cards: Vec<Definition>,
    tiers: [(u32, u32, u32); 3],
}
static CONFIG: OnceLock<Rules> = OnceLock::new();
fn err(s: impl ToString) -> sqlx::Error {
    sqlx::Error::Protocol(s.to_string())
}
fn cfg() -> DbResult<&'static Rules> {
    CONFIG
        .get()
        .ok_or_else(|| err("part-time cards not initialized"))
}
pub(super) fn init(root: &Path) -> Result<()> {
    let quests = catalog::rows(root, "Quest", "quest")?;
    let groups = catalog::rows(root, "Quest", "condition_set_group")?;
    let goals = catalog::rows(root, "Achieve", "achieve")?;
    let mut cards = vec![];
    for &id in &IDS {
        let q = quests
            .iter()
            .find(|v| catalog::num(v, "i_d") == id)
            .context("missing part-time card")?;
        let cond = catalog::num(q, "condition_set_group_i_d");
        let g = groups
            .iter()
            .find(|v| catalog::num(v, "i_d") == cond)
            .context("missing part-time group")?;
        let goal = g["quest_condition_set"][0]["achieve_condition_i_d"][0]
            .as_u64()
            .context("missing part-time condition")? as u32;
        let a = goals
            .iter()
            .find(|r| catalog::num(r, "i_d") == goal)
            .context("missing part-time progress rule")?;
        cards.push(Definition {
            goal,
            target: catalog::num(a, "count_param"),
            reward: catalog::num(q, "reward"),
        });
    }
    let globals = catalog::rows(root, "GlobalConfig", "config")?;
    let mut tiers = [(0, 0, 0); 3];
    for (i, t) in tiers.iter_mut().enumerate() {
        let k = format!("DayFiveQuestBonus{}", i + 1);
        let r = globals
            .iter()
            .find(|v| v["key"].as_str() == Some(&k))
            .context("missing part-time bonus tier")?;
        let get = |j: usize| -> Result<u32> {
            Ok(r["values"][j]
                .as_str()
                .context("invalid part-time tier")?
                .parse()?)
        };
        *t = (get(0)?, get(1)?, get(2)?);
    }
    let _ = CONFIG.set(Rules { cards, tiers });
    Ok(())
}
pub(super) async fn import(tx: &mut Tx<'_>, uid: i64, v: &serde_json::Value) -> Result<()> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    if let Some(s) = v["part_day"].as_str() {
        let d = crate::economy::calendar::parse(s)
            .context("invalid part-time date")?
            .div_euclid(86400);
        sqlx::query("INSERT INTO of_native_part_day VALUES($1,$2)")
            .bind(uid)
            .bind(d)
            .execute(&mut **tx)
            .await?;
    }
    for row in v["part_week"].as_array().into_iter().flatten() {
        let (key, n): (String, i32) = serde_json::from_value(row.clone())?;
        let (w, m) = key
            .split_once(':')
            .context("invalid part-time weekly use")?;
        let w = crate::economy::calendar::parse(w)
            .context("invalid part-time week")?
            .div_euclid(86400);
        sqlx::query("INSERT INTO of_native_part_week VALUES($1,$2,$3,$4)")
            .bind(uid)
            .bind(w)
            .bind(m.parse::<i32>()?)
            .bind(n)
            .execute(&mut **tx)
            .await?;
    }
    let mut rows = vec![];
    for row in v["part_cards"].as_array().into_iter().flatten() {
        let (id, b): (u32, String) = serde_json::from_value(row.clone())?;
        let q = pb::Quest::decode(STANDARD.decode(b)?.as_slice())?;
        anyhow::ensure!(
            q.quest_id == id && IDS.contains(&id),
            "invalid part-time card"
        );
        rows.push(q);
    }
    if !rows.is_empty() {
        save(tx, uid, &rows).await?
    }
    Ok(())
}
fn day(ts: i64) -> i64 {
    (ts + 3 * 3600).div_euclid(86400)
}
fn week(d: i64) -> i64 {
    d - (d + 3).rem_euclid(7)
}
fn tip(v: [u32; 3]) -> pb::DailyQuestBonus {
    pb::DailyQuestBonus {
        bonus1_left: v[0],
        bonus2_left: v[1],
        bonus3_left: v[2],
    }
}
struct Snapshot {
    day: i64,
    left: [u32; 3],
    quests: Vec<pb::Quest>,
}
impl Snapshot {
    fn daily(&self) -> DbResult<pb::DailyQuestBonus> {
        let cfg = cfg()?;
        Ok(tip(cfg.tiers.map(|(multiple, _, _)| {
            self.quests
                .iter()
                .filter(|q| q.status != 3 && q.bonus_times == multiple)
                .count() as u32
        })))
    }
    fn notice(&self, rows: Vec<pb::Quest>) -> DbResult<(u32, u32, Vec<u8>)> {
        Ok((
            1718,
            0,
            pb::QuestNotice {
                status: 1,
                quests: rows,
                daily_quest_day_bonus_info: Some(self.daily()?),
                ..Default::default()
            }
            .encode_to_vec(),
        ))
    }
}
async fn save(tx: &mut Tx<'_>, uid: i64, rows: &[pb::Quest]) -> DbResult<()> {
    let keys: Vec<_> = rows.iter().map(|q| i64::from(q.quest_id)).collect();
    let data: Vec<_> = rows.iter().map(Message::encode_to_vec).collect();
    sqlx::query("INSERT INTO of_native_journal_quests SELECT $1,* FROM unnest($2::bigint[],$3::bytea[]) ON CONFLICT(uid,quest) DO UPDATE SET payload=excluded.payload").bind(uid).bind(keys).bind(data).execute(&mut **tx).await?;
    Ok(())
}
async fn snapshot(tx: &mut Tx<'_>, uid: i64, t: i64) -> DbResult<(Snapshot, Frames)> {
    let cfg = cfg()?;
    let previous: Option<i64> =
        sqlx::query_scalar("SELECT day FROM of_native_part_day WHERE uid=$1")
            .bind(uid)
            .fetch_optional(&mut **tx)
            .await?;
    let current = day(t).max(previous.unwrap_or(i64::MIN));
    let reset = Some(current) != previous;
    let w = week(current);
    let used: HashMap<i32, i32> =
        sqlx::query_as("SELECT multiple,used FROM of_native_part_week WHERE uid=$1 AND week=$2")
            .bind(uid)
            .bind(w)
            .fetch_all(&mut **tx)
            .await?
            .into_iter()
            .collect();
    let left = cfg.tiers.map(|(m, cap, _)| {
        cap.saturating_sub(used.get(&(m as i32)).copied().unwrap_or(0).max(0) as u32)
    });
    let mut assigned = vec![];
    if reset {
        for (i, &(m, _, cap)) in cfg.tiers.iter().enumerate() {
            assigned.extend(std::iter::repeat_n(m, left[i].min(cap) as usize));
        }
        sqlx::query("INSERT INTO of_native_part_day VALUES($1,$2) ON CONFLICT(uid) DO UPDATE SET day=excluded.day").bind(uid).bind(current).execute(&mut **tx).await?;
        sqlx::query("DELETE FROM of_native_part_week WHERE uid=$1 AND week<>$2")
            .bind(uid)
            .bind(w)
            .execute(&mut **tx)
            .await?;
    }
    let mut existing = HashMap::new();
    if !reset {
        let ids = IDS.map(i64::from);
        let rows: Vec<Vec<u8>> = sqlx::query_scalar(
            "SELECT payload FROM of_native_journal_quests WHERE uid=$1 AND quest=ANY($2)",
        )
        .bind(uid)
        .bind(&ids[..])
        .fetch_all(&mut **tx)
        .await?;
        for blob in rows {
            let q = pb::Quest::decode(blob.as_slice()).map_err(err)?;
            existing.insert(q.quest_id, q);
        }
    }
    let mut created = vec![];
    let quests = IDS
        .iter()
        .enumerate()
        .map(|(i, &id)| {
            existing.remove(&id).unwrap_or_else(|| {
                let q = pb::Quest {
                    quest_id: id,
                    status: 1,
                    bonus_times: assigned.get(i).copied().unwrap_or(1),
                    conditions: vec![pb::Condition {
                        condition_id: cfg.cards[i].goal,
                        status: 1,
                        progress: 0,
                    }],
                    ..Default::default()
                };
                created.push(q.clone());
                q
            })
        })
        .collect();
    let s = Snapshot {
        day: current,
        left,
        quests,
    };
    let mut frames = vec![];
    if !created.is_empty() {
        save(tx, uid, &created).await?;
        frames.push(s.notice(created)?);
    }
    Ok((s, frames))
}
async fn owner(tx: &mut Tx<'_>, p: &Peer) -> DbResult<i64> {
    sqlx::query_scalar("SELECT coalesce(economic_session,epoch) FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE").bind(i64::from(p.player.uid)).bind(p.player.epoch).fetch_one(&mut **tx).await
}
pub(crate) async fn login(db: &PgPool, p: &Peer, main: &mut pb::PlayerMainDataRsp) -> Result<()> {
    let mut tx = db.begin().await?;
    owner(&mut tx, p).await?;
    let t = stamp();
    let (s, _) = snapshot(&mut tx, i64::from(p.player.uid), t).await?;
    tx.commit().await?;
    let d = main.quest_detail.get_or_insert_with(Default::default);
    d.daily_quest_bonus_day_left = Some(s.daily()?);
    d.daily_quest_bonus_week_left = Some(tip(s.left));
    d.quests.retain(|q| !IDS.contains(&q.quest_id));
    d.quests.extend(s.quests);
    p.part_time_at
        .store((day(t) + 1) * 86400 - 10800, Ordering::Relaxed);
    Ok(())
}
pub(crate) async fn tick(db: &PgPool, p: &Peer) -> Result<()> {
    let t = stamp();
    if t < p.part_time_at.load(Ordering::Relaxed) {
        return Ok(());
    }
    let mut tx = db.begin().await?;
    owner(&mut tx, p).await?;
    let (_, out) = snapshot(&mut tx, i64::from(p.player.uid), t).await?;
    tx.commit().await?;
    p.part_time_at
        .store((day(t) + 1) * 86400 - 10800, Ordering::Relaxed);
    for (id, pid, b) in out {
        p.send(id, pid, b.into())?;
    }
    Ok(())
}
pub(crate) async fn record(tx: &mut Tx<'_>, uid: i64, kind: u32, amount: u32) -> DbResult<Frames> {
    let Some(i) = KINDS.iter().position(|k| *k == kind).filter(|_| amount > 0) else {
        return Ok(vec![]);
    };
    let id = IDS[i];
    let now = stamp();
    // Most events read only today's matching card.
    let raw:Option<Vec<u8>>=sqlx::query_scalar("SELECT q.payload FROM of_native_part_day d JOIN of_native_journal_quests q ON q.uid=d.uid WHERE d.uid=$1 AND d.day>=$2 AND q.quest=$3").bind(uid).bind(day(now)).bind(i64::from(id)).fetch_optional(&mut **tx).await?;
    let (mut q, mut out) = if let Some(b) = raw {
        (pb::Quest::decode(b.as_slice()).map_err(err)?, vec![])
    } else {
        let (s, out) = snapshot(tx, uid, now).await?;
        (s.quests[i].clone(), out)
    };
    if q.status != 1 {
        return Ok(out);
    }
    let target = cfg()?.cards[i].target;
    let c = q
        .conditions
        .first_mut()
        .ok_or_else(|| err("empty part-time card"))?;
    c.progress = c.progress.saturating_add(amount).min(target);
    if c.progress == target {
        c.status = 2;
        q.status = 2;
    }
    save(tx, uid, std::slice::from_ref(&q)).await?;
    out.push((
        1718,
        0,
        pb::QuestNotice {
            status: 1,
            quests: vec![q],
            ..Default::default()
        }
        .encode_to_vec(),
    ));
    Ok(out)
}
pub(crate) async fn claim(db: &PgPool, p: &Peer, q: &Packet) -> Result<bool> {
    let r = pb::ClaimQuestRewardReq::decode(q.body.clone())?;
    if r.quest_type != 4 {
        if IDS.contains(&r.quest_id) {
            fail(p, q, 3)?;
            return Ok(true);
        }
        return Ok(false);
    }
    let Some(i) = IDS.iter().position(|id| *id == r.quest_id) else {
        fail(p, q, 3)?;
        return Ok(true);
    };
    let uid = i64::from(p.player.uid);
    let mut tx = db.begin().await?;
    let epoch = owner(&mut tx, p).await?;
    let t = stamp();
    let (mut state, mut frames) = snapshot(&mut tx, uid, t).await?;
    let receipt = Receipt::scoped(uid, epoch, q, &[state.day as u32]);
    if let Some(b) = receipt.prior(&mut tx).await? {
        p.send(1726, q.packet_id, b.into())?;
        return Ok(true);
    }
    let mut reply = pb::ClaimQuestRewardRsp::default();
    let card = &mut state.quests[i];
    let m = card.bonus_times;
    reply.status = match card.status {
        3 => 207,
        2 => 1,
        _ => 1450,
    };
    if reply.status == 1 {
        let (level, world): (i32, i32) = sqlx::query_as(
            "SELECT level,coalesce(world_selected,0) FROM of_native_players WHERE uid=$1",
        )
        .bind(uid)
        .fetch_one(&mut *tx)
        .await?;
        let amounts =
            crate::economy::roll_reward(cfg()?.cards[i].reward, world as u32, level as u32)?
                .into_iter()
                .map(|(id, q)| (id, q * i64::from(m)))
                .collect::<Vec<_>>();
        if amounts.is_empty() {
            reply.status = 12
        } else if m > 1
            && !cfg()?
                .tiers
                .iter()
                .zip(state.left)
                .any(|(tier, n)| tier.0 == m && n > 0)
        {
            reply.status = 3
        } else {
            match crate::economy::activity_rewards(&mut tx, uid, &amounts).await? {
                Ok((items, f)) => {
                    frames.extend(f);
                    reply.items = items;
                    if m > 1 {
                        sqlx::query("INSERT INTO of_native_part_week VALUES($1,$2,$3,1) ON CONFLICT(uid,week,multiple) DO UPDATE SET used=of_native_part_week.used+1").bind(uid).bind(week(state.day)).bind(m as i32).execute(&mut *tx).await?;
                    }
                    card.status = 3;
                    card.complete_count = 1;
                    card.conditions
                        .first_mut()
                        .context("empty part-time claim")?
                        .status = 3;
                    save(&mut tx, uid, std::slice::from_ref(card)).await?;
                    reply.quest = Some(card.clone());
                    frames.push(state.notice(vec![state.quests[i].clone()])?);
                }
                Err(e) => reply.status = e,
            }
        }
    }
    let raw = reply.encode_to_vec();
    if reply.status == 1 {
        receipt.save(&mut tx, &raw).await?;
    }
    tx.commit().await?;
    for (id, pid, b) in frames {
        p.send(id, pid, b.into())?;
    }
    p.send(1726, q.packet_id, raw.into())?;
    Ok(true)
}
