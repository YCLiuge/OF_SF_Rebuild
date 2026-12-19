use super::{
    actions,
    configuration::{valid_time, STATS},
    Fault,
};
use crate::economy::calendar::{format, parse};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, LazyLock, RwLock},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) static DATA: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../content/manager-calendar.json"))
        .expect("bundled operator calendar")
});
static POLICY: LazyLock<RwLock<Arc<Value>>> = LazyLock::new(|| RwLock::new(Arc::new(json!({}))));
pub(crate) fn policy() -> Arc<Value> {
    POLICY.read().unwrap().clone()
}
pub(super) fn replace(v: Value) {
    *POLICY.write().unwrap() = Arc::new(v);
    super::fireworks::changed();
}
pub(crate) async fn reload(db: &PgPool) -> Result<(), sqlx::Error> {
    let raw: Option<Option<String>> =
        sqlx::query_scalar("SELECT settings FROM of_native_econ_event_policy WHERE single")
            .fetch_optional(db)
            .await?;
    let v = raw
        .flatten()
        .map(|s| serde_json::from_str(&s))
        .transpose()
        .map_err(|e| sqlx::Error::Protocol(e.to_string()))?
        .unwrap_or(json!({}));
    replace(v);
    Ok(())
}
pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
        + 28800
}
pub(super) fn entries(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}
fn num(v: &Value) -> u32 {
    v.as_u64().unwrap_or(0) as u32
}
fn seconds(v: &Value) -> Option<i64> {
    v.as_str().and_then(parse)
}
// The plaza and private homes share scene 9999. Keep this launch hint
// independent of the stage calendar and of any player-owned furniture.
fn halloween(config: &Value) -> bool {
    config["scenery"]["halloween"].as_bool().unwrap_or(false)
}

pub(crate) fn client_scenery() -> Value {
    let rules = super::rules::active();
    json!({
        "halloween": halloween(&policy()),
        "public_min": rules.public_min,
        "public_max": rules.public_max
    })
}

