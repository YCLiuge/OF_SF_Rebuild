use super::*;
fn ids(v: &Value, limit: usize) -> Result<BTreeSet<u32>> {
    rows(v, limit)?.iter().map(num).collect()
}
fn maximum(v: &mut BTreeMap<u32, u32>, id: u32, n: u32) {
    if n > 0 {
        let old = v.entry(id).or_default();
        *old = (*old).max(n);
    }
}
pub(super) fn validate(c: &Catalog, data: &Value, p: &mut Value, counts: &mut Value) -> Result<()> {
    if let Some(v) = data.get("badge_tree") {
        let keys = &["pages", "achievements", "claimed"];
        keyset(v, keys, keys)?;
        let mut pages = BTreeSet::new();
        let mut progress = BTreeMap::new();
        let mut eligible = BTreeSet::new();
        let mut rewards = BTreeSet::new();
        for r in entries(c, "MoonStone", "stone_unlock_data") {
            for n in list(&r["stone_unlock_data_group_info"]) {
                eligible.extend(list(&n["unlock_achieve_i_d"]).iter().map(at));
            }
        }
        for r in entries(c, "MoonStone", "stone_reward_quest_data") {
            for a in list(&r["stone_reward_quest_data_group_info"]) {
                let id = at(&a["achieve_condition_i_d"]);
                if id != 0 {
                    rewards.insert(id);
                }
            }
        }
        eligible.extend(rewards.iter());
        for r in rows(&v["pages"], 16)? {
            let r = row(r, 3)?;
            let page = num(&r[0])?;
            ids(&r[1], 256)?;
            if r[2].as_bool().ok_or_else(bad)?
                && entries(c, "MoonStone", "stone_area_data")
                    .iter()
                    .any(|v| at(&v["scene_i_d"]) == page)
            {
                pages.insert(page);
            }
        }
        for r in rows(&v["achievements"], 2048)? {
            let (id, n) = pair(r)?;
            if eligible.contains(&id) {
                if let Some(goal) = c.row("Achieve", "achieve", id) {
                    maximum(&mut progress, id, n.min(at(&goal["count_param"])));
                }
            }
        }
        let claimed = ids(&v["claimed"], 2048)?
            .intersection(&rewards)
            .copied()
            .collect::<Vec<_>>();
        if !pages.is_empty() || !claimed.is_empty() || !progress.is_empty() {
            for (k, n) in [
                ("星云树已领奖页面", pages.len()),
                ("星云树成就进度", progress.len()),
                ("星云树已领成就", claimed.len()),
            ] {
                if n > 0 {
                    counts[k] = json!(n);
                }
            }
            p["badge_tree"] = json!({"pages":pages.into_iter().map(|s|json!([s,[],true])).collect::<Vec<_>>(),"achievements":progress.into_iter().collect::<Vec<_>>(),"claimed":claimed});
        }
    }
    if let Some(v) = data.get("character_achievements") {
        let roster: BTreeSet<_> = list(&p["heroes"]).iter().map(|r| at(&r[0])).collect();
        let mut actors = BTreeMap::<u32, (BTreeSet<u32>, BTreeSet<u32>, BTreeMap<u32, u32>)>::new();
        for r in rows(v, 100)? {
            let r = row(r, 4)?;
            let id = num(&r[0])?;
            if !roster.contains(&id) {
                continue;
            }
            let def = c.row("Character", "character", id).ok_or_else(bad)?;
            let objectives = c.row(
                "Character",
                "character_achieve",
                at(&def["character_achieve_i_d"]),
            );
            let tier = c.row(
                "Character",
                "character_achieve_reward",
                at(&def["achieve_reward_i_d"]),
            );
            let targets: BTreeMap<_, _> = objectives
                .into_iter()
                .flat_map(|v| list(&v["achieve_info"]))
                .map(|g| at(&g["achieve_i_d"]))
                .filter_map(|id| Some((id, at(&c.row("Achieve", "achieve", id)?["count_param"]))))
                .collect();
            let tiers: BTreeSet<_> = tier
                .into_iter()
                .flat_map(|v| list(&v["achieve_reward_info"]))
                .filter(|r| at(&r["reward_item_i_d"]) != 0)
                .map(|r| at(&r["num"]))
                .collect();
            let (badges, claimed, total) = actors.entry(id).or_default();
            badges.extend(
                ids(&r[1], 128)?
                    .into_iter()
                    .filter(|id| targets.contains_key(id)),
            );
            claimed.extend(ids(&r[2], 128)?.intersection(&tiers));
            for pair_ in rows(&r[3], 128)? {
                let (goal, n) = pair(pair_)?;
                maximum(total, goal, n.min(*targets.get(&goal).unwrap_or(&0)));
            }
        }
        let actors: Vec<_> = actors
            .into_iter()
            .filter(|(_, r)| !r.0.is_empty() || !r.1.is_empty() || !r.2.is_empty())
            .map(|(id, (badges, tiers, counts))| {
                json!([id, badges, tiers, counts.into_iter().collect::<Vec<_>>()])
            })
            .collect();
        if !actors.is_empty() {
            counts["纪念日进度"] = json!(actors.len());
            p["character_achievements"] = json!(actors);
        }
    }
    if let Some(v) = data.get("achievement_book") {
        let keys = &["individual", "groups", "dates"];
        keyset(v, keys, keys)?;
        let claimable: BTreeSet<_> = entries(c, "AchieveQuest", "achieve_quest")
            .iter()
            .filter(|r| at(&r["reward_i_d"]) != 0)
            .map(|r| at(&r["achieve_group_i_d"]))
            .filter(|id| c.row("AchieveQuest", "achieve_quest_group", *id).is_some())
            .collect();
        let groups = ids(&v["groups"], 2048)?
            .intersection(&claimable)
            .copied()
            .collect::<Vec<_>>();
        let individual = ids(&v["individual"], 2048)?
            .into_iter()
            .filter(|k| crate::progress::book_threshold(*k).is_some())
            .collect::<Vec<_>>();
        let mut dates = BTreeMap::new();
        let max = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            + 86400;
        for d in rows(&v["dates"], 2048)? {
            let d = row(d, 2)?;
            let k = num(&d[0])?;
            let time = number(&d[1], i64::MAX as u64)?;
            if (1672531200..=max).contains(&time) && crate::progress::book_threshold(k).is_some() {
                let t = dates.entry(k).or_insert(time);
                *t = (*t).min(time);
            }
        }
        if !dates.is_empty() {
            counts["成就获得日期"] = json!(dates.len());
        }
        if !dates.is_empty() || !groups.is_empty() || !individual.is_empty() {
            p["achievement_book"] = json!({"dates":dates.into_iter().collect::<Vec<_>>(),"groups":groups,"individual":individual});
        }
    }
    Ok(())
}
async fn claims(tx: &mut Tx<'_>, uid: i64, system: &str, ids: Vec<i64>) -> Result<()> {
    if !ids.is_empty() {
        sqlx::query("INSERT INTO of_native_goal_claims SELECT $1,$2,unnest($3::bigint[]) ON CONFLICT DO NOTHING").bind(uid).bind(system).bind(ids).execute(&mut **tx).await?;
    }
    Ok(())
}
pub(super) async fn apply(
    c: &Catalog,
    tx: &mut Tx<'_>,
    uid: i64,
    p: &Value,
    repair: bool,
) -> Result<()> {
    let mut counts = BTreeMap::new();
    if !repair {
        let tree = &p["badge_tree"];
        claims(
            tx,
            uid,
            "badge_page",
            list(&tree["pages"])
                .iter()
                .map(|r| i64::from(at(&r[0])))
                .collect(),
        )
        .await?;
        claims(
            tx,
            uid,
            "badge_achieve",
            list(&tree["claimed"])
                .iter()
                .map(|r| i64::from(at(r)))
                .collect(),
        )
        .await?;
        for r in list(&tree["achievements"]) {
            let (k, n) = pair(r)?;
            maximum(&mut counts, k, n);
        }
        if let Some(rows) = p["character_achievements"].as_array() {
            let mut chars = crate::economy::characters(&mut **tx, uid).await?;
            for r in rows {
                let id = at(&r[0]);
                let actor = chars
                    .iter_mut()
                    .find(|x| x.character_id == id)
                    .ok_or_else(bad)?;
                actor
                    .rewarded_achievement_id_lst
                    .extend(list(&r[1]).iter().map(at));
                actor.rewarded_achievement_id_lst.sort_unstable();
                actor.rewarded_achievement_id_lst.dedup();
                actor.reward_index_lst.extend(list(&r[2]).iter().map(at));
                actor.reward_index_lst.sort_unstable();
                actor.reward_index_lst.dedup();
                sqlx::query("INSERT INTO of_native_econ_characters VALUES($1,$2,$3) ON CONFLICT(uid,character_id) DO UPDATE SET payload=excluded.payload").bind(uid).bind(i64::from(id)).bind(actor.encode_to_vec()).execute(&mut **tx).await?;
                for q in list(&r[3]) {
                    let (k, n) = pair(q)?;
                    maximum(&mut counts, k, n);
                }
            }
        }
    }
    let book = &p["achievement_book"];
    let mut finished = BTreeSet::new();
    for r in list(&book["dates"]) {
        let key = at(&r[0]);
        let t = r[1].as_i64().ok_or_else(bad)?;
        sqlx::query("INSERT INTO of_native_achievement_dates(uid,achievement,finished) VALUES($1,$2,$3) ON CONFLICT(uid,achievement) DO UPDATE SET finished=CASE WHEN of_native_achievement_dates.finished<1672531200 THEN excluded.finished ELSE least(of_native_achievement_dates.finished,excluded.finished) END").bind(uid).bind(i64::from(key)).bind(t).execute(&mut **tx).await?;
        finished.insert(key);
    }
    let individual: Vec<_> = list(&book["individual"]).iter().map(at).collect();
    finished.extend(&individual);
    claims(
        tx,
        uid,
        "achieve_one",
        individual.into_iter().map(i64::from).collect(),
    )
    .await?;
    let groups: Vec<_> = list(&book["groups"]).iter().map(at).collect();
    for id in &groups {
        if let Some(g) = c.row("AchieveQuest", "achieve_quest_group", *id) {
            finished.extend(
                list(&g["achieve_quest_group_info"])
                    .iter()
                    .map(|g| at(&g["achieve_condition_i_d"])),
            );
        }
    }
    claims(
        tx,
        uid,
        "achieve_group",
        groups.into_iter().map(i64::from).collect(),
    )
    .await?;
    for id in finished {
        if let Some(n) = crate::progress::book_threshold(id) {
            maximum(&mut counts, id, n as u32);
        }
    }
    let (keys, values): (Vec<i64>, Vec<i64>) = counts
        .into_iter()
        .map(|(k, n)| (i64::from(k), i64::from(n)))
        .unzip();
    sqlx::query("INSERT INTO of_native_econ_achievements SELECT $1,* FROM unnest($2::bigint[],$3::bigint[]) ON CONFLICT(uid,achievement) DO UPDATE SET count=greatest(of_native_econ_achievements.count,excluded.count)").bind(uid).bind(keys).bind(values).execute(&mut **tx).await?;
    crate::progress::book::merge_import_history(tx, uid, p["achievements_observed_at"].as_i64())
        .await?;
    Ok(())
}
