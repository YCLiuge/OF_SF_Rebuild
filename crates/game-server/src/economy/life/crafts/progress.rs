//! A successful craft contributes once to its own event. Training only contributes
//! when a level actually completes, whether timed or accelerated.
use super::*;
use recipe::Activity;

pub(super) enum Action<'a> {
    Crafted {
        activity: Activity,
        row: &'a Value,
        item: u32,
        fire: bool,
    },
    BurntDish,
    Ate(u32),
    Learned(u32),
}

impl Action<'_> {
    fn matches(&self, rule: &Value) -> bool {
        let condition = num(rule, "new_achieve_condition", 0);
        let params = list(rule, "param");
        let is = |n: u32| params.len() == 1 && params[0].as_u64() == Some(n.into());
        match *self {
            Action::Learned(event) => condition == event && params.is_empty(),
            Action::Ate(_) => condition == 75 && params.is_empty(),
            Action::BurntDish => condition == 23 && params.is_empty(),
            Action::Crafted {
                activity: Activity::Cook,
                row,
                item,
                fire,
            } => match condition {
                20 => is(item),
                21 => is(if fire {
                    3
                } else {
                    num(row, "new_cook_tool_type", 2)
                }),
                22 => params.is_empty(),
                _ => false,
            },
            Action::Crafted { activity, item, .. } => match condition {
                55..=57 => params.iter().any(|v| v.as_u64() == Some(item.into())),
                _ => condition == activity.event() && params.is_empty(),
            },
        }
    }
}

pub(super) async fn note(
    tx: &mut Tx<'_>,
    uid: i64,
    b: &mut pb::LifeBaseInfo,
    action: Action<'_>,
    stamp: i64,
    out: &mut Frames,
) -> Result<(), sqlx::Error> {
    let kind = b.life_type;
    let cfg = get()?;
    let c = &cfg.careers[&kind];
    let Some(level) = c.levels.get(&b.level) else {
        return Err(invalid("unknown profession level"));
    };
    let daily = list(level, c.level_tasks)
        .iter()
        .map(|r| (num(r, "achieve_condition_i_d", 0), r))
        .collect::<Map<_, _>>();
    let mut ids: Set<_> = daily.keys().copied().collect();
    let book = if let Action::Crafted { row, item, .. } = action {
        ids.extend(
            list(row, c.recipe_tasks)
                .iter()
                .map(|r| num(r, "achieve_condition_i_d", 0)),
        );
        let total = add_book(tx, uid, kind, item, 1).await?;
        Some((item, total.saturating_sub(1)))
    } else {
        None
    };
    ids.retain(|id| cfg.goals.get(id).is_some_and(|rule| action.matches(rule)));
    if ids.is_empty() {
        return Ok(());
    }
    let previous = counts(tx, uid, &ids).await?;
    let mut changed = Vec::with_capacity(ids.len());
    let mut advances = Vec::new();
    let units = match action {
        Action::Ate(n) => n,
        _ => 1,
    };
    for aid in ids {
        let rule = &cfg.goals[&aid];
        let mut old = previous.get(&aid).copied().unwrap_or_default();
        if let Some((item, previous_book)) = book {
            if c.prizes.contains_key(&aid) && book_item(kind, rule) == Some(item) {
                old = old.max(previous_book);
            }
        }
        let count = old.saturating_add(units);
        changed.push(pb::Achieve {
            achieve_id: aid,
            count: count.into(),
        });
        if let Some(task) = daily.get(&aid) {
            advances.push(daily::Advance {
                id: aid,
                old,
                next: count,
                task,
            });
        }
    }
    // All four milestones and the applicable daily goals go to Postgres together.
    let (ids, values): (Vec<_>, Vec<_>) = changed
        .iter()
        .map(|a| (i64::from(a.achieve_id), a.count as i64))
        .unzip();
    sqlx::query(
        "INSERT INTO of_native_econ_achievements(uid, achievement, count)
         SELECT $1,* FROM unnest($2::bigint[], $3::bigint[])
         ON CONFLICT(uid, achievement) DO UPDATE SET count=excluded.count",
    )
    .bind(uid)
    .bind(ids)
    .bind(values)
    .execute(&mut **tx)
    .await?;
    let gain = daily::settle(tx, uid, kind, stamp, &advances, &mut changed).await?;
    out.push((
        1378,
        0,
        pb::LifeAchieveNotice {
            status: OK,
            life_achieves: vec![pb::LifeAchieve {
                life_type: kind,
                life_achieve: changed,
                ..Default::default()
            }],
        }
        .encode_to_vec(),
    ));
    gain_proficiency(tx, uid, b, gain, out).await
}

pub(super) async fn dispatch(
    tx: &mut Tx<'_>,
    uid: i64,
    event: u32,
    out: &mut Frames,
) -> Result<(), sqlx::Error> {
    out.extend(
        prayer::record(tx, uid, event, &[], 1)
            .await?
            .into_iter()
            .map(|(i, b)| (i, 0, b)),
    );
    // Make has one furniture operation. Its material-processing prayer uses event 50.
    if event == 47 {
        out.extend(
            prayer::record(tx, uid, 50, &[], 1)
                .await?
                .into_iter()
                .map(|(i, b)| (i, 0, b)),
        );
    }
    if event == 46 {
        out.extend(crate::dungeon::part_time::record(tx, uid, 46, 1).await?);
    }
    Ok(())
}

pub(in crate::economy::life) async fn studied(
    tx: &mut Tx<'_>,
    uid: i64,
    kind: i32,
    stamp: i64,
    out: &mut Frames,
) -> Result<(), sqlx::Error> {
    let event = match kind {
        1 => 24,
        2 => 29,
        3 => 53,
        4 => 52,
        5 => 54,
        _ => return Ok(()),
    };
    let mut life = base(tx, uid, kind).await?;
    note(tx, uid, &mut life, Action::Learned(event), stamp, out).await?;
    dispatch(tx, uid, event, out).await
}

pub(crate) async fn food_eaten(
    tx: &mut Tx<'_>,
    uid: i64,
    count: u32,
    stamp: i64,
) -> Result<Frames, sqlx::Error> {
    let mut frames = Vec::new();
    let mut life = base(tx, uid, 1).await?;
    note(tx, uid, &mut life, Action::Ate(count), stamp, &mut frames).await?;
    Ok(frames)
}