pub(super) fn view(op: &str, config: &Value) -> Value {
    let field = op.split_once('.').unwrap().0;
    if field == "scenery" {
        json!({"halloween": halloween(config)})
    } else if field == "blessings" {
        json!({"trees":config.get(field).cloned().unwrap_or(json!([]))})
    } else {
        config.get(field).cloned().unwrap_or(json!({}))
    }
}
pub(super) fn apply(op: &str, data: &Value, config: &mut Value) -> Result<Value, Fault> {
    let field = op.split_once('.').unwrap().0;
    config[field] = match field {
        "plaza" => {
            if data == &json!({}) {
                data.clone()
            } else {
                actions::only(
                    data,
                    &["theme", "arcade", "activities", "opens_at", "closes_at"],
                )?;
                let known = |k: &str, id: &Value| {
                    id.is_u64()
                        && entries(&STATS["plaza.catalog"][k])
                            .iter()
                            .any(|r| r["id"] == *id)
                };
                if !known("themes", &data["theme"])
                    || data["arcade"] != 0 && !known("arcades", &data["arcade"])
                {
                    return Err(Fault::bad());
                }
                let mut set = BTreeSet::new();
                for id in data["activities"].as_array().ok_or(Fault::bad())? {
                    if !known("activities", id) || !set.insert(num(id)) {
                        return Err(Fault::bad());
                    }
                }
                for group in ["photo", "passes"] {
                    if entries(&DATA[group])
                        .iter()
                        .filter(|v| set.contains(&num(v)))
                        .count()
                        > 1
                    {
                        return Err(Fault::bad());
                    }
                }
                let start = actions::text(data, "opens_at", 19)?;
                let end = actions::text(data, "closes_at", 19)?;
                if !valid_time(start)
                    || !valid_time(end)
                    || start >= end
                    || set.contains(&5075) && set.contains(&260815130)
                {
                    return Err(Fault::bad());
                }
                let mut out = data.clone();
                out["activities"] = json!(set);
                out
            }
        }
        "scenery" => {
            actions::only(data, &["halloween"])?;
            let enabled = data["halloween"].as_bool().ok_or(Fault::bad())?;
            json!({"halloween": enabled})
        }
        "fireworks" => super::fireworks::normalize(data)?,
        "blessings" => {
            actions::only(data, &["trees"])?;
            let mut trees = BTreeMap::new();
            for r in data["trees"].as_array().ok_or(Fault::bad())? {
                actions::only(r, &["id", "enabled", "opens_at", "closes_at"])?;
                let model = entries(&STATS["blessings.catalog"]["trees"])
                    .iter()
                    .find(|m| m["id"] == r["id"])
                    .ok_or(Fault::bad())?;
                let date = |k: &str| -> Result<i64, Fault> {
                    let value = r.get(k).ok_or(Fault::bad())?;
                    if value.is_null() {
                        seconds(&model[k])
                    } else {
                        value.as_str().filter(|s| valid_time(s)).and_then(parse)
                    }
                    .ok_or(Fault::bad())
                };
                if !r["enabled"].is_boolean()
                    || date("opens_at")? > date("closes_at")?
                    || trees.insert(num(&r["id"]), r.clone()).is_some()
                {
                    return Err(Fault::bad());
                }
            }
            json!(trees.into_values().collect::<Vec<_>>())
        }
        _ => return Err(Fault::unknown()),
    };
    Ok(view(op, config))
}
pub(super) fn shift(start: i64, end: i64, t: i64) -> (i64, i64) {
    let len = end - start + 1;
    let cycle = if t > end { (t - start) / len } else { 0 };
    (cycle, cycle * len)
}
static TREE_SPAN: LazyLock<(i64, i64)> = LazyLock::new(|| {
    let trees = entries(&STATS["blessings.catalog"]["trees"])
        .iter()
        .filter(|r| r["id"] != 107);
    (
        trees
            .clone()
            .filter_map(|r| seconds(&r["opens_at"]))
            .min()
            .unwrap(),
        trees
            .filter_map(|r| seconds(&r["closes_at"]))
            .max()
            .unwrap(),
    )
});
pub(crate) fn tree_period(layout: u32, config: &Value, t: i64) -> Option<(i64, i64, i64, bool)> {
    let model = entries(&STATS["blessings.catalog"]["trees"])
        .iter()
        .find(|r| num(&r["layout"]) == layout)?;
    let mut start = seconds(&model["opens_at"])?;
    let mut end = seconds(&model["closes_at"])?;
    if let Some(row) = entries(&config["blessings"])
        .iter()
        .find(|r| r["id"] == model["id"])
    {
        return Some((
            seconds(&row["opens_at"]).unwrap_or(start),
            seconds(&row["closes_at"]).unwrap_or(end),
            0,
            row["enabled"] == true,
        ));
    }
    let (cycle, delay) = if model["id"] == 107 {
        (0, 0)
    } else {
        shift(TREE_SPAN.0, TREE_SPAN.1, t)
    };
    start += delay;
    end += delay;
    Some((start, end, cycle, true))
}
pub(super) fn blessing_catalog() -> Value {
    let mut catalog = STATS["blessings.catalog"].clone();
    let t = now();
    let (cycle, add) = shift(TREE_SPAN.0, TREE_SPAN.1, t);
    for r in catalog["trees"].as_array_mut().unwrap() {
        let fields = r.as_object_mut().unwrap();
        for k in ["rotation", "rotation_opens_at", "rotation_closes_at"] {
            fields.remove(k);
        }
        if r["id"] != 107 && cycle > 0 {
            r["rotation"] = json!(cycle);
            r["rotation_opens_at"] = json!(format(seconds(&r["opens_at"]).unwrap() + add));
            r["rotation_closes_at"] = json!(format(seconds(&r["closes_at"]).unwrap() + add));
        }
    }
    catalog
}
pub(super) fn series(v: &Value, t: i64) -> Vec<(u32, i64, i64)> {
    let rows: Vec<_> = entries(v)
        .iter()
        .filter_map(|r| Some((num(&r[0]), seconds(&r[1])?, seconds(&r[2])?)))
        .collect();
    if rows.is_empty() {
        return rows;
    }
    let (_, by) = shift(
        rows.iter().map(|r| r.1).min().unwrap(),
        rows.iter().map(|r| r.2).max().unwrap(),
        t,
    );
    rows.into_iter()
        .map(|(id, s, e)| (id, s + by, e + by))
        .collect()
}
fn active_plaza(v: &Value, t: i64) -> bool {
    seconds(&v["opens_at"]).is_some_and(|s| s <= t)
        && seconds(&v["closes_at"]).is_some_and(|s| s >= t)
}
fn current(group: &str, t: i64, fallback: u32) -> u32 {
    series(&DATA[group], t)
        .into_iter()
        .find(|(_, s, e)| *s <= t && t <= *e)
        .map_or(fallback, |r| r.0)
}
// Canonical Scene.scene_theme ID. Releases have different date ranges and
// sometimes give the very same row number to completely different prefabs.
fn selected_stage(v: &Value, t: i64) -> u32 {
    if active_plaza(v, t)
        && entries(&STATS["plaza.catalog"]["themes"])
            .iter()
            .any(|r| r["id"] == v["theme"])
    {
        num(&v["theme"])
    } else {
        current("themes", t, 1) // Default stage, including gaps in the stock calendar.
    }
}
fn legacy(v: &Value, selected: &[u32], t: i64) -> Value {
    let active = active_plaza(v, t);
    let theme = selected_stage(v, t);
    let arcade = if active {
        num(&v["arcade"])
    } else {
        current("arcades", t, 0)
    };
    let mut preferred = if active {
        entries(&v["activities"])
            .iter()
            .map(num)
            .collect::<Vec<_>>()
    } else {
        vec![]
    };
    preferred.extend(selected);
    let known: BTreeSet<_> = entries(&STATS["plaza.catalog"]["activities"])
        .iter()
        .map(|r| num(&r["id"]))
        .collect();
    let open = permanent_entrances(&preferred, arcade, t)
        .into_iter()
        .filter_map(|(id, enabled)| (enabled && known.contains(&id)).then_some(id))
        .collect::<Vec<_>>();
    json!({"theme":theme,"arcade":arcade,"activities":open,"opens_at":"2020-01-01 00:00:00","closes_at":"2099-12-31 23:59:59"})
}

