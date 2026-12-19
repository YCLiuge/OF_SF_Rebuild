//! Profession books and achievements share one source of progression and one claim ledger.
use super::*;
use crate::economy::shop;

async fn book(tx: &mut Tx<'_>, uid: i64, kind: i32) -> Result<Map<u32, u64>, sqlx::Error> {
    let rows: Vec<(i64,i64)> = sqlx::query_as(
        "SELECT item,count FROM of_native_life_book WHERE uid=$1 AND kind=$2 AND count>0 ORDER BY item",
    ).bind(uid).bind(kind).fetch_all(&mut **tx).await?;
    Ok(rows
        .into_iter()
        .map(|(id, n)| (id as u32, n as u64))
        .collect())
}

pub(super) async fn counts(
    tx: &mut Tx<'_>,
    uid: i64,
    ids: &Set<u32>,
) -> Result<Map<u32, u32>, sqlx::Error> {
    let keys: Vec<_> = ids.iter().copied().map(i64::from).collect();
    let rows: Vec<(i64,i64)> = sqlx::query_as(
        "SELECT achievement,count FROM of_native_econ_achievements WHERE uid=$1 AND achievement=ANY($2)",
    ).bind(uid).bind(keys).fetch_all(&mut **tx).await?;
    Ok(rows
        .into_iter()
        .map(|(id, n)| (id as u32, n.clamp(0, i64::from(u32::MAX)) as u32))
        .collect())
}

pub(super) fn book_item(kind: i32, rule: &Value) -> Option<u32> {
    if !matches!(
        (kind, num(rule, "new_achieve_condition", 0)),
        (1, 20) | (2, 28) | (3, 56) | (4, 55) | (5, 57) | (6, 67..=72)
    ) {
        return None;
    }
    let [item] = list(rule, "param") else {
        return None;
    };
    u32::try_from(item.as_u64()?).ok().filter(|&id| id != 0)
}
fn proof(kind: i32, rule: &Value, book: &Map<u32, u64>) -> u32 {
    let count = book_item(kind, rule)
        .and_then(|id| book.get(&id).copied())
        .unwrap_or_default()
        .min(u32::MAX.into()) as u32;
    if matches!(kind, 2 | 6) {
        count.min(num(rule, "count_param", 1))
    } else {
        count
    }
}
pub(super) async fn pictorial_counts(
    tx: &mut Tx<'_>,
    uid: i64,
    kind: i32,
    career: &Career,
) -> Result<Map<u32, u64>, sqlx::Error> {
    let goals = &get()?.goals;
    let mut totals = book(tx, uid, kind).await?;
    for (aid, count) in counts(tx, uid, &career.prizes.keys().copied().collect()).await? {
        if let Some(id) = goals
            .get(&aid)
            .and_then(|rule| book_item(kind, rule))
            .filter(|_| count > 0)
        {
            let known = totals.entry(id).or_default();
            *known = (*known).max(u64::from(count));
        }
    }
    Ok(totals)
}
pub(super) async fn achievements(
    tx: &mut Tx<'_>,
    uid: i64,
    kind: i32,
    c: &Career,
    stamp: i64,
) -> Result<pb::LifeAchieve, sqlx::Error> {
    let (mut totals, claimed) = daily::panel(tx, uid, kind, c, stamp).await?;
    let goals = &get()?.goals;
    let recorded = book(tx, uid, kind).await?;
    for aid in c.prizes.keys() {
        if let Some(rule) = goals.get(aid) {
            let count = totals.entry(*aid).or_default();
            *count = (*count).max(proof(kind, rule, &recorded));
        }
    }
    Ok(pb::LifeAchieve {
        life_type: kind,
        life_achieve: totals
            .into_iter()
            .filter(|p| p.1 > 0)
            .map(|(achieve_id, count)| pb::Achieve {
                achieve_id,
                count: count.into(),
            })
            .collect(),
        rewarded_life_achieve_id_lst: claimed,
    })
}
pub(super) async fn claim(
    tx: &mut Tx<'_>,
    uid: i64,
    q: pb::GetLifeAchievementRewardReq,
    out: &mut Frames,
) -> Result<Reply, sqlx::Error> {
    let mut r = pb::GetLifeAchievementRewardRsp::default();
    let aid = q.achieve_id;
    let cfg = get()?;
    let Some(pool) = cfg
        .careers
        .get(&q.life_type)
        .and_then(|c| c.prizes.get(&aid))
    else {
        return Ok(rsp!(r, 12));
    };
    let rule = &cfg.goals[&aid];
    let item = book_item(q.life_type, rule).map(i64::from);
    // Only the goal's own item may prove this claim. Read all three facts in
    // one snapshot instead of fetching every entry of the profession.
    let (claimed, earned, recorded): (bool, i64, i64) = sqlx::query_as(
        "SELECT EXISTS(SELECT FROM of_native_life_claims WHERE uid=$1 AND goal=$2),
         coalesce((SELECT count FROM of_native_econ_achievements WHERE uid=$1 AND achievement=$2),0),
         coalesce((SELECT count FROM of_native_life_book WHERE uid=$1 AND kind=$3 AND item=$4),0)",
    )
    .bind(uid)
    .bind(i64::from(aid))
    .bind(q.life_type)
    .bind(item)
    .fetch_one(&mut **tx)
    .await?;
    if claimed {
        return Ok(rsp!(r, 207));
    }
    if earned.max(recorded) < i64::from(num(rule, "count_param", 1)) {
        return Ok(rsp!(r, 2));
    }
    let Some(amounts) = shop::life_rewards(tx, uid, *pool).await? else {
        return Ok(rsp!(r, 12));
    };
    let mut trade = Trade::load(
        tx,
        uid,
        &amounts.iter().map(|a| i64::from(a.0)).collect::<Vec<_>>(),
    )
    .await?;
    for &(id, qty) in &amounts {
        if trade.change(id, qty).is_err() {
            return Ok(rsp!(r, 12));
        }
        r.items.push(delta(trade.current(id).unwrap().clone(), qty));
    }
    sqlx::query("INSERT INTO of_native_life_claims VALUES($1,$2)")
        .bind(uid)
        .bind(i64::from(aid))
        .execute(&mut **tx)
        .await?;
    r.rewarded_achieve_ids.push(aid);
    let mut pack = trade.save(tx, uid).await?;
    order(&mut pack, &amounts);
    out.push((1400, 0, pack.encode_to_vec()));
    Ok(rsp!(r, OK))
}
pub(super) async fn add_book(
    tx: &mut Tx<'_>,
    uid: i64,
    kind: i32,
    item: u32,
    qty: u32,
) -> Result<u32, sqlx::Error> {
    let cfg = get()?;
    let career = &cfg.careers[&kind];
    let goals: Vec<_> = career
        .recipes
        .get(&item)
        .into_iter()
        .flat_map(|recipe| list(recipe, career.recipe_tasks))
        .map(|v| num(v, "achieve_condition_i_d", 0))
        .filter(|aid| cfg.goals.get(aid).and_then(|rule| book_item(kind, rule)) == Some(item))
        .map(i64::from)
        .collect();
    let total: i64 = sqlx::query_scalar(
        "WITH history AS (
            SELECT coalesce(max(count),0) AS count FROM of_native_econ_achievements
            WHERE uid=$1 AND achievement=ANY($5)
         )
         INSERT INTO of_native_life_book AS b
         SELECT $1,$2,$3,least(4294967295,count+$4) FROM history
         ON CONFLICT(uid,kind,item) DO UPDATE
         SET count=least(4294967295,greatest(b.count,(SELECT count FROM history))+$4)
         RETURNING count",
    )
    .bind(uid)
    .bind(kind)
    .bind(i64::from(item))
    .bind(i64::from(qty))
    .bind(goals)
    .fetch_one(&mut **tx)
    .await?;
    Ok(total as u32)
}

