//! Level objectives reset daily. Pictorial milestones are lifetime totals, even
//! when the same catch or recipe advances both. Store the cumulative counters
//! for imports and use the first value of the day for both XP and display.
use super::*;

fn day(kind: i32, stamp: i64) -> String {
    // Preserve the cutovers used in existing saves (China time).
    let reset = if kind == 1 { 5 } else { 4 };
    let mut text = super::super::shop::calendar::format(stamp + (8 - reset) * 3600);
    text.truncate(10);
    text
}

fn today(total: u32, initial: u32) -> u32 {
    total.saturating_sub(initial)
}

fn proficiency(rule: &Value, task: &Value, initial: u32, old: u32, next: u32) -> u32 {
    let step = num(rule, "count_param", 1).max(1);
    let limit = num(task, "complete_limit", u32::MAX);
    let tier = |v| (today(v, initial) / step).min(limit);
    tier(next)
        .saturating_sub(tier(old))
        .saturating_mul(num(task, "proficiency", 0))
}

pub(super) struct Advance<'a> {
    pub id: u32,
    pub old: u32,
    pub next: u32,
    pub task: &'a Value,
}

/// The caller already owns the player's transaction lock. Establish all
/// baselines at once, without a no-op UPDATE for every completed action.
pub(super) async fn settle(
    tx: &mut Tx<'_>,
    uid: i64,
    kind: i32,
    stamp: i64,
    advances: &[Advance<'_>],
    notice: &mut [pb::Achieve],
) -> Result<u32, sqlx::Error> {
    if advances.is_empty() {
        return Ok(0);
    }
    let (ids, old): (Vec<_>, Vec<_>) = advances
        .iter()
        .map(|a| (i64::from(a.id), i64::from(a.old)))
        .unzip();
    let initial: Map<_, _> = sqlx::query_as::<_, (i64, i64)>(
        "WITH fresh AS (
            INSERT INTO of_native_life_daily(uid,day,goal,initial)
            SELECT $1,$2,* FROM unnest($3::bigint[], $4::bigint[])
            ON CONFLICT (uid,day,goal) DO NOTHING RETURNING goal,initial
         )
         SELECT * FROM fresh UNION ALL
         SELECT goal,initial FROM of_native_life_daily
         WHERE uid=$1 AND day=$2 AND goal=ANY($3)",
    )
    .bind(uid)
    .bind(day(kind, stamp))
    .bind(ids)
    .bind(old)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .collect();
    let rules = &get()?.goals;
    let mut xp = 0u32;
    for a in advances {
        let baseline = initial
            .get(&i64::from(a.id))
            .ok_or_else(|| invalid("missing profession daily baseline"))?;
        let start = (*baseline).clamp(0, i64::from(u32::MAX)) as u32;
        xp = xp.saturating_add(proficiency(&rules[&a.id], a.task, start, a.old, a.next));
        if let Some(update) = notice.iter_mut().find(|v| v.achieve_id == a.id) {
            update.count = today(a.next, start).into();
        }
    }
    Ok(xp)
}

/// Join only this profession's IDs. A missing baseline means there was no
/// activity today, never that the whole career was earned this morning.
pub(super) async fn panel(
    tx: &mut Tx<'_>,
    uid: i64,
    kind: i32,
    career: &Career,
    stamp: i64,
) -> Result<(Map<u32, u32>, Vec<u32>), sqlx::Error> {
    let ids = career
        .goals
        .iter()
        .copied()
        .map(i64::from)
        .collect::<Vec<_>>();
    let rows = sqlx::query_as::<_, (i64, i64, Option<i64>, bool)>(
        "SELECT ids.goal,coalesce(a.count,0),d.initial,c.goal IS NOT NULL
         FROM unnest($2::bigint[]) AS ids(goal)
         LEFT JOIN of_native_econ_achievements a ON a.uid=$1 AND a.achievement=ids.goal
         LEFT JOIN of_native_life_daily d ON d.uid=$1 AND d.goal=ids.goal AND d.day=$3
         LEFT JOIN of_native_life_claims c ON c.uid=$1 AND c.goal=ids.goal
         WHERE a.count IS NOT NULL OR c.goal IS NOT NULL
         ORDER BY ids.goal",
    )
    .bind(uid)
    .bind(ids)
    .bind(day(kind, stamp))
    .fetch_all(&mut **tx)
    .await?;
    let mut totals = Map::new();
    let mut claimed = Vec::new();
    for (id, value, initial, paid) in rows {
        let id = id as u32;
        let raw = value.clamp(0, i64::from(u32::MAX)) as u32;
        let count = if career.prizes.contains_key(&id) {
            if paid {
                claimed.push(id);
            }
            raw
        } else {
            initial.map_or(0, |v| today(raw, v.clamp(0, i64::from(u32::MAX)) as u32))
        };
        totals.insert(id, count);
    }
    Ok((totals, claimed))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn daily_boundaries_and_multi_item_settlement() {
        let epoch = 86400;
        for (kind, midnight) in [
            (1, epoch - 3 * 3600),
            (2, epoch - 4 * 3600),
            (5, epoch - 4 * 3600),
        ] {
            assert_eq!(day(kind, midnight - 1), "1970-01-01");
            assert_eq!(day(kind, midnight), "1970-01-02");
        }
        let rule = serde_json::json!({"count_param":3});
        let task = serde_json::json!({"complete_limit":2,"proficiency":20});
        assert_eq!(proficiency(&rule, &task, 170, 170, 172), 0);
        assert_eq!(proficiency(&rule, &task, 170, 172, 182), 40);
        assert_eq!(proficiency(&rule, &task, 170, 182, 183), 0);
        assert_eq!(proficiency(&rule, &task, 182, 182, 185), 20);
    }
}