pub(crate) fn permanent_entrances(preferred: &[u32], arcade: u32, t: i64) -> BTreeMap<u32, bool> {
    let day = t.div_euclid(86400) * 86400;
    let activities = entries(&DATA["activities"]);
    let mut open = BTreeSet::new();
    let mut groups: BTreeMap<&str, Vec<(u32, i64)>> = BTreeMap::new();
    for row in activities {
        let id = num(&row[0]);
        let kind = num(&row[1]);
        if !(1..=13).contains(&kind)
            || matches!(kind, 5 | 7)
            || matches!(id, 4002 | 260326023 | 260430022)
        {
            continue;
        }
        open.insert(id);
        let group = match (id, kind) {
            (_, 3) => "3",
            (_, 9) => "9",
            (5075 | 260815130, _) => "courtyard",
            (4001 | 5082, _) => "sakura",
            (_, 12) => "festival",
            _ => continue,
        };
        groups
            .entry(group)
            .or_default()
            .push((id, seconds(&row[2]).unwrap_or(0)));
    }
    let mut controlled = open.clone();
    controlled.insert(5087);
    for (group, editions) in groups {
        let shifted: BTreeMap<_, _> = series(&DATA["activity_series"][group], day)
            .into_iter()
            .map(|(id, s, _)| (id, s))
            .collect();
        let mut order = editions.clone();
        order.sort_by_key(|(id, s)| shifted.get(id).copied().unwrap_or(*s));
        let chosen = if group == "festival" {
            let dates: BTreeSet<_> = activities
                .iter()
                .filter(|r| preferred.contains(&num(&r[0])) && matches!(num(&r[1]), 10..=12))
                .filter_map(|r| seconds(&r[2]))
                .collect();
            editions
                .iter()
                .find(|(_, s)| dates.contains(s))
                .map(|r| r.0)
        } else {
            preferred
                .iter()
                .copied()
                .find(|id| editions.iter().any(|r| r.0 == *id))
        };
        let chosen = chosen.unwrap_or_else(|| {
            order
                .iter()
                .rev()
                .find(|(id, s)| shifted.get(id).unwrap_or(s) / 86400 <= day / 86400)
                .unwrap_or(&order[0])
                .0
        });
        for (id, _) in &editions {
            if *id != chosen {
                open.remove(id);
            }
        }
        if group == "festival" {
            let date = editions.iter().find(|r| r.0 == chosen).unwrap().1;
            for r in activities {
                if matches!(num(&r[1]), 10 | 11) && seconds(&r[2]) != Some(date) {
                    open.remove(&num(&r[0]));
                }
            }
        }
    }
    if arcade == 12003 {
        open.insert(5087);
    } else {
        open.remove(&5087);
    }
    controlled
        .into_iter()
        .map(|id| (id, open.contains(&id)))
        .collect()
}
pub(crate) fn client_plan(modern: bool) -> Value {
    client_projection(modern).0
}
pub(crate) fn client_projection(modern: bool) -> (Value, u32) {
    static PLANS: [std::sync::Mutex<Option<(i64, Arc<Value>, (Value, u32))>>; 2] =
        [const { std::sync::Mutex::new(None) }; 2];
    let config = policy();
    let t = now();
    let mut cache = PLANS[usize::from(modern)].lock().unwrap();
    if let Some((stamp, cfg, plan)) = cache.as_ref() {
        if t == *stamp && Arc::ptr_eq(cfg, &config) {
            return plan.clone();
        }
    }
    let mut out = config.get("plaza").cloned().unwrap_or_else(|| json!({}));
    if config["mode"] == "permanent" {
        let selected: Vec<_> = entries(&config["events"])
            .iter()
            .filter(|v| {
                v["enabled"] == true
                    && seconds(&v["opens_at"]).is_none_or(|s| s <= t)
                    && seconds(&v["closes_at"]).is_none_or(|e| e >= t)
            })
            .map(|v| num(&v["id"]))
            .collect();
        if modern {
            out["activity_mode"] = json!("permanent");
            if !selected.is_empty() {
                out["preferred_events"] = json!(selected)
            }
        } else {
            out = legacy(&out, &selected, t)
        }
    }
    if !entries(&config["blessings"]).is_empty() {
        out["blessings"] = config["blessings"].clone();
    }
    let projection = (out, selected_stage(&config["plaza"], t));
    *cache = Some((t, config, projection.clone()));
    projection
}

