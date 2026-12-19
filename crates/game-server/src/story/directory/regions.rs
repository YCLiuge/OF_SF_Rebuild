//! Device missions count only discoveries within each device's configured relations.
use super::*;
use serde::Deserialize;
use std::{collections::BTreeSet, sync::LazyLock};

#[derive(Deserialize)]
struct Device {
    group: u32,
    points: Map<u32, Vec<i64>>,
    tiers: Map<u32, Vec<u32>>,
}
#[derive(Deserialize)]
struct Atlas {
    regions: Map<u32, Map<u32, Device>>,
    scene_ids: BTreeSet<u32>,
}
static ATLAS: LazyLock<Atlas> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../regions.json")).expect("checked device relations")
});

async fn evidence(tx: &mut Tx<'_>, uid: i64, scene: u32, kind: u32, points: &[i64]) -> Result<u64> {
    if points.is_empty() {
        return Ok(0);
    }
    let map = i64::from(scene);
    let n:i64=match kind{
        11=>sqlx::query_scalar("SELECT count(*) FROM of_native_field_counters WHERE uid=$1 AND scene=$2 AND kind='scenic_spots' AND point=ANY($3)")
            .bind(uid).bind(map).bind(points).fetch_one(&mut **tx).await?,
        12..=17=>sqlx::query_scalar("SELECT count(*) FROM of_native_world_collections WHERE uid=$1 AND kind=$2 AND item=ANY($3)")
            .bind(uid).bind((kind-11) as i32).bind(points).fetch_one(&mut **tx).await?,
        18=>{
            let rows:Vec<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_challenges WHERE uid=$1 AND scene=$2 AND point=ANY($3)")
                .bind(uid).bind(map).bind(points).fetch_all(&mut **tx).await?;
            let mut count=0;
            for row in rows{if pb::ChallengeData::decode(row.as_slice())?.state==pb::BattleState::Finish as i32{count+=1;}}
            count
        }
        19=>sqlx::query_scalar("SELECT count(*) FROM of_native_field_activity WHERE uid=$1 AND scene=$2 AND kind=1 AND wins>0 AND point=ANY($3)")
            .bind(uid).bind(map).bind(points).fetch_one(&mut **tx).await?,
        _=>0,
    };
    Ok(n as u64)
}
async fn objectives(
    tx: &mut Tx<'_>,
    uid: i64,
    scene: u32,
    id: u32,
    level: u32,
) -> Result<Vec<pb::Achieve>> {
    let device = &ATLAS.regions[&scene][&id];
    let Some(goals) = device.tiers.get(&level) else {
        return Ok(vec![]);
    };
    let keys = goals.iter().copied().map(i64::from).collect::<Vec<_>>();
    let history: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT g.key,COALESCE(a.count,0),COALESCE(s.progress,0) FROM unnest($3::bigint[]) g(key)
        LEFT JOIN of_native_econ_achievements a ON a.uid=$1 AND a.achievement=g.key
        LEFT JOIN of_native_scoped_area_goals s ON s.uid=$1 AND s.scene=$2 AND s.goal=g.key",
    )
    .bind(uid)
    .bind(i64::from(scene))
    .bind(keys)
    .fetch_all(&mut **tx)
    .await?;
    let saved: Map<_, _> = history
        .into_iter()
        .map(|(id, global, local)| (id as u32, (global as u64, local as u64)))
        .collect();
    let mut totals = Map::new();
    let mut out = Vec::new();
    for &goal in goals {
        let rule = &cfg().objectives[&goal];
        let kind = rule.new_achieve_condition;
        let count = match totals.get(&kind) {
            Some(&n) => n,
            None => {
                let n = evidence(
                    tx,
                    uid,
                    scene,
                    kind,
                    device.points.get(&kind).map_or(&[][..], Vec::as_slice),
                )
                .await?;
                totals.insert(kind, n);
                n
            }
        };
        let (global, local) = saved[&goal];
        let baseline = if (12..=17).contains(&kind) && ATLAS.scene_ids.contains(&id) {
            0
        } else {
            global
        };
        out.push(pb::Achieve {
            achieve_id: goal,
            count: count
                .max(baseline)
                .max(local)
                .min(u64::from(rule.count_param)),
        });
    }
    Ok(out)
}
/// Login and step activation may see imported markers with a missing or stale
/// aggregate. They are evidence for the same total, never additional gains.
pub(super) async fn restored_progress(
    tx: &mut Tx<'_>,
    uid: i64,
    map: u32,
    target: u32,
) -> Result<u32> {
    let cap = cfg().scene_points[&map] as i64;
    let before = saved_points(tx, uid, map).await?;
    let progress = percent(before, cap);
    if progress >= target {
        return Ok(progress);
    }
    restore_markers(tx, uid, map).await?;
    let points = refresh_points(tx, uid, map, before, None).await?;
    Ok(percent(points, cap))
}

