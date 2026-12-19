use super::*;

pub(super) async fn deadline(tx: &mut Tx<'_>, uid: i64) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT coalesce(min(due),0) FROM of_native_life_study WHERE uid=$1 AND due>0",
    )
    .bind(uid)
    .fetch_one(&mut **tx)
    .await
}
pub(super) async fn refresh(
    tx: &mut Tx<'_>,
    uid: i64,
    stamp: i64,
    out: &mut Frames,
) -> Result<i64, sqlx::Error> {
    let rows:Vec<(i32,i64,i64)>=sqlx::query_as("WITH done AS (UPDATE of_native_life_study SET level=level+1,start=0,due=0 WHERE uid=$1 AND due>0 AND due<=$2 RETURNING kind,skill,level) SELECT * FROM done ORDER BY kind,skill")
        .bind(uid).bind(stamp).fetch_all(&mut **tx).await?;
    if !rows.is_empty() {
        let mut kinds: Map<i32, pb::LifeSkill> = Map::new();
        let mut completed = Vec::with_capacity(rows.len());
        for (kind, id, lv) in rows {
            completed.push(kind);
            kinds
                .entry(kind)
                .or_insert_with(|| pb::LifeSkill {
                    life_type: kind,
                    ..Default::default()
                })
                .life_skill_info
                .push(entry(id as u32, lv as u32, 0));
        }
        out.push((
            1376,
            0,
            pb::LifeSkillLevelUpNotice {
                status: OK,
                life_skills: kinds.into_values().collect(),
                ..Default::default()
            }
            .encode_to_vec(),
        ));
        for kind in completed {
            crafts::studied(tx, uid, kind, stamp, out).await?;
        }
    }
    deadline(tx, uid).await
}
fn entry(skill_id: u32, lv: u32, start_study_time: i64) -> pb::SingleLifeSkillInfo {
    pb::SingleLifeSkillInfo {
        skill_id,
        lv,
        start_study_time,
    }
}
pub(super) async fn entries(
    tx: &mut Tx<'_>,
    uid: i64,
    kind: i32,
    c: &Career,
) -> Result<Vec<pb::SingleLifeSkillInfo>, sqlx::Error> {
    let states = sqlx::query_as::<_, (i64, i64, i64)>(
        "SELECT skill,level,start FROM of_native_life_study WHERE uid=$1 AND kind=$2",
    )
    .bind(uid)
    .bind(kind)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .map(|(id, lv, start)| (id as u32, (lv as u32, start)))
    .collect::<Map<_, _>>();
    Ok(c.skill_order
        .iter()
        .map(|id| {
            let (lv, time) = states.get(id).copied().unwrap_or_default();
            entry(*id, lv, time)
        })
        .collect())
}
pub(super) async fn listing(
    tx: &mut Tx<'_>,
    uid: i64,
    q: pb::GetLifeSkillReq,
) -> Result<Reply, sqlx::Error> {
    let mut result = pb::GetLifeSkillRsp::default();
    let Some(c) = get()?.careers.get(&q.life_type) else {
        return Ok(rsp!(result, 3));
    };
    result.life_type = q.life_type;
    result.skill_info = entries(tx, uid, q.life_type, c).await?;
    Ok(rsp!(result, OK))
}
pub(super) async fn learned(
    tx: &mut Tx<'_>,
    uid: i64,
    kind: i32,
) -> Result<impl Iterator<Item = &'static Value>, sqlx::Error> {
    let c = &get()?.careers[&kind];
    let rows = sqlx::query_as::<_, (i64, i64)>(
        "SELECT skill,level FROM of_native_life_study WHERE uid=$1 AND kind=$2 AND level>0",
    )
    .bind(uid)
    .bind(kind)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(move |(id, lv)| c.skills.get(&(id as u32))?.get(lv as usize - 1)))
}