#[cfg(test)]
mod stage_tests {
    use super::*;

    #[test]
    fn calendar_override_boundaries_and_replay() {
        let now = parse("2026-12-13 12:00:00").unwrap();
        let mut plan = json!({"theme":4,"opens_at":format(now),"closes_at":format(now+10)});
        assert_eq!(selected_stage(&plan, now - 1), 47);
        assert_eq!(selected_stage(&plan, now), 4);
        assert_eq!(selected_stage(&plan, now + 10), 4);
        assert_eq!(selected_stage(&plan, now + 11), 47);
        plan["theme"] = json!(1);
        assert_eq!(selected_stage(&plan, now), 1);
        plan["theme"] = json!(999);
        assert_eq!(selected_stage(&plan, now), 47);
        assert_eq!(selected_stage(&json!({}), 0), 1);
        let series = series(&DATA["themes"], now);
        let first = series.iter().map(|r| r.1).min().unwrap();
        let last = series.iter().map(|r| r.2).max().unwrap();
        assert_eq!(selected_stage(&json!({}), now + last - first + 1), 47);
    }
}

/// Current national fashion competition, cycle identity, and last permitted upload instant.
pub(crate) fn photo_show(t: i64) -> Option<(u32, i64, i64)> {
    let cfg = policy();
    let stock = entries(&DATA["activity_series"]["9"]);
    let low = stock.iter().filter_map(|r| seconds(&r[1])).min()?;
    let high = stock.iter().filter_map(|r| seconds(&r[2])).max()?;
    let plaza = &cfg["plaza"];
    let outside = |a: Option<i64>, b: Option<i64>| !a.zip(b).is_some_and(|(a, b)| a <= t && t <= b);
    let in_plaza = !outside(seconds(&plaza["opens_at"]), seconds(&plaza["closes_at"]));
    let controls = in_plaza
        && entries(&plaza["activities"])
            .iter()
            .any(|id| entries(&DATA["photo"]).contains(id));
    let permanent = cfg["mode"] == "permanent";
    let selected = permanent.then(|| client_plan(false));
    for r in entries(&STATS["events.catalog"]["events"])
        .iter()
        .filter(|r| r["kind"] == "photo_show")
    {
        let id = num(&r["id"]);
        let opens = seconds(&r["opens_at"])?;
        let closes = seconds(&r["closes_at"])?;
        let deadline = seconds(&r["submit_until"])?;
        let override_ = entries(&cfg["events"]).iter().find(|v| v["id"] == r["id"]);
        let (start, end, cycle, limit) = if let Some(plan) = &selected {
            if !entries(&plan["activities"]).contains(&r["id"]) {
                continue;
            }
            let overridden = controls
                || override_.is_some_and(|v| !v["opens_at"].is_null() || !v["closes_at"].is_null());
            let cycle = if overridden {
                0
            } else {
                seconds(&cfg["permanent_since"]).map_or(0, |since| shift(low, high, since).0)
            };
            (0, i64::MAX, cycle, i64::MAX)
        } else if controls {
            if !entries(&plaza["activities"]).contains(&r["id"]) {
                continue;
            }
            let start = seconds(&plaza["opens_at"])?;
            let end = seconds(&plaza["closes_at"])?;
            (
                start,
                end,
                0,
                if deadline == closes {
                    end
                } else {
                    end.min(start + deadline - opens)
                },
            )
        } else if let Some(v) = override_.filter(|v| {
            v["enabled"] != true || !v["opens_at"].is_null() || !v["closes_at"].is_null()
        }) {
            if v["enabled"] != true {
                continue;
            }
            (
                seconds(&v["opens_at"]).unwrap_or(opens),
                seconds(&v["closes_at"]).unwrap_or(closes),
                0,
                deadline,
            )
        } else {
            let (cycle, delay) = shift(low, high, t);
            (opens + delay, closes + delay, cycle, deadline + delay)
        };
        if (start..=end).contains(&t) {
            return Some((id, cycle, limit));
        }
    }
    None
}
