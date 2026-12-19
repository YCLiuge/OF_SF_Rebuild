use super::*;
const GROUPS: &[(u32, u32)] = &[(1, 2), (3, 8), (5, 6), (6, 1), (7, 3), (8, 4), (9, 5)];
fn markers(c: &Catalog) -> BTreeMap<u32, BTreeMap<u32, u32>> {
    let mut found = BTreeMap::<u32, BTreeMap<u32, u32>>::new();
    for (s, groups) in c
        .raw("StoryMapPoints")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        let Some(scene) = s.parse().ok() else {
            continue;
        };
        for (g, items) in groups.as_object().into_iter().flatten() {
            let Some(group) = g.parse::<u32>().ok().filter(|n| *n != 12) else {
                continue;
            };
            for i in list(items) {
                found.entry(at(i)).or_default().insert(scene, group);
            }
        }
    }
    found
}
fn capacities(c: &Catalog, scene: u32) -> BTreeMap<u32, u32> {
    c.row("Scene", "scene_progress", scene)
        .map(|r| {
            list(&r["scene_progress_info"])
                .iter()
                .map(|t| (at(&t["new_progress_type"]), at(&t["total"])))
                .collect()
        })
        .unwrap_or_default()
}
fn records<'a>(v: &'a Value, k: &str, max: usize) -> Result<&'a [Value]> {
    if let Some(a) = v.get(k) {
        Ok(rows(a, max)?)
    } else {
        Ok(&[])
    }
}
pub(super) fn validate(
    c: &Catalog,
    data: &Value,
    p: &mut Value,
    counts: &mut Value,
    scene: u32,
) -> Result<()> {
    if let Some(v) = data.get("map_history") {
        keyset(v, &["points", "discoveries"], &["points", "discoveries"])?;
        let mut points = BTreeMap::<u32, u32>::new();
        for r in rows(&v["points"], 128)? {
            let (s, n) = pair(r)?;
            let cap = capacities(c, s);
            if n > 0 && !cap.is_empty() {
                let entry = points.entry(s).or_default();
                *entry = (*entry).max(n.min(cap.values().sum()));
            }
        }
        let known = markers(c);
        let ids = rows(&v["discoveries"], 14000)?
            .iter()
            .map(num)
            .collect::<Result<BTreeSet<_>>>()?;
        let discovered = ids
            .into_iter()
            .filter_map(|id| {
                let places = known.get(&id)?;
                if places.len() != 1 {
                    return None;
                }
                let (&s, &g) = places.first_key_value()?;
                GROUPS
                    .contains(&(
                        g,
                        at(&c.row("CollectionItem", "collection_item", id)?["new_collection_type"]),
                    ))
                    .then_some((s, g, id))
            })
            .collect::<Vec<_>>();
        if !points.is_empty() || !discovered.is_empty() {
            counts["地图探索进度"] = json!(points.len());
            counts["地图已发现点位"] = json!(discovered.len());
            p["map_history"] =
                json!({"points":points.into_iter().collect::<Vec<_>>(),"discoveries":discovered});
        }
    }
    let Some(v) = data.get("field_progress") else {
        return Ok(());
    };
    keyset(
        v,
        &[
            "scene",
            "devices",
            "goals",
            "collectibles",
            "riddles",
            "challenges",
        ],
        &["scene"],
    )?;
    if scene == 0 || num(&v["scene"])? != scene {
        return Err(bad());
    }
    let mut devices = BTreeMap::new();
    let mut targets = BTreeMap::<(u32, u32), BTreeSet<u32>>::new();
    let mut points = BTreeSet::new();
    if let Some(area) = c.row("Area", "area_data", scene) {
        for d in list(&area["area_data_group"]) {
            let aid = at(&d["area_i_d"]);
            if let Some(levels) = c.row("Area", "area_level_data", at(&d["area_level_i_d"])) {
                for tier in list(&levels["area_level_data_group"]) {
                    let goals = targets.entry((aid, at(&tier["level"]))).or_default();
                    if let Some(pool) =
                        c.row("Area", "area_mission_data", at(&tier["mission_pool_i_d"]))
                    {
                        goals.extend(
                            list(&pool["area_mission_data_group"])
                                .iter()
                                .map(|r| at(&r["achieve_condition_i_d"]))
                                .filter(|n| *n != 0),
                        );
                    }
                }
            }
            if let Some(rel) = c.row("Area", "area_relation_data", at(&d["relevance_pool_i_d"])) {
                for r in list(&rel["area_relation_data_group"]) {
                    for (k, field) in [
                        "collect_file_i_d",
                        "collect_item_i_d",
                        "collect_book_i_d",
                        "collect_tape_i_d",
                        "collect_portal_i_d",
                        "collect_data_i_d",
                    ]
                    .iter()
                    .enumerate()
                    {
                        points.insert((k as u32 + 1, at(&r[*field])));
                    }
                }
            }
        }
    }
    let mut state = json!({"scene":scene,"devices":[],"goals":[],"riddles":[],"collectibles":[],"challenges":[]});
    for r in records(v, "devices", 120)? {
        let (id, status, lvl) = triple(r)?;
        if status <= 1
            && (scene, id) != (100, 101)
            && targets.contains_key(&(id, lvl))
            && !devices.contains_key(&id)
        {
            devices.insert(id, lvl);
            state["devices"].as_array_mut().unwrap().push(r.clone());
        }
    }
    let mut seen = BTreeSet::new();
    for r in records(v, "goals", 1024)? {
        let (id, goal, n) = triple(r)?;
        if n > 0
            && devices
                .get(&id)
                .is_some_and(|lvl| targets[&(id, *lvl)].contains(&goal))
            && seen.insert(goal)
        {
            let rule = c.row("Achieve", "achieve", goal).ok_or_else(bad)?;
            state["goals"].as_array_mut().unwrap().push(json!([
                id,
                goal,
                n.min(at(&rule["count_param"]))
            ]));
        }
    }
    seen.clear();
    for r in records(v, "collectibles", 2048)? {
        let (k, id, status) = triple(r)?;
        if status <= 1
            && points.contains(&(k, id))
            && c.row("CollectionItem", "collection_item", id)
                .is_some_and(|i| at(&i["new_collection_type"]) == k)
            && seen.insert(id)
        {
            state["collectibles"]
                .as_array_mut()
                .unwrap()
                .push(r.clone());
        }
    }
    let riddles = records(v, "riddles", 512)?
        .iter()
        .map(num)
        .collect::<Result<BTreeSet<_>>>()?;
    for id in riddles {
        if let Some(r) = c.row("Riddle", "riddle", id) {
            let map = match r["asset_full_name"]
                .as_str()
                .unwrap_or("")
                .split('/')
                .nth(2)
            {
                Some("SceneChristmas") => 1001,
                Some("SceneHotpot") => 1002,
                _ => (id % 100000 / 1000).max(1),
            };
            if map == scene {
                state["riddles"].as_array_mut().unwrap().push(id.into());
            }
        }
    }
    let mut best = BTreeMap::<u32, u32>::new();
    for r in records(v, "challenges", 512)? {
        let (id, t) = pair(r)?;
        if t > 0
            && c.row("Challenge", "challenge", id)
                .is_some_and(|v| at(&v["scene_i_d"]) == scene)
        {
            let t0 = best.entry(id).or_insert(t);
            *t0 = (*t0).min(t);
        }
    }
    state["challenges"] = json!(best.into_iter().collect::<Vec<_>>());
    let mut any = false;
    for (k, label) in [
        ("devices", "区域装置"),
        ("goals", "区域目标"),
        ("collectibles", "区域收藏点"),
        ("riddles", "世界挑战"),
        ("challenges", "限时挑战"),
    ] {
        let n = list(&state[k]).len();
        if n > 0 {
            any = true;
            counts[label] = json!(n);
        }
    }
    if any {
        p["field_progress"] = state;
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
    let v = &p["field_progress"];
    let scene = i64::from(at(&v["scene"]));
    if !repair {
        for r in list(&v["devices"]) {
            let (a, s, l) = triple(r)?;
            let area = pb::AreaData {
                area_id: a,
                area_state: s as i32,
                level: l,
                ..Default::default()
            };
            sqlx::query("INSERT INTO of_native_region_devices VALUES($1,$2,$3,$4) ON CONFLICT(uid,scene,area) DO UPDATE SET payload=excluded.payload").bind(uid).bind(scene).bind(i64::from(a)).bind(area.encode_to_vec()).execute(&mut **tx).await?;
        }
        for r in list(&v["goals"]) {
            sqlx::query("INSERT INTO of_native_scoped_area_goals VALUES($1,$2,$3,$4) ON CONFLICT(uid,scene,goal) DO UPDATE SET progress=excluded.progress").bind(uid).bind(scene).bind(r[1].as_i64()).bind(r[2].as_i64()).execute(&mut **tx).await?;
        }
        for r in list(&v["collectibles"]) {
            let (k, id, s) = triple(r)?;
            let v = pb::PbCollectionRewardData {
                item_id: id,
                status: s as i32,
            };
            sqlx::query("INSERT INTO of_native_world_collections VALUES($1,$2,$3,$4) ON CONFLICT(uid,item) DO UPDATE SET kind=excluded.kind,payload=excluded.payload").bind(uid).bind(i64::from(id)).bind(k as i32).bind(v.encode_to_vec()).execute(&mut **tx).await?;
            if s == 1 {
                sqlx::query("INSERT INTO of_native_goal_claims VALUES($1,'collection',$2) ON CONFLICT DO NOTHING").bind(uid).bind(i64::from(id)).execute(&mut **tx).await?;
            }
        }
        for id in list(&v["riddles"]) {
            sqlx::query("INSERT INTO of_native_field_activity(uid,scene,kind,point,state,wins) VALUES($1,$2,1,$3,1,1) ON CONFLICT DO NOTHING").bind(uid).bind(scene).bind(id.as_i64()).execute(&mut **tx).await?;
        }
        for r in list(&v["challenges"]) {
            let (id, t) = pair(r)?;
            let d = c.row("Challenge", "challenge", id).ok_or_else(bad)?;
            let stars = ["star_timer1", "star_timer2", "star_timer3"]
                .iter()
                .filter(|k| u64::from(t) <= 1000 * u64::from(at(&d[**k])))
                .count() as u32;
            let b = pb::ChallengeData {
                challenge_id: id,
                use_time: t,
                state: 1,
                star: stars,
            };
            sqlx::query("INSERT INTO of_native_challenges VALUES($1,$2,$3,$4) ON CONFLICT(uid,scene,point) DO UPDATE SET payload=excluded.payload").bind(uid).bind(scene).bind(i64::from(id)).bind(b.encode_to_vec()).execute(&mut **tx).await?;
        }
    }
    let maps = &p["map_history"];
    let mut floors: BTreeMap<_, _> = list(&maps["points"])
        .iter()
        .map(pair)
        .collect::<Result<_>>()?;
    let (mut scenes, mut groups, mut ids) = (vec![], vec![], vec![]);
    for m in list(&maps["discoveries"]) {
        let (s, k, item) = triple(m)?;
        floors.entry(s).or_default();
        scenes.push(i64::from(s));
        groups.push(i64::from(k));
        ids.push(i64::from(item));
    }
    if !ids.is_empty() {
        sqlx::query("INSERT INTO of_native_map_markers SELECT $1,* FROM unnest($2::bigint[],$3::bigint[],$4::bigint[]) ON CONFLICT DO NOTHING").bind(uid).bind(scenes).bind(groups).bind(ids).execute(&mut **tx).await?;
    }
    for (s, floor) in floors {
        let caps = capacities(c, s);
        let groups:Vec<(i64,i64)>=sqlx::query_as("SELECT kind,count(*) FROM of_native_map_markers WHERE uid=$1 AND scene=$2 GROUP BY kind").bind(uid).bind(i64::from(s)).fetch_all(&mut **tx).await?;
        let points = groups
            .iter()
            .map(|(k, n)| (*n).min(i64::from(caps.get(&(*k as u32)).copied().unwrap_or(0))))
            .sum::<i64>()
            .max(i64::from(floor));
        sqlx::query("INSERT INTO of_native_map_progress VALUES($1,$2,$3) ON CONFLICT(uid,scene) DO UPDATE SET points=greatest(of_native_map_progress.points,excluded.points)").bind(uid).bind(i64::from(s)).bind(points).execute(&mut **tx).await?;
    }
    Ok(())
}