/// Earlier saves may contain the collection/device packet but no marker.
/// Only recover permanent discoveries with a known origin or an unambiguous ID.
async fn restore_markers(tx: &mut Tx<'_>, uid: i64, map: u32) -> Result<()> {
    let rows: Vec<(i64, Option<i32>, Vec<u8>, bool)> = sqlx::query_as(
        "SELECT c.item,c.kind,c.payload,o.scene IS NOT NULL
         FROM of_native_world_collections c LEFT JOIN of_native_collection_origin o USING(uid,item)
         WHERE c.uid=$1 AND c.item=ANY($3) AND (o.scene=$2 OR o.scene IS NULL)
         AND NOT EXISTS (SELECT FROM of_native_map_markers m WHERE m.uid=$1 AND m.scene=$2 AND m.point=c.item)
         UNION ALL
         SELECT a.area,NULL,a.payload,true FROM of_native_region_devices a
         WHERE a.uid=$1 AND a.scene=$2 AND NOT EXISTS (
            SELECT FROM of_native_map_markers m WHERE m.uid=$1 AND m.scene=$2 AND m.kind=12 AND m.point=a.area)",
    )
    .bind(uid)
    .bind(i64::from(map))
    .bind(cfg().scene_items.get(&map).map_or(&[][..], Vec::as_slice))
    .fetch_all(&mut **tx)
    .await?;
    let mut groups = Vec::new();
    let mut ids = Vec::new();
    for (point, kind, raw, located) in rows {
        let Ok(id) = u32::try_from(point) else {
            continue;
        };
        let group = kind.map_or(12, |k| collection_group(k as u32));
        if !cfg().map_markers.contains(&(map, group, id))
            || (!located && cfg().ambiguous_items.contains(&id))
        {
            continue;
        }
        let valid = match kind {
            Some(k) => pb::PbCollectionRewardData::decode(raw.as_slice())
                .is_ok_and(|c| c.item_id == id && (k != 8 || c.status == 1)),
            None => pb::AreaData::decode(raw.as_slice())
                .is_ok_and(|a| a.area_id == id && a.area_state == 1),
        };
        if valid {
            groups.push(i64::from(group));
            ids.push(point);
        }
    }
    if !ids.is_empty() {
        sqlx::query("INSERT INTO of_native_map_markers SELECT $1,$2,* FROM unnest($3::bigint[],$4::bigint[]) ON CONFLICT DO NOTHING")
            .bind(uid).bind(i64::from(map)).bind(groups).bind(ids).execute(&mut **tx).await?;
    }
    Ok(())
}

fn percent(points: i64, cap: i64) -> u32 {
    (points.clamp(0, cap).saturating_mul(10000) / cap) as u32
}

async fn saved_points(tx: &mut Tx<'_>, uid: i64, map: u32) -> Result<i64> {
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT points FROM of_native_map_progress WHERE uid=$1 AND scene=$2",
    )
    .bind(uid)
    .bind(i64::from(map))
    .fetch_optional(&mut **tx)
    .await?
    .unwrap_or(0))
}

async fn refresh_points(
    tx: &mut Tx<'_>,
    uid: i64,
    map: u32,
    before: i64,
    discovered: Option<u32>,
) -> Result<i64> {
    let counts: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT kind,count(*) FROM of_native_map_markers WHERE uid=$1 AND scene=$2 GROUP BY kind",
    )
    .bind(uid)
    .bind(i64::from(map))
    .fetch_all(&mut **tx)
    .await?;
    let (mut distinct, mut gain) = (0_i64, 0);
    for (kind, quantity) in counts {
        let max = cfg()
            .map_caps
            .get(&(map, kind as u32))
            .copied()
            .unwrap_or(0) as i64;
        distinct += quantity.min(max);
        if discovered == Some(kind as u32) && quantity <= max {
            gain = 1;
        }
    }
    let now = distinct
        .max(before.saturating_add(gain))
        .min(cfg().scene_points[&map] as i64);
    if now > before {
        sqlx::query("INSERT INTO of_native_map_progress VALUES($1,$2,$3) ON CONFLICT(uid,scene) DO UPDATE SET points=excluded.points")
            .bind(uid).bind(i64::from(map)).bind(now).execute(&mut **tx).await?;
    }
    Ok(now)
}

