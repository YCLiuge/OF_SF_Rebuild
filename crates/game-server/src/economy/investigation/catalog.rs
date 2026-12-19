use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeMap, path::Path, sync::OnceLock};

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Area {
    pub i_d: u32,
    pub need_time: i64,
    pub quick_need_item: u32,
    pub quick_need_item_count: i64,
    pub need_item: u32,
    pub need_item_count: i64,
    pub need_player_level: i32,
    pub max_times: u32,
    start_time: String,
    end_time: String,
    pub special_reward_item_i_d: u32,
    explore_area_item: Vec<Item>,
    explore_activity_item: Vec<Item>,
    pub opens: i64,
    pub closes: i64,
    pub rewards: BTreeMap<u32, i64>,
}
#[derive(Deserialize)]
struct Item {
    rewar_item_i_d: u32,
}
#[derive(Deserialize)]
pub(super) struct Interval {
    pub i_d: u32,
    pub retention_time: i64,
    pub time: i64,
    pub need_item_i_d: u32,
    pub captain_count: i64,
    pub member_count: i64,
    pub quick_need_item: u32,
    pub quick_need_item_count: i64,
}
pub(super) struct Rules {
    pub areas: BTreeMap<(bool, u32), Area>,
    pub intervals: BTreeMap<u32, Interval>,
    pub max: i64,
    pub reduction: i64,
    pub supply: (i64, i64),
}
static RULES: OnceLock<Rules> = OnceLock::new();
pub(super) fn cfg() -> &'static Rules {
    RULES.get().expect("investigation catalog loaded")
}
pub(crate) async fn load(pool: &sqlx::PgPool, root: &Path) -> Result<()> {
    if RULES.get().is_some() {
        return Ok(());
    }
    let source: Value = serde_json::from_slice(&std::fs::read(root.join("data/Explore.json"))?)?;
    let config: Value =
        serde_json::from_slice(&std::fs::read(root.join("data/GlobalConfig.json"))?)?;
    let globals = |name: &str| -> Result<Vec<i64>> {
        config["config"]["datas"]
            .as_array()
            .context("global rows")?
            .iter()
            .find(|v| v["key"] == name)
            .and_then(|v| v["values"].as_array())
            .context("investigation setting")?
            .iter()
            .map(|v| Ok(v.as_str().context("string setting")?.parse()?))
            .collect()
    };
    let mut areas = BTreeMap::new();
    for (activity, table) in [(false, "explore_area"), (true, "explore_activity")] {
        for mut a in serde_json::from_value::<Vec<Area>>(source[table]["datas"].clone())? {
            let rows = if activity {
                &a.explore_activity_item
            } else {
                &a.explore_area_item
            };
            for v in rows {
                if v.rewar_item_i_d != 0 {
                    *a.rewards.entry(v.rewar_item_i_d).or_default() += 1;
                }
            }
            let range:(Option<i64>,Option<i64>)=sqlx::query_as("SELECT (extract(epoch FROM nullif($1,'')::timestamp AT TIME ZONE 'Asia/Shanghai')*1000)::bigint,(extract(epoch FROM nullif($2,'')::timestamp AT TIME ZONE 'Asia/Shanghai')*1000)::bigint")
                .bind(&a.start_time).bind(&a.end_time).fetch_one(pool).await?;
            a.opens = range.0.unwrap_or(i64::MIN);
            a.closes = range.1.unwrap_or(i64::MAX);
            areas.insert((activity, a.i_d), a);
        }
    }
    let intervals =
        serde_json::from_value::<Vec<Interval>>(source["explore_interval"]["datas"].clone())?
            .into_iter()
            .map(|r| (r.i_d, r))
            .collect();
    let s = globals("SupplyBox_Random_Time")?;
    ensure!(s.len() == 2 && s[0] <= s[1], "invalid supply timer");
    let _ = RULES.set(Rules {
        areas,
        intervals,
        max: globals("Explore_ProcessIng_MaxCount")?[0],
        reduction: globals("Explore_InterVal_ReduceTime")?[0] * 60000,
        supply: (s[0], s[1]),
    });
    Ok(())
}
