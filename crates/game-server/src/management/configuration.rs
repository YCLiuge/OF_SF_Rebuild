use super::{actions, Fault};
use crate::economy;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::{fmt::Write, sync::LazyLock};
use tokio::sync::Mutex;

pub(super) static STATS: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../content/manager-catalog.json"))
        .expect("bundled management catalog")
});
static WRITER: Mutex<()> = Mutex::const_new(());
pub(super) fn revision(v: &Value) -> String {
    let wire = v.to_string();
    let mut ascii = String::with_capacity(wire.len());
    for c in wire.chars() {
        if c.is_ascii() && c != '\u{7f}' {
            ascii.push(c)
        } else {
            let mut pair = [0u16; 2];
            for word in c.encode_utf16(&mut pair) {
                write!(&mut ascii, "\\u{word:04x}").unwrap()
            }
        }
    }
    format!("\"{}\"", hex::encode(Sha256::digest(ascii.as_bytes())))
}
fn stored(value: Option<String>, fallback: Value) -> Result<Value, Fault> {
    value
        .map(|raw| serde_json::from_str(&raw).map_err(|_| Fault(503, "invalid_stored_settings")))
        .unwrap_or(Ok(fallback))
}
fn event_view(v: &Value) -> Value {
    let mut view = json!({"events":v["events"]});
    if v["mode"] == "permanent" {
        view["mode"] = json!("permanent")
    }
    view
}
pub(super) async fn read(db: &PgPool, name: &str, v: &Value) -> Result<Value, Fault> {
    if name.starts_with("resources.") {
        return super::resources::read(db, name, v).await;
    }
    actions::only(v, &[])?;
    if name.ends_with(".catalog") {
        if name == "blessings.catalog" {
            return Ok(super::calendar::blessing_catalog());
        }
        return Ok(STATS[name].clone());
    }
    match name {
        "plaza.get" | "scenery.get" | "blessings.get" | "fireworks.get" => {
            let raw: Option<Option<String>> =
                sqlx::query_scalar("SELECT settings FROM of_native_econ_event_policy WHERE single")
                    .fetch_optional(db)
                    .await?;
            Ok(super::calendar::view(
                name,
                &stored(raw.flatten(), json!({}))?,
            ))
        }
        "gacha.get" => {
            let raw: Option<Option<String>> =
                sqlx::query_scalar("SELECT settings FROM of_native_econ_policy WHERE single")
                    .fetch_optional(db)
                    .await?;
            stored(raw.flatten(), STATS["gacha.get"].clone())
        }
        "events.get" => {
            let raw: Option<Option<String>> =
                sqlx::query_scalar("SELECT settings FROM of_native_econ_event_policy WHERE single")
                    .fetch_optional(db)
                    .await?;
            Ok(event_view(&stored(raw.flatten(), json!({"events":[]}))?))
        }
        _ => Err(Fault::unknown()),
    }
}
pub(super) fn valid_time(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 19
        || ![4, 7].iter().all(|i| b[*i] == b'-')
        || b[10] != b' '
        || b[13] != b':'
        || b[16] != b':'
    {
        return false;
    }
    if !b
        .iter()
        .enumerate()
        .all(|(i, c)| [4, 7, 10, 13, 16].contains(&i) || c.is_ascii_digit())
    {
        return false;
    }
    let n = |a: usize, b: usize| s[a..b].parse::<u32>().unwrap_or(99);
    let (y, m, d) = (n(0, 4), n(5, 7), n(8, 10));
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        _ => 0,
    };
    y > 0 && d > 0 && d <= days && n(11, 13) < 24 && n(14, 16) < 60 && n(17, 19) < 60
}
fn validate_events(v: &Value) -> Result<(), Fault> {
    actions::only(v, &["events", "mode"])?;
    if v.get("mode")
        .is_some_and(|s| s != "permanent" && s != "calendar")
    {
        return Err(Fault::bad());
    }
    let cat = STATS["events.catalog"]["events"]
        .as_array()
        .expect("original event catalogue");
    let mut seen = std::collections::BTreeSet::new();
    for r in v["events"]
        .as_array()
        .filter(|a| a.len() <= 1000)
        .ok_or(Fault::bad())?
    {
        actions::only(
            r,
            &["id", "enabled", "opens_at", "closes_at", "staged_gifts"],
        )?;
        let id = r["id"].as_u64().ok_or(Fault::bad())?;
        let event = cat
            .iter()
            .find(|e| e["id"].as_u64() == Some(id))
            .ok_or(Fault::bad())?;
        if !seen.insert(id)
            || !r["enabled"].is_boolean()
            || r.get("staged_gifts")
                .is_some_and(|s| !s.is_boolean() || event["kind"] != "activity_gift")
        {
            return Err(Fault::bad());
        }
        for key in ["opens_at", "closes_at"] {
            let val = r.get(key).ok_or(Fault::bad())?;
            if !val.is_null() && !val.as_str().is_some_and(valid_time) {
                return Err(Fault::bad());
            }
        }
        let start = r["opens_at"].as_str();
        let end = r["closes_at"].as_str();
        let a = event["opens_at"].as_str();
        let b = event["closes_at"].as_str();
        if !matches!(id, 4001 | 5082)
            && (start.zip(a).is_some_and(|(s, a)| s < a) || end.zip(b).is_some_and(|(e, b)| e > b))
            || start.or(a).unwrap_or("") > end.or(b).unwrap_or("9999")
        {
            return Err(Fault::bad());
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CalendarChange {
    Unchanged,
    Display,
    Activities,
}

// Compare the normalized operator view, not the request. In particular, daily
// windows are sorted and the absence of a fireworks override is displayed as {}.
fn calendar_change(
    op: &str,
    before: &Value,
    after: &Value,
    initialized_since: bool,
) -> CalendarChange {
    if before == after && !initialized_since {
        CalendarChange::Unchanged
    } else if matches!(op, "events.set" | "plaza.set") {
        CalendarChange::Activities
    } else {
        CalendarChange::Display
    }
}

pub(super) async fn write(
    db: &PgPool,
    actor: &str,
    op: &str,
    v: &Value,
    expected: Option<&str>,
) -> Result<Value, Fault> {
    if op.starts_with("resources.") {
        if op == "resources.features.reload" {
            return super::resources::reload(db, actor, v).await;
        }
        return super::resources::change(db, actor, op, v, expected).await;
    }
    let _order = WRITER.lock().await;
    let mut updated_calendar = None;
    let mut outcome = "changed";
    let mut tx = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(6177445127)")
        .execute(&mut *tx)
        .await?;
    let (answer, apply) = if op.starts_with("gacha.") {
        let row: Option<(Option<String>, bool)> = sqlx::query_as(
            "SELECT settings,permanent FROM of_native_econ_policy WHERE single FOR UPDATE",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let (raw, permanent) = row.unwrap_or_default();
        let mut current = stored(raw, STATS["gacha.get"].clone())?;
        if expected.is_some_and(|s| s != revision(&current)) {
            return Err(Fault(412, "config_changed"));
        }
        if op == "gacha.enable" {
            actions::only(v, &["id"])?;
            let id = v["id"].as_u64().ok_or(Fault::bad())?;
            let template = STATS["gacha.get"]["pools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"].as_u64() == Some(id))
                .ok_or(Fault::bad())?;
            let pools = current["pools"].as_array_mut().ok_or(Fault::bad())?;
            if let Some(entry) = pools.iter_mut().find(|r| r["id"].as_u64() == Some(id)) {
                entry["enabled"] = json!(true)
            } else {
                pools.push(template.clone())
            }
        } else {
            actions::only(v, &["pools"])?;
            for entry in v["pools"]
                .as_array()
                .filter(|a| a.len() <= 1000)
                .ok_or(Fault::bad())?
            {
                actions::only(entry, &["id", "enabled", "pity", "sr_pity", "weights"])?
            }
            current = v.clone();
        }
        let raw = current.to_string();
        let apply =
            economy::prepare_recruit_policy(Some(&raw), permanent).map_err(|_| Fault::bad())?;
        sqlx::query("INSERT INTO of_native_econ_policy(single,settings,permanent) VALUES(true,$1,$2) ON CONFLICT(single) DO UPDATE SET settings=excluded.settings")
            .bind(raw).bind(permanent).execute(&mut *tx).await?;
        (current, Some(apply))
    } else if matches!(
        op,
        "events.set" | "plaza.set" | "scenery.set" | "fireworks.set" | "blessings.set"
    ) {
        let raw: Option<Option<String>> = sqlx::query_scalar(
            "SELECT settings FROM of_native_econ_event_policy WHERE single FOR UPDATE",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let mut combined = stored(raw.flatten(), json!({"events":[]}))?;
        let current = if op == "events.set" {
            event_view(&combined)
        } else {
            super::calendar::view(op, &combined)
        };
        if expected.is_some_and(|s| s != revision(&current)) {
            return Err(Fault(412, "config_changed"));
        }
        let mut initialized_since = false;
        let answer = if op == "events.set" {
            validate_events(v)?;
            combined["events"] = v["events"].clone();
            if let Some(mode) = v.get("mode") {
                if mode == "permanent" {
                    combined["mode"] = mode.clone();
                    if combined.get("permanent_since").is_none() {
                        let now:String=sqlx::query_scalar("SELECT to_char(now() AT TIME ZONE 'Asia/Shanghai','YYYY-MM-DD HH24:MI:SS')").fetch_one(&mut *tx).await?;
                        combined["permanent_since"] = json!(now);
                        initialized_since = true;
                    }
                } else {
                    combined.as_object_mut().ok_or(Fault::bad())?.remove("mode");
                }
            }
            event_view(&combined)
        } else {
            super::calendar::apply(op, v, &mut combined)?
        };
        let change = calendar_change(op, &current, &answer, initialized_since);
        if change == CalendarChange::Unchanged {
            outcome = "unchanged";
        } else {
            sqlx::query("INSERT INTO of_native_econ_event_policy(single,settings) VALUES(true,$1) ON CONFLICT(single) DO UPDATE SET settings=excluded.settings")
                .bind(combined.to_string()).execute(&mut *tx).await?;
            updated_calendar = Some((combined, change));
        }
        (answer, None)
    } else {
        return Err(Fault::unknown());
    };
    actions::audit(&mut tx, actor, op, None, outcome, &revision(&answer)).await?;
    tx.commit().await?;
    if let Some(apply) = apply {
        apply()
    } else if let Some((config, change)) = updated_calendar {
        super::calendar::replace(config);
        // Bumping the activity revision makes every online player run the
        // economy transaction on their next heartbeat.
        if change == CalendarChange::Activities {
            economy::event_policy_changed()
        }
    }
    Ok(answer)
}

#[cfg(test)]
mod fireworks_tests {
    use super::{calendar_change, CalendarChange::*};
    use crate::management::calendar;
    use serde_json::json;

    #[test]
    fn normalized_saves_do_not_rearm_online_activities() {
        let mut policy =
            json!({"events":[],"mode":"permanent","permanent_since":"2025-04-01 00:00:00"});
        let saved = policy.clone();
        let op = "fireworks.set";
        let input = json!({"mode":"daily","windows":[
            {"start":"20:30","minutes":8},{"start":"20:00","minutes":10}
        ]});
        let before = calendar::view(op, &policy);
        let after = calendar::apply(op, &input, &mut policy).unwrap();
        assert_eq!(calendar_change(op, &before, &after, false), Display);
        assert_eq!(after["windows"][0]["start"], "20:00");
        let repeated = calendar::apply(op, &input, &mut policy).unwrap();
        assert_eq!(calendar_change(op, &after, &repeated, false), Unchanged);
        policy.as_object_mut().unwrap().remove("fireworks");
        assert_eq!(policy, saved);
        for name in ["events.set", "plaza.set"] {
            assert_eq!(calendar_change(name, &before, &before, false), Unchanged);
            assert_eq!(calendar_change(name, &before, &after, false), Activities);
        }
        assert_eq!(
            calendar_change("events.set", &saved, &saved, true),
            Activities
        );
    }
}