pub(super) async fn start(
    tx: &mut Tx<'_>,
    uid: i64,
    stamp: i64,
    q: pb::LifeSkillLevelUpReq,
    out: &mut Frames,
) -> Result<Reply, sqlx::Error> {
    let (kind, id) = (q.life_type, q.skill_id);
    let mut result = pb::LifeSkillLevelUpRsp {
        is_force_study: q.is_force_study,
        ..Default::default()
    };
    let cfg = get()?;
    let Some(c) = cfg.careers.get(&kind) else {
        return Ok(rsp!(result, 3));
    };
    let Some(tiers) = c.skills.get(&id).filter(|a| !a.is_empty()) else {
        return Ok(rsp!(result, 250));
    };
    let (level, due) = sqlx::query_as::<_, (i64, i64)>(
        "SELECT level,due FROM of_native_life_study WHERE uid=$1 AND kind=$2 AND skill=$3",
    )
    .bind(uid)
    .bind(kind)
    .bind(i64::from(id))
    .fetch_optional(&mut **tx)
    .await?
    .unwrap_or_default();
    let mut costs = vec![];
    let (new_level, start, end) = if q.is_force_study {
        if due == 0 {
            return Ok(rsp!(result, if level > 0 { 1375 } else { 3 }));
        }
        let cost = ((due - stamp).max(0) * cfg.fast_rate + 30) / 60;
        if cost > 0 {
            costs.push((cfg.fast_id, cost));
        }
        (level + 1, 0, 0)
    } else {
        if due > 0 {
            return Ok(rsp!(result, 1373));
        }
        if sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM of_native_life_study WHERE uid=$1 AND kind=$2 AND due>0)",
        )
        .bind(uid)
        .bind(kind)
        .fetch_one(&mut **tx)
        .await?
        {
            return Ok(rsp!(result, 1374));
        }
        let Some(r) = tiers.get(level as usize) else {
            return Ok(rsp!(result, 1377));
        };
        if i64::from(num(r, "level", 0)) != level + 1 {
            return Ok(rsp!(result, 12));
        }
        if base(tx, uid, kind).await?.level < num(r, c.need_level, 1) {
            return Ok(rsp!(result, 251));
        }
        add(
            &mut costs,
            num(r, "need_currency_i_d", 0),
            num(r, "need_currency_count", 0).into(),
        );
        for item in list(r, &format!("{}_need_item", c.prefix)) {
            add(
                &mut costs,
                num(item, "need_item_i_d", 0),
                num(item, "need_item_count", 0).into(),
            );
        }
        (level, stamp, stamp + i64::from(num(r, "need_time", 0)))
    };
    let mut trade = Trade::load(
        tx,
        uid,
        &costs.iter().map(|v| i64::from(v.0)).collect::<Vec<_>>(),
    )
    .await?;
    if let Err(s) = pay(&mut trade, &costs) {
        return Ok(rsp!(result, s));
    }
    sqlx::query("INSERT INTO of_native_life_study VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(uid,kind,skill) DO UPDATE SET level=excluded.level,start=excluded.start,due=excluded.due")
        .bind(uid).bind(kind).bind(i64::from(id)).bind(new_level).bind(start).bind(end).execute(&mut **tx).await?;
    let state = pb::LifeSkill {
        life_type: kind,
        life_skill_info: vec![entry(id, new_level as u32, start)],
    };
    if q.is_force_study {
        out.push((
            1376,
            0,
            pb::LifeSkillLevelUpNotice {
                status: OK,
                life_skills: vec![state.clone()],
                ..Default::default()
            }
            .encode_to_vec(),
        ));
        crafts::studied(tx, uid, kind, stamp, out).await?;
    }
    result.life_skills = Some(state);
    if !costs.is_empty() {
        let mut pack = trade.save(tx, uid).await?;
        order(&mut pack, &costs);
        result.items = pack.items.clone();
        out.push((1400, 0, pack.encode_to_vec()));
    }
    Ok(rsp!(result, OK))
}
