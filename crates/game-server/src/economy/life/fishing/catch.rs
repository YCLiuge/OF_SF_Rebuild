use super::*;

async fn milestones(
    tx: &mut Tx<'_>,
    uid: i64,
    cast: &Cast,
    catches: &[(u32, u32)],
    out: &mut Frames,
) -> Result<(), sqlx::Error> {
    let cfg = get()?;
    let career = &cfg.careers[&2];
    let mut life = base(tx, uid, 2).await?;
    let tier = career
        .levels
        .get(&life.level)
        .ok_or_else(|| invalid("unknown fishing level"))?;
    let daily = list(tier, "fishing_level_quest")
        .iter()
        .map(|v| (num(v, "achieve_condition_i_d", 0), v))
        .collect::<Map<_, _>>();
    let mut atlas = Set::new();
    let mut species_totals = Map::new();
    let mut numbers: Map<(u32, u32), u32> = Map::new();
    numbers.insert((if catches.is_empty() { 27 } else { 26 }, 0), 1);
    if !catches.is_empty() {
        numbers.insert((30, if cast.day { 1 } else { 2 }), 1);
    }
    for &(id, n) in catches {
        let row = &career.recipes[&id];
        atlas.extend(
            list(row, "fish_achieve_rewards")
                .iter()
                .map(|v| num(v, "achieve_condition_i_d", 0)),
        );
        *numbers.entry((28, id)).or_default() += n;
        *numbers
            .entry((31, num(row, "new_size_type", 0)))
            .or_default() += n;
        species_totals.insert(id, pictorial::add_book(tx, uid, 2, id, n).await?);
    }
    let mut changed = vec![];
    let mut published = vec![];
    let mut advances = Vec::new();
    let ids = daily
        .keys()
        .chain(&atlas)
        .chain(&cfg.angling.published)
        .copied()
        .collect::<Set<_>>();
    let totals=sqlx::query_as::<_,(i64,i64)>("SELECT achievement,count FROM of_native_econ_achievements WHERE uid=$1 AND achievement=ANY($2)").bind(uid).bind(ids.iter().copied().map(i64::from).collect::<Vec<_>>()).fetch_all(&mut **tx).await?.into_iter().collect::<Map<_,_>>();
    for aid in ids {
        let Some(rule) = cfg.goals.get(&aid) else {
            continue;
        };
        let event = num(rule, "new_achieve_condition", 0);
        let param = list(rule, "param")
            .first()
            .and_then(|p| p.as_u64())
            .unwrap_or(if aid == 100210901 && event == 31 {
                3
            } else {
                0
            }) as u32;
        let Some(n) = numbers.get(&(event, param)) else {
            continue;
        };
        let old = totals.get(&i64::from(aid)).copied().unwrap_or_default() as u32;
        let mut count = old.saturating_add(*n);
        if event == 28 && atlas.contains(&aid) {
            count = count.max(species_totals.get(&param).copied().unwrap_or_default());
        }
        let count = count.min(if daily.contains_key(&aid) {
            u32::MAX
        } else {
            num(rule, "count_param", 1)
        });
        if count <= old {
            continue;
        }
        crafts::set_count(tx, uid, aid, count).await?;
        let a = pb::Achieve {
            achieve_id: aid,
            count: count.into(),
        };
        if atlas.contains(&aid) || daily.contains_key(&aid) {
            changed.push(a)
        }
        if cfg.angling.published.contains(&aid) {
            published.push(a)
        }
        if let Some(task) = daily.get(&aid) {
            advances.push(daily::Advance { id: aid, old, next: count, task });
        }
    }
    let stamp: i64 = sqlx::query_scalar("SELECT floor(extract(epoch FROM transaction_timestamp()))::bigint")
        .fetch_one(&mut **tx).await?;
    let xp = daily::settle(tx, uid, 2, stamp, &advances, &mut changed).await?;
    if !published.is_empty() {
        out.push((
            1720,
            0,
            pb::AchieveNotice {
                status: OK,
                achieves: published,
                ..Default::default()
            }
            .encode_to_vec(),
        ));
    }
    if !changed.is_empty() {
        out.push((
            1378,
            0,
            pb::LifeAchieveNotice {
                status: OK,
                life_achieves: vec![pb::LifeAchieve {
                    life_type: 2,
                    life_achieve: changed,
                    ..Default::default()
                }],
            }
            .encode_to_vec(),
        ));
    }
    crafts::gain_proficiency(tx, uid, &mut life, xp, out).await
}
pub(super) async fn settle(
    tx: &mut Tx<'_>,
    uid: i64,
    cast: &Cast,
    r: &mut pb::FishingResultNotice,
    out: &mut Frames,
) -> Result<i32, sqlx::Error> {
    let cfg = get()?;
    let career = &cfg.careers[&2];
    let mut catches = vec![];
    for fish in &cast.preview.fish_infos {
        if let Some((_, n)) = catches.iter_mut().find(|(id, _)| *id == fish.i_d) {
            *n += 1u32
        } else {
            catches.push((fish.i_d, 1u32))
        }
    }
    let costs = [cast.energy, (cast.bait, 1)];
    let mut rewards = Vec::with_capacity(catches.len());
    for &(fish, n) in &catches {
        add(
            &mut rewards,
            num(&career.recipes[&fish], "item_i_d", 0),
            i64::from(n),
        );
    }
    let keys: Vec<_> = costs.iter().chain(&rewards).copied().collect();
    let mut trade = Trade::load(
        tx,
        uid,
        &keys.iter().map(|p| i64::from(p.0)).collect::<Vec<_>>(),
    )
    .await?;
    // A pending cast reserves no BP. Other life actions can use the last
    // point before the hook resolves, so use the same debit rules here.
    if let Err(status) = pay(&mut trade, &costs) {
        return Ok(status);
    }
    for (id, diff) in rewards {
        if let Err(s) = trade.change(id, diff) {
            return Ok(s);
        }
    }
    if cast.instance != 0 {
        let Some(mut item) = rod::weapon(tx, uid, cast.instance).await? else {
            return Ok(1443);
        };
        let Some(pb::item_info::Item::Weapon(w)) =
            item.main_item.as_mut().and_then(|m| m.item.as_mut())
        else {
            return Ok(1443);
        };
        if w.weapon_id != cast.rod || w.instance_id != cast.instance {
            return Ok(1443);
        }
        if w.durability == 0 {
            return Ok(2);
        }
        if cast.preview.cost_endurance > 0 {
            w.durability = w.durability.saturating_sub(cast.preview.cost_endurance);
            sqlx::query("INSERT INTO of_native_econ_items(uid,instance,item_key,payload) VALUES($1,true,$2,$3) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload").bind(uid).bind(i64::from(cast.instance)).bind(item.encode_to_vec()).execute(&mut **tx).await?;
            r.items.push(item);
        }
    } else if cast.preview.cost_endurance > 0 {
        if cast.rod == 1006001 {
            sqlx::query("INSERT INTO of_native_econ_tool_wear VALUES($1,$2) ON CONFLICT(uid) DO UPDATE SET legacy_wear=of_native_econ_tool_wear.legacy_wear+excluded.legacy_wear").bind(uid).bind(i64::from(cast.preview.cost_endurance)).execute(&mut **tx).await?;
        } else {
            sqlx::query("INSERT INTO of_native_life_rod_wear VALUES($1,$2,$3) ON CONFLICT(uid,item) DO UPDATE SET wear=of_native_life_rod_wear.wear+excluded.wear").bind(uid).bind(i64::from(cast.rod)).bind(i64::from(cast.preview.cost_endurance)).execute(&mut **tx).await?;
        }
    }
    let mut pack = trade.save(tx, uid).await?;
    order(&mut pack, &keys);
    r.items.extend(pack.items);
    pack.items = r.items.clone();
    out.push((1400, 0, pack.encode_to_vec()));
    milestones(tx, uid, cast, &catches, out).await?;
    if !catches.is_empty() {
        out.extend(
            prayer::record(tx, uid, 26, &[], 1)
                .await?
                .into_iter()
                .map(|(id, v)| (id, 0, v)),
        );
    }
    Ok(OK)
}
pub(in crate::economy) async fn fragments(
    tx: &mut Tx<'_>,
    uid: i64,
    source:u32,
    out: &mut Frames,
) -> Result<(), sqlx::Error> {
    let policy = crate::management::rules::active();
    if !OsRng.gen_ratio(policy.activity_fragment_percent, 100) {
        return Ok(());
    }
    let qty = if policy.activity_fragment_quantity > 0 {
        i64::from(policy.activity_fragment_quantity)
    } else {
        match shop::life_rewards(tx, uid, 107).await?.as_deref() {
            Some([(124, n)]) => *n,
            _ => return Ok(()),
        }
    };
    let mut trade = Trade::load(tx, uid, &[124]).await?;
    let Ok(delta) = trade.change(124, qty) else {
        return Ok(());
    };
    let pack = trade.save(tx, uid).await?;
    out.push((
        2742,
        0,
        pb::MoonQuestGamePlayRewardNotice {
            status: OK,
            id: source,
            rewards: vec![delta],
        }
        .encode_to_vec(),
    ));
    out.push((1400, 0, pack.encode_to_vec()));
    Ok(())
}
