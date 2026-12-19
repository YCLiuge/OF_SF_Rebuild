use super::*;
use crate::{
    economy::{discoveries, grants, shop},
    proto as pb,
};
use prost::Message;
use sqlx::Acquire;
type Entries = BTreeMap<i32, Vec<(u32, u32, u32)>>;
pub(super) struct Handbook {
    entries: Entries,
    goals: BTreeMap<i32, Vec<(u32, u32, u32)>>,
    pub(super) shovels: BTreeMap<u32, (u32, u32)>,
    published: BTreeSet<u32>,
}
static BOOK: OnceLock<Handbook> = OnceLock::new();
pub(in crate::economy) fn illustrated_items() -> Result<impl Iterator<Item = u32>, sqlx::Error> {
    Ok(get()?.entries.values().flatten().map(|row| row.1))
}
pub(super) fn get() -> Result<&'static Handbook, sqlx::Error> {
    BOOK.get()
        .ok_or_else(|| invalid("archaeology catalog missing"))
}
fn n(row: &Value, key: &str) -> u32 {
    row[key].as_u64().unwrap_or_default() as u32
}
pub(super) fn load(path: &Path) -> Result<(), sqlx::Error> {
    let data = |s: &str| -> Result<Value, sqlx::Error> {
        serde_json::from_slice(&std::fs::read(path.join("data").join(format!("{s}.json")))?)
            .map_err(|_| invalid("invalid archaeology resource"))
    };
    let mut entries = Entries::new();
    let mut shovels = BTreeMap::new();
    for (kind, name) in ["Book", "Treasure", "Utensil", "Furniture", "Shovel"]
        .into_iter()
        .enumerate()
    {
        let file = data(name)?;
        let source = &file[name.to_ascii_lowercase()];
        let mut items = vec![];
        for r in rows(source, "datas") {
            let id = n(r, "i_d");
            let template = r["item_i_d"].as_u64().unwrap_or(id.into()) as u32;
            if name == "Shovel" {
                shovels.insert(id, (template, n(r, "success_rate")));
            }
            if n(r, "collection_i_d") != 0 {
                items.push((id, template, n(r, "collection_i_d")));
            }
        }
        entries.insert(kind as i32, items);
    }
    let ach = data("Achieve")?;
    let threshold = rows(&ach["achieve"], "datas")
        .iter()
        .map(|r| (n(r, "i_d"), n(r, "count_param")))
        .collect::<BTreeMap<_, _>>();
    let published = rows(&data("AchieveQuest")?["achieve_quest_group"], "datas")
        .iter()
        .flat_map(|r| rows(r, "achieve_quest_group_info"))
        .map(|r| n(r, "achieve_condition_i_d"))
        .collect();
    let groups = data("ArchaeologyAchieve")?;
    let mut goals = BTreeMap::new();
    for group in rows(&groups["archaeology_achieve"], "datas") {
        let mut steps = vec![];
        for r in rows(group, "items") {
            let id = n(r, "achieve_i_d");
            steps.push((
                id,
                n(r, "reward_i_d"),
                *threshold
                    .get(&id)
                    .ok_or_else(|| invalid("missing exhibit goal"))?,
            ));
        }
        goals.insert(n(group, "new_archaeology_type") as i32, steps);
    }
    BOOK.set(Handbook {
        entries,
        goals,
        shovels,
        published,
    })
    .map_err(|_| invalid("duplicate archaeology data"))
}
async fn collected(
    tx: &mut Tx<'_>,
    uid: i64,
    category: Option<i32>,
) -> Result<BTreeSet<u32>, sqlx::Error> {
    let ids = get()?.entries.iter()
        .filter(|(kind, _)| category.is_none_or(|k| **kind == k))
        .flat_map(|(_, rows)| rows.iter().map(|row| i64::from(row.1))).collect();
    discoveries::known(tx, uid, ids, true).await
}

