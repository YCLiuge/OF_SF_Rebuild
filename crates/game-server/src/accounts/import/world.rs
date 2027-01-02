//! Validate personal saves against the installed national catalog before changing a realm.
use super::{bad, number, rows, Catalog, Result, Tx};
use crate::proto as pb;
use prost::Message;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
mod field;
mod history;
mod housing;
pub(super) const TABLES: &[&str] = &[
    "of_native_intro",
    "of_native_gather_counts",
    "of_native_scoped_area_goals",
    "of_native_region_devices",
    "of_native_world_collections",
    "of_native_goal_claims",
    "of_native_field_activity",
    "of_native_field_counters",
    "of_native_badge_pages",
    "of_native_challenges",
    "of_native_map_markers",
    "of_native_map_progress",
    "of_native_achievement_dates",
    "of_native_econ_achievements",
    "of_native_econ_characters",
    "of_native_home_furniture",
    "of_native_econ_items",
    "of_native_econ_owned",
];
const MAX: u64 = i32::MAX as u64;
fn num(v: &Value) -> Result<u32> {
    Ok(number(v, MAX)? as u32)
}
fn row(v: &Value, n: usize) -> Result<&[Value]> {
    rows(v, n).and_then(|r| {
        if r.len() == n {
            Ok(r.as_slice())
        } else {
            Err(bad())
        }
    })
}
fn at(v: &Value) -> u32 {
    v.as_u64().unwrap_or(0) as u32
}
fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn keyset(v: &Value, allowed: &[&str], required: &[&str]) -> Result<()> {
    let map = v.as_object().ok_or_else(bad)?;
    if map.keys().any(|k| !allowed.contains(&k.as_str()))
        || required.iter().any(|k| !map.contains_key(*k))
    {
        return Err(bad());
    }
    Ok(())
}
fn entries<'a>(c: &'a Catalog, file: &str, table: &str) -> &'a [Value] {
    c.table(file, table)
        .map(|v| list(&v["datas"]))
        .unwrap_or_default()
}
fn pair(v: &Value) -> Result<(u32, u32)> {
    let r = row(v, 2)?;
    Ok((num(&r[0])?, num(&r[1])?))
}
fn triple(v: &Value) -> Result<(u32, u32, u32)> {
    let r = row(v, 3)?;
    Ok((num(&r[0])?, num(&r[1])?, num(&r[2])?))
}
fn vec3(v: &Value, scale: bool) -> Result<pb::Vector3> {
    let r = row(v, if scale { 4 } else { 3 })?;
    let axis = |v: &Value| {
        v.as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .ok_or_else(bad)
    };
    Ok(pb::Vector3 {
        x: axis(&r[0])?,
        y: axis(&r[1])?,
        z: axis(&r[2])?,
        decimal_places: if scale { number(&r[3], 9)? as u32 } else { 0 },
    })
}
fn passed(plan: &Value) -> bool {
    list(&plan["chapters"])
        .iter()
        .any(|v| !list(&v[1]).is_empty())
        || list(&plan["quests"])
            .iter()
            .any(|q| q[0] != 100011 || matches!(q[1].as_i64(), Some(2 | 3)))
}
pub(super) fn validate(c: &Catalog, data: &Value, p: &mut Value, counts: &mut Value) -> Result<()> {
    if let Some(v) = data.get("progress_location") {
        keyset(v, &["scene", "pose", "bottle_device_open"], &["scene"])?;
        let sid = num(&v["scene"])?;
        if sid == 0 {
            return Err(bad());
        }
        if let Some(pose) = v.get("pose") {
            keyset(pose, &["pos", "rot"], &["pos", "rot"])?;
            vec3(&pose["pos"], false)?;
            vec3(&pose["rot"], false)?;
        }
        if let Some(open) = v.get("bottle_device_open") {
            if sid != 100 || open != true {
                return Err(bad());
            }
        }
        if c.raw("ScenesConfigAsset").is_some_and(|scenes| {
            list(&scenes["Scenes"]).iter().any(|r| {
                at(&r["ID"]) == sid && r["Born"].as_array().is_some_and(|positions|!positions.is_empty())
            })
        }) {
            p["progress_location"] = v.clone();
        }
    }
    let scene = at(&p["progress_location"]["scene"]);
    if let Some(v) = data.get("gather_totals") {
        let mut out = BTreeMap::<u32, u64>::new();
        for v in rows(v, 6)? {
            let r = row(v, 3)?;
            let sid = num(&r[0])?;
            let kind = number(&r[1], 5)? as u32;
            let n = number(&r[2], u32::MAX.into())?;
            if sid == scene && n > 0 && c.row("Scene", "gather_number", sid).is_some() {
                let count = out.entry(kind).or_default();
                *count = (*count).max(n);
            }
        }
        if !out.is_empty() {
            counts["场景采集记录"] = json!(out.len());
            p["gather_totals"] = json!(out
                .into_iter()
                .map(|(k, n)| json!([scene, k, n]))
                .collect::<Vec<_>>());
        }
    }
    housing::validate(c, data, p, counts)?;
    field::validate(c, data, p, counts, scene)?;
    history::validate(c, data, p, counts)?;
    let dest = if scene > 0 {
        scene
    } else if passed(p) {
        9999
    } else {
        100
    };
    let label = match dest {
        100 => "瓶中小径".to_owned(),
        9999 => "罗塔花园广场".into(),
        1 => "樱庭世界·昼".into(),
        2 => "贝海姆世界·正".into(),
        3 => "樱庭世界·夜".into(),
        4 => "贝海姆世界·逆".into(),
        5 => "谢尔盖蛋糕世界·蜜".into(),
        1000 => "舞台".into(),
        1001 => "水晶球".into(),
        1002 => "鸳鸯锅".into(),
        1003 => "星愿学园".into(),
        n => format!("场景 {n}"),
    };
    let place = if !p["progress_location"]["pose"].is_null() {
        "采用备份中的角色位置"
    } else if scene == 0 {
        "采用场景出生点，备份未提供可恢复的登录场景"
    } else {
        "采用场景出生点"
    };
    let mut active: Vec<_> = list(&p["quests"])
        .iter()
        .filter(|q| q[1] == 1)
        .map(|q| at(&q[0]))
        .collect();
    active.sort_unstable();
    let task = if active.is_empty() {
        String::new()
    } else {
        format!(
            "；进行中剧情任务 {}{}",
            active
                .iter()
                .take(10)
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("、"),
            if active.len() > 10 { "等" } else { "" }
        )
    };
    p["resume_summary"] = json!(format!("进度接续：{label}（{place}）{task}。"));
    Ok(())
}
pub(super) async fn apply(
    tx: &mut Tx<'_>,
    uid: i64,
    p: &Value,
    channel: u32,
    repair: bool,
) -> Result<()> {
    let c = super::CATALOG.get().ok_or_else(bad)?;
    if !repair {
        let loc = &p["progress_location"];
        let scene = loc["scene"]
            .as_i64()
            .unwrap_or(if passed(p) { 9999 } else { 100 });
        let (pos, rot) = if let Some(pose) = loc.get("pose") {
            (
                crate::scene::Pose::stored_position(vec3(&pose["pos"], false)?),
                vec3(&pose["rot"], false)?.encode_to_vec(),
            )
        } else {
            (vec![], vec![])
        };
        sqlx::query(
            "UPDATE of_native_players SET scene=$2,channel=$3,position=$4,rotation=$5 WHERE uid=$1",
        )
        .bind(uid)
        .bind(scene as i32)
        .bind(i64::from(crate::management::rules::active().public_min))
        .bind(pos)
        .bind(rot)
        .execute(&mut **tx)
        .await?;
        if scene != 100 || passed(p) || loc["bottle_device_open"] == true {
            sqlx::query("INSERT INTO of_native_intro(uid,departed,device) VALUES($1,$2,$3) ON CONFLICT(uid) DO UPDATE SET departed=of_native_intro.departed OR excluded.departed,device=coalesce(excluded.device,of_native_intro.device)")
                .bind(uid).bind(scene!=100||passed(p)).bind((loc["bottle_device_open"]==true).then_some(1i32)).execute(&mut **tx).await?;
        }
        for r in list(&p["gather_totals"]) {
            sqlx::query("INSERT INTO of_native_gather_counts VALUES($1,0,$2,$3,$4,0,0,0) ON CONFLICT(uid,scope,place,kind) DO UPDATE SET total=greatest(of_native_gather_counts.total,excluded.total)").bind(uid).bind(r[0].as_i64()).bind(at(&r[1]) as i32).bind(r[2].as_i64()).execute(&mut **tx).await?;
        }
        housing::apply(c, tx, uid, channel, p).await?;
    }
    field::apply(c, tx, uid, p, repair).await?;
    if !p["field_progress"].is_null() || !p["map_history"].is_null() {
        crate::economy::life::field::recover_personal(tx, uid).await?;
    }
    history::apply(c, tx, uid, p, repair).await
}
