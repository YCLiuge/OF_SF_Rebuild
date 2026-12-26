use super::configuration::STATS;
use anyhow::Result;
use serde_json::{json, Value};
use sqlx::{PgPool, Row};

pub(super) struct Overview {
    pub counts: Value,
    pub world: Value,
}

fn rows<'a>(value: &'a Value, field: &str) -> &'a [Value] {
    value[field]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn totals(settings: &Value, name: &str) -> Value {
    let configured = rows(settings, name);
    let enabled = configured
        .iter()
        .filter(|v| v["enabled"].as_bool() == Some(true))
        .count();
    json!({"total":configured.len(),"enabled":enabled,"disabled":configured.len()-enabled})
}

fn world(gacha: &Value, calendar: &Value) -> Value {
    let catalog = &STATS["gacha.catalog"];
    let configured = rows(gacha, "pools");
    let enabled: Vec<_> = configured
        .iter()
        .filter(|p| p["enabled"] == true)
        .map(|p| {
            let banner = rows(catalog, "banners").iter().find(|b| b["id"] == p["id"]);
            json!({"id":p["id"],"name":banner.and_then(|b| b["name"].as_str()).map(str::to_owned)
            .unwrap_or_else(|| format!("卡池 {}", p["id"])), "actor":banner.map(|b| &b["actor"]),
            "kind":banner.map(|b| &b["kind"]),"pity":p["pity"]})
        })
        .collect();
    let plaza = &calendar["plaza"];
    let stage = plaza.get("theme").map(|id| {
        let catalog = &STATS["plaza.catalog"];
        let label = |list, key: &Value| rows(catalog,list).iter().find(|v| &v["id"]==key).and_then(|v|v["name"].as_str());
        json!({"theme_id":id,"theme_name":label("themes",id).map(str::to_owned).unwrap_or_else(|| format!("主题 {id}")),
            "arcade_name":label("arcades",&plaza["arcade"]).unwrap_or("关闭"),"activities_count":rows(plaza,"activities").len(),
            "opens_at":plaza["opens_at"],"closes_at":plaza["closes_at"]})
    });
    let r = super::rules::active();
    json!({"configured_pools":configured.len(),"enabled_pools":enabled,"events":totals(calendar,"events"),
        "blessings":totals(calendar,"blessings"),"plaza":stage,"rules":{"uid_start":r.uid_start,
        "public_range":[r.public_min,r.public_max],"world_range":[r.world_min,r.world_max],
        "mp_team_members":r.mp_team_members,"home_furniture_limit":r.home_furniture_limit,
        "home_furniture_point_limit":r.home_furniture_point_limit,"monster_gift_percent":r.monster_gift_percent}})
}

// Only telemetry callers load this view, once per management snapshot. No queries run on game lanes.
pub(super) async fn read(db: &PgPool) -> Result<Overview> {
    let row = sqlx::query(
        "SELECT
        (SELECT settings FROM of_native_econ_event_policy WHERE single) AS calendar,
        (SELECT settings FROM of_native_econ_policy WHERE single) AS gacha,
        (SELECT count(*) FROM of_native_reports WHERE NOT resolved) AS pending_reports,
        (SELECT count(*) FROM of_native_reports WHERE resolved) AS resolved_reports,
        (SELECT count(*) FROM of_native_photos) AS photos,
        (SELECT count(*) FROM of_native_notices WHERE active) AS active_notices,
        (SELECT count(*) FROM of_native_mail_batches) AS mail_batches,
        (SELECT count(*) FROM of_native_code_status WHERE status='active') AS active_codes,
        (SELECT count(*) FROM of_native_codes) AS total_codes,
        (SELECT count(*) FROM of_native_gm) AS gm_grants,
        (SELECT count(*) FROM of_native_econ_recruit_log) AS gacha_draws",
    )
    .fetch_one(db)
    .await?;
    let counts = [
        "pending_reports",
        "resolved_reports",
        "photos",
        "active_notices",
        "mail_batches",
        "active_codes",
        "total_codes",
        "gm_grants",
        "gacha_draws",
    ]
    .into_iter()
    .map(|field| (field.to_owned(), json!(row.get::<i64, _>(field))))
    .collect();
    let gacha = row
        .get::<Option<&str>, _>("gacha")
        .map(serde_json::from_str::<Value>)
        .transpose()?;
    let calendar = row
        .get::<Option<&str>, _>("calendar")
        .map(serde_json::from_str::<Value>)
        .transpose()?
        .unwrap_or(Value::Null);
    let mut world = world(gacha.as_ref().unwrap_or(&STATS["gacha.get"]), &calendar);
    let feed = super::notices::feed(db, i64::MAX, 3).await?;
    world["release"] = feed["release"].clone();
    world["recent_notices"] = rows(&feed, "notices")
        .iter()
        .map(|n| {
            json!({"id":n["id"], "title":n["title"],
        "published":n["published"]})
        })
        .collect::<Vec<_>>()
        .into();
    Ok(Overview {
        counts: Value::Object(counts),
        world,
    })
}