/// Called in the same player transaction as a new collection or device discovery.
/// Categories correspond to the client's minimap progress table.
pub(crate) async fn marker(
    tx: &mut Tx<'_>,
    p: &Peer,
    map: u32,
    group: u32,
    id: u32,
    out: &mut Frames,
) -> Result<()> {
    if !cfg().map_markers.contains(&(map, group, id)) {
        return Ok(());
    }
    let uid = i64::from(p.player.uid);
    let scene = i64::from(map);
    let added =
        sqlx::query("INSERT INTO of_native_map_markers VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING")
            .bind(uid)
            .bind(scene)
            .bind(i64::from(group))
            .bind(i64::from(id))
            .execute(&mut **tx)
            .await?
            .rows_affected()
            > 0;
    let cap = cfg().scene_points.get(&map).copied().unwrap_or(0) as i64;
    if !added || cap == 0 {
        return Ok(());
    }
    let before = saved_points(tx, uid, map).await?;
    let now = refresh_points(tx, uid, map, before, Some(group)).await?;
    if now <= before {
        return Ok(());
    }
    let Some(goals) = cfg().scene_goals.get(&map) else {
        return Ok(());
    };
    let previous = i64::from(percent(before, cap));
    let current = percent(now, cap);
    let crossed = goals
        .iter()
        .filter_map(|&id| {
            crate::progress::book_threshold(id)
                .filter(|&n| previous < n && n <= i64::from(current))
                .map(|n| (id, n as u64))
        })
        .collect();
    out.extend(
        crate::progress::observe(tx, uid, crossed)
            .await?
            .into_iter()
            .map(|(id, b)| (id, 0, b)),
    );
    events::advance_to(tx, p, goals, Some(current), out).await?;
    Ok(())
}
fn collection_group(kind: u32) -> u32 {
    match kind {
        2 => 1,
        8 => 3,
        6 => 5,
        1 => 6,
        3 => 7,
        4 => 8,
        5 => 9,
        _ => 0,
    }
}
pub(crate) async fn collected(
    tx: &mut Tx<'_>,
    p: &Peer,
    map: u32,
    item: u32,
    kind: u32,
    out: &mut Frames,
) -> Result<()> {
    let group = collection_group(kind);
    if group != 0 {
        marker(tx, p, map, group, item, out).await?;
    }
    if (1..=6).contains(&kind) {
        changed(tx, p, map, kind + 11, item, out).await?;
    }
    Ok(())
}
pub(crate) async fn changed(
    tx: &mut Tx<'_>,
    p: &Peer,
    map: u32,
    kind: u32,
    point: u32,
    out: &mut Frames,
) -> Result<()> {
    let Some(devices) = ATLAS.regions.get(&map) else {
        return Ok(());
    };
    let uid = i64::from(p.player.uid);
    let mut updates = Map::new();
    for (&id, d) in devices {
        let Some(points) = d
            .points
            .get(&kind)
            .filter(|v| v.binary_search(&i64::from(point)).is_ok())
        else {
            continue;
        };
        let level = current(tx, uid, map, id)
            .await?
            .map_or(1, |a| a.level.max(1));
        let Some(goals) = d.tiers.get(&level) else {
            continue;
        };
        if !goals
            .iter()
            .any(|id| cfg().objectives[id].new_achieve_condition == kind)
        {
            continue;
        }
        let n = evidence(tx, uid, map, kind, points).await?;
        for &goal in goals {
            let g = &cfg().objectives[&goal];
            if g.new_achieve_condition == kind {
                let value = n.min(u64::from(g.count_param));
                updates
                    .entry(goal)
                    .and_modify(|v: &mut u64| *v = (*v).max(value))
                    .or_insert(value);
            }
        }
    }
    out.extend(
        crate::progress::observe(tx, uid, updates.into_iter().collect())
            .await?
            .into_iter()
            .map(|(id, b)| (id, 0, b)),
    );
    Ok(())
}