/// All gathering milestones for a material use its cumulative book count.
/// Write the changed thresholds in one round trip and retain authored notice order.
pub(super) async fn gather_progress(
    tx: &mut Tx<'_>,
    uid: i64,
    entries: &[(u32, u32)],
) -> Result<Vec<pb::Achieve>, sqlx::Error> {
    const GATHER: i32 = 6;
    let cfg = get()?;
    let career = &cfg.careers[&GATHER];
    let mut order = Vec::new();
    let mut progress = Map::new();
    for &(item, quantity) in entries {
        let Some(recipe) = career.recipes.get(&item) else {
            continue;
        };
        let total = add_book(tx, uid, GATHER, item, quantity).await?;
        for task in list(recipe, career.recipe_tasks) {
            let id = num(task, "achieve_condition_i_d", 0);
            let cap = num(&cfg.goals[&id], "count_param", 0);
            if progress
                .insert(i64::from(id), i64::from(total.min(cap)))
                .is_none()
            {
                order.push(id);
            }
        }
    }
    if order.is_empty() {
        return Ok(vec![]);
    }
    let (ids, counts): (Vec<_>, Vec<_>) = progress.into_iter().unzip();
    let rows: Vec<(i64, i64)> = sqlx::query_as(
        "INSERT INTO of_native_econ_achievements AS a(uid,achievement,count)
         SELECT $1, * FROM unnest($2::bigint[], $3::bigint[])
         ON CONFLICT(uid,achievement) DO UPDATE SET count=excluded.count
         WHERE a.count<excluded.count RETURNING achievement,count",
    )
    .bind(uid)
    .bind(ids)
    .bind(counts)
    .fetch_all(&mut **tx)
    .await?;
    let changed: Map<_, _> = rows.into_iter().collect();
    Ok(order
        .into_iter()
        .filter_map(|achieve_id| {
            let count = *changed.get(&i64::from(achieve_id))? as u64;
            Some(pb::Achieve { achieve_id, count })
        })
        .collect())
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(in crate::economy) use tests::pictorial_regression;