async fn counts(tx: &mut Tx<'_>, uid: i64) -> Result<BTreeMap<u32, u64>, sqlx::Error> {
    let ids = get()?
        .goals
        .values()
        .flatten()
        .map(|a| i64::from(a.0))
        .collect::<Vec<_>>();
    Ok(sqlx::query_as::<_,(i64,i64)>("SELECT achievement,count FROM of_native_econ_achievements WHERE uid=$1 AND achievement=ANY($2)").bind(uid).bind(ids).fetch_all(&mut **tx).await?.into_iter().map(|(k,v)|(k as u32,v as u64)).collect())
}
async fn claims(tx: &mut Tx<'_>, uid: i64) -> Result<Vec<u32>, sqlx::Error> {
    Ok(sqlx::query_scalar::<_,i64>("SELECT key FROM of_native_goal_claims WHERE uid=$1 AND system='treasure_achieve' ORDER BY key").bind(uid).fetch_all(&mut **tx).await?.into_iter().map(|id|id as u32).collect())
}
pub(super) async fn info(
    tx: &mut Tx<'_>,
    uid: i64,
) -> Result<pb::TreasureIllustrationInfoRsp, sqlx::Error> {
    let cfg = get()?;
    let mut r = pb::TreasureIllustrationInfoRsp {
        status: 1,
        ..Default::default()
    };
    let keys: Vec<String> = sqlx::query_scalar(
        "SELECT key FROM of_native_world_receipts WHERE uid=$1 AND kind='treasure_illustration'",
    )
    .bind(uid)
    .fetch_all(&mut **tx)
    .await?;
    for key in keys {
        let Some((category, id)) = key.split_once(':') else {
            continue;
        };
        let (Ok(category), Ok(id)) = (category.parse::<i32>(), id.parse::<u32>()) else {
            continue;
        };
        let target = match category {
            0 => &mut r.book_reward,
            1 => &mut r.treasure_reward,
            2 => &mut r.utensil_reward,
            4 => &mut r.shovel_reward,
            _ => continue,
        };
        if id > 0 {
            target.push(exhibit(cfg, category, id).map_or(id, |entry| entry.0));
        }
    }
    for v in [
        &mut r.book_reward,
        &mut r.treasure_reward,
        &mut r.utensil_reward,
        &mut r.shovel_reward,
    ] {
        v.sort_unstable();
        v.dedup();
    }
    let saved = counts(tx, uid).await?;
    let claimed = claims(tx, uid).await?.into_iter().collect::<BTreeSet<_>>();
    let old = legacy_counts(tx, uid).await?;
    let owned = collected(tx, uid, None).await?;
    for (&kind, steps) in &cfg.goals {
        let mut g = pb::TreasureAchieve {
            achieve_type: kind,
            ..Default::default()
        };
        let total = collected_count(cfg, kind, &owned);
        for &(id, pool, target) in steps {
            g.treasure_achieve.push(pb::Achieve {
                achieve_id: id,
                count: milestone_count(&saved, &old, id, pool, total.min(u64::from(target))),
            });
            if claimed.contains(&id) {
                g.rewarded_treasure_achieve_id_lst.push(id);
            }
        }
        r.achieves.push(g);
    }
    Ok(r)
}
fn exhibit(cfg: &Handbook, kind: i32, id: u32) -> Option<(u32, u32, u32)> {
    let entries = cfg.entries.get(&kind)?;
    entries
        .iter()
        .find(|row| row.0 == id)
        .or_else(|| entries.iter().find(|row| row.1 == id))
        .copied()
}
fn collected_count(cfg: &Handbook, kind: i32, owned: &BTreeSet<u32>) -> u64 {
    cfg.entries
        .get(&kind)
        .into_iter()
        .flatten()
        .filter(|entry| owned.contains(&entry.1))
        .count() as u64
}
async fn legacy_counts(tx: &mut Tx<'_>, uid: i64) -> Result<BTreeMap<i64, i64>, sqlx::Error> {
    Ok(
        sqlx::query_as("SELECT pool,count FROM of_native_archaeology_counts WHERE uid=$1")
            .bind(uid)
            .fetch_all(&mut **tx)
            .await?
            .into_iter()
            .collect(),
    )
}
fn milestone_count(
    saved: &BTreeMap<u32, u64>,
    legacy: &BTreeMap<i64, i64>,
    id: u32,
    pool: u32,
    owned: u64,
) -> u64 {
    saved
        .get(&id)
        .copied()
        .unwrap_or_default()
        .max(
            legacy
                .get(&i64::from(pool))
                .copied()
                .unwrap_or_default()
                .max(0) as u64,
        )
        .max(owned)
}
async fn reward(
    tx: &mut Tx<'_>,
    uid: i64,
    pool: u32,
    out: &mut crate::economy::Frames,
) -> Result<Result<Vec<ItemDetail>, i32>, sqlx::Error> {
    let amounts = shop::player_reward(tx, uid, pool).await?;
    match grants::activity_rewards(tx, uid, &amounts).await? {
        Ok((items, frames)) => {
            out.extend(frames);
            Ok(Ok(items))
        }
        Err(s) => Ok(Err(s)),
    }
}
pub(super) async fn claim(
    tx: &mut Tx<'_>,
    uid: i64,
    v: pb::TreasureIllustrationRewardReq,
    r: &mut pb::TreasureIllustrationRewardRsp,
    out: &mut crate::economy::Frames,
) -> Result<i32, sqlx::Error> {
    let cfg = get()?;
    let Some((exhibit, template, pool)) = exhibit(cfg, v.archaeology_type, v.id) else {
        return Ok(12);
    };
    r.archaeology_type = v.archaeology_type;
    r.id = v.id;
    let keys = [
        format!("{}:{exhibit}", v.archaeology_type),
        format!("{}:{template}", v.archaeology_type),
    ];
    if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM of_native_world_receipts WHERE uid=$1 AND kind='treasure_illustration' AND key=ANY($2))").bind(uid).bind(&keys[..]).fetch_one(&mut **tx).await?{return Ok(207)}
    let owned = collected(tx, uid, Some(v.archaeology_type)).await?;
    if !owned.contains(&template) {
        return Ok(13);
    }
    let mut sp = tx.begin().await?;
    let assigned = match reward(&mut sp, uid, pool, out).await? {
        Ok(v) => v,
        Err(s) => {
            sp.rollback().await?;
            return Ok(s);
        }
    };
    sqlx::query("INSERT INTO of_native_world_receipts VALUES($1,'treasure_illustration',$2)")
        .bind(uid)
        .bind(&keys[0])
        .execute(&mut *sp)
        .await?;
    let total = collected_count(cfg, v.archaeology_type, &owned) as u32;
    let old = counts(&mut sp, uid).await?;
    let mut changed = vec![];
    let mut finish = vec![];
    for &(id, _, target) in cfg.goals.get(&v.archaeology_type).into_iter().flatten() {
        let count = total.min(target);
        if old.get(&id).copied().unwrap_or_default() >= u64::from(count) {
            continue;
        }
        sqlx::query("INSERT INTO of_native_econ_achievements VALUES($1,$2,$3) ON CONFLICT(uid,achievement) DO UPDATE SET count=excluded.count").bind(uid).bind(i64::from(id)).bind(i64::from(count)).execute(&mut *sp).await?;
        changed.push(pb::Achieve {
            achieve_id: id,
            count: count.into(),
        });
        if count == target && cfg.published.contains(&id) {
            let at:Option<i64>=sqlx::query_scalar("INSERT INTO of_native_achievement_dates(uid,achievement,finished) VALUES($1,$2,floor(extract(epoch FROM transaction_timestamp()))::bigint) ON CONFLICT(uid,achievement) DO UPDATE SET finished=excluded.finished WHERE of_native_achievement_dates.finished IS NULL RETURNING finished").bind(uid).bind(i64::from(id)).fetch_optional(&mut *sp).await?;
            if let Some(t) = at {
                finish.push(pb::FinishAchieveInfo {
                    achieve_id: id,
                    finish_time: t,
                });
            }
        }
    }
    if !changed.is_empty() {
        out.push((
            1720,
            0,
            pb::AchieveNotice {
                status: 1,
                achieves: changed,
                ..Default::default()
            }
            .encode_to_vec(),
        ));
    }
    for f in finish {
        out.push((
            1764,
            0,
            pb::AchieveFinishNotice {
                status: 1,
                finish_info: Some(f),
            }
            .encode_to_vec(),
        ));
    }
    sp.commit().await?;
    r.rewards = assigned;
    Ok(1)
}
pub(super) async fn milestone(
    tx: &mut Tx<'_>,
    uid: i64,
    q: pb::GetTreasureAchieveRewardReq,
    r: &mut pb::GetTreasureAchieveRewardRsp,
    out: &mut crate::economy::Frames,
) -> Result<i32, sqlx::Error> {
    let book = get()?;
    let Some(&(_, pool, target)) = book
        .goals
        .get(&q.archaeology_type)
        .and_then(|v| v.iter().find(|p| p.0 == q.achieve_id))
    else {
        return Ok(12);
    };
    let saved = counts(tx, uid).await?;
    let legacy = legacy_counts(tx, uid).await?;
    if milestone_count(&saved, &legacy, q.achieve_id, pool, 0) < target.into() {
        let owned = collected(tx, uid, Some(q.archaeology_type)).await?;
        if collected_count(book, q.archaeology_type, &owned) < target.into() {
            return Ok(2);
        }
    }
    let mut sp = tx.begin().await?;
    let n = sqlx::query(
        "INSERT INTO of_native_goal_claims VALUES($1,'treasure_achieve',$2) ON CONFLICT DO NOTHING",
    )
    .bind(uid)
    .bind(i64::from(q.achieve_id))
    .execute(&mut *sp)
    .await?
    .rows_affected();
    if n == 0 {
        sp.rollback().await?;
        return Ok(207);
    }
    r.items = match reward(&mut sp, uid, pool, out).await? {
        Ok(v) => v,
        Err(s) => {
            sp.rollback().await?;
            return Ok(s);
        }
    };
    r.rewarded_achieve_ids = claims(&mut sp, uid).await?;
    sp.commit().await?;
    Ok(1)
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(in crate::economy) use tests::illustration_regression;