async fn current(tx: &mut Tx<'_>, uid: i64, map: u32, id: u32) -> Result<Option<pb::AreaData>> {
    let row: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT payload FROM of_native_region_devices WHERE uid=$1 AND scene=$2 AND area=$3",
    )
    .bind(uid)
    .bind(i64::from(map))
    .bind(i64::from(id))
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.as_deref().map(pb::AreaData::decode).transpose()?)
}
async fn list(tx: &mut Tx<'_>, uid: i64, map: u32, id: u32) -> Result<pb::AreaAchieveListRsp> {
    let mut rsp = pb::AreaAchieveListRsp {
        status: 3,
        ..Default::default()
    };
    let mut owner = None;
    for (&scene, devices) in &ATLAS.regions {
        let Some(d) = devices.get(&id) else { continue };
        if map != scene && ATLAS.regions.get(&map).is_some_and(|r| r.contains_key(&id)) {
            continue;
        }
        let level = current(tx, uid, scene, id)
            .await?
            .map_or(1, |a| a.level.max(1));
        if let Some((_, group, other)) = owner {
            if group != d.group || other != level {
                return Ok(rsp);
            }
        } else {
            owner = Some((scene, d.group, level));
        }
    }
    if let Some((scene, _, level)) = owner {
        if !ATLAS.regions[&scene][&id].tiers.contains_key(&level) {
            rsp.status = 12;
            return Ok(rsp);
        }
        rsp.area_id = id;
        rsp.status = 1;
        rsp.achieves = objectives(tx, uid, scene, id, level).await?;
    }
    Ok(rsp)
}
fn show(scene: u32, area: &mut pb::AreaData) {
    area.items.clear();
    if (scene, area.area_id, area.level) == (1, 1006, 4) {
        area.items.extend(
            [(102, 10), (192, 10), (1, 300)].map(|(item_id, num)| pb::BaseItem { item_id, num }),
        );
    }
}
async fn upgrade(
    tx: &mut Tx<'_>,
    uid: i64,
    map: u32,
    id: u32,
    dungeon: bool,
    out: &mut Frames,
) -> Result<pb::AreaLevelUpRsp> {
    let mut r = pb::AreaLevelUpRsp {
        status: 3,
        ..Default::default()
    };
    let Some(d) = ATLAS.regions.get(&map).and_then(|r| r.get(&id)) else {
        return Ok(r);
    };
    if dungeon {
        return Ok(r);
    }
    r.status = 1420;
    let Some(mut a) = current(tx, uid, map, id).await? else {
        return Ok(r);
    };
    show(map, &mut a);
    r.area = Some(a.clone());
    if a.area_state != 1 {
        return Ok(r);
    }
    let level = a.level.max(1);
    if !d.tiers.contains_key(&level) {
        r.status = 12;
        return Ok(r);
    }
    if !d.tiers.contains_key(&(level + 1)) {
        r.status = 1422;
        return Ok(r);
    }
    if objectives(tx, uid, map, id, level)
        .await?
        .into_iter()
        .any(|a| a.count < u64::from(cfg().objectives[&a.achieve_id].count_param))
    {
        r.status = 1423;
        return Ok(r);
    }
    a.level = level + 1;
    a.items.clear();
    sqlx::query(
        "UPDATE of_native_region_devices SET payload=$4 WHERE uid=$1 AND scene=$2 AND area=$3",
    )
    .bind(uid)
    .bind(i64::from(map))
    .bind(i64::from(id))
    .bind(a.encode_to_vec())
    .execute(&mut **tx)
    .await?;
    show(map, &mut a);
    r.area = Some(a);
    r.achieves = objectives(tx, uid, map, id, level + 1).await?;
    if (map, id, level) == (1, 1006, 4) {
        let (items, frames) =
            economy::story_grant(tx, uid, &[(102, 10), (192, 10), (1, 300)], false).await?;
        r.items = items;
        out.extend(frames);
    }
    out.extend(
        crate::progress::increment(tx, uid, 140, crate::progress::Audience::Book)
            .await?
            .into_iter()
            .map(|(id, b)| (id, 0, b)),
    );
    r.status = 1;
    Ok(r)
}
pub(super) async fn handle(db: &PgPool, scene: &Scene, p: &Peer, req: &Packet) -> Result<bool> {
    let uid = i64::from(p.player.uid);
    let mut out = vec![];
    let mut updated = None;
    let map = scene.location(p).map_or(p.player.scene, |s| s.0);
    let mut tx = if req.msg_id == 1905 {
        store::lock(db, p).await?
    } else {
        db.begin().await?
    };
    match req.msg_id {
        1871 => {
            pb::SceneProcessListReq::decode(req.body.clone())?;
            let rows:Vec<(i64,i64)>=sqlx::query_as("SELECT scene,points FROM of_native_map_progress WHERE uid=$1 AND points>0 ORDER BY scene").bind(uid).fetch_all(&mut *tx).await?;
            let scene_process_list = rows
                .into_iter()
                .filter(|r| cfg().scene_points.contains_key(&(r.0 as u32)))
                .map(|(map, n)| pb::SceneProcess {
                    scene_id: map as u32,
                    process: n as u32,
                })
                .collect();
            out.push(native(
                1872,
                req.packet_id,
                pb::SceneProcessListRsp {
                    status: 1,
                    scene_process_list,
                },
            ));
        }
        1905 => {
            let id = pb::AreaLevelUpReq::decode(req.body.clone())?.area_id;
            let r = upgrade(&mut tx, uid, map, id, scene.dungeon(p).is_some(), &mut out).await?;
            if r.status == 1 {
                updated = r.area.clone();
            }
            out.push(native(1906, req.packet_id, r));
        }
        1907 => {
            let id = pb::AreaAchieveListReq::decode(req.body.clone())?.area_id;
            out.push(native(
                1908,
                req.packet_id,
                list(&mut tx, uid, map, id).await?,
            ));
        }
        _ => return Ok(false),
    }
    tx.commit().await?;
    if let Some(mut a) = updated {
        a.items.clear();
        p.region_devices.lock().unwrap().insert((map, a.area_id), a);
    }
    send(p, out)?;
    Ok(true)
}
