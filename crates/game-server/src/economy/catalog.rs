use super::invalid;
use serde_json::Value;
use std::{collections::BTreeMap, path::Path, sync::OnceLock};

pub(super) struct Template {
    pub tag: i32,
    pub quality: u32,
    pub related: i64,
}

pub(super) struct Catalog {
    pub items: BTreeMap<u32, Template>,
    pub collect_limit: usize,
    pub levels: BTreeMap<i32, i64>,
    pub achievements: Vec<(i64, i32)>,
    pub equipment_systems: BTreeMap<(u32, u32), i32>,
}

static CONTENT: OnceLock<Catalog> = OnceLock::new();

pub(super) fn get() -> Result<&'static Catalog, sqlx::Error> {
    CONTENT
        .get()
        .ok_or_else(|| invalid("native economy catalog not loaded"))
}

pub(super) fn load(resources: &Path) -> Result<(), sqlx::Error> {
    let read = |name: &str| -> Result<Value, sqlx::Error> {
        let raw = std::fs::read(resources.join("data").join(name))?;
        serde_json::from_slice(&raw).map_err(|_| invalid("invalid economy resource JSON"))
    };
    let catalog = super::explorer::items(read("Item.json")?)?;
    let mut items = BTreeMap::new();
    for row in catalog["item"]["datas"]
        .as_array()
        .ok_or_else(|| invalid("missing Item.item"))?
    {
        let id = row["i_d"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| invalid("invalid item ID"))?;
        let Some(tag) = row["new_bag_item_tag"].as_i64() else {
            continue;
        };
        let quality = row["quality"].as_u64().unwrap_or(0) as u32;
        if items
            .insert(
                id,
                Template {
                    tag: tag as i32,
                    quality,
                    related: row["relate_i_d"].as_i64().unwrap_or_default(),
                },
            )
            .is_some()
        {
            return Err(invalid("duplicate item ID"));
        }
    }
    let config = read("GlobalConfig.json")?;
    super::pets::load(resources,&config)?;
    super::treasure::load(resources)?;
    super::recruit::load(resources, &config)?;
    super::permanent::load_actors(resources)?;
    let collect_limit = config["config"]["datas"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["key"] == "Mail_CollectMax_Count"))
        .and_then(|r| r["values"][0].as_str())
        .and_then(|n| n.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .ok_or_else(|| invalid("missing mail collection limit"))?;
    let table = read("Level.json")?;
    super::recovery::configure(&config, &table)?;
    super::prayer::configure(resources)?;
    let mut levels = BTreeMap::new();
    for r in table["player_level"]["datas"]
        .as_array()
        .ok_or_else(|| invalid("missing player level rows"))?
    {
        levels.insert(
            r["i_d"]
                .as_i64()
                .ok_or_else(|| invalid("invalid level ID"))? as i32,
            r["need_exp"].as_i64().unwrap_or(0),
        );
    }
    let groups = read("AchieveQuest.json")?;
    let mut targets = std::collections::HashSet::new();
    for group in groups["achieve_quest_group"]["datas"]
        .as_array()
        .ok_or_else(|| invalid("missing achievement groups"))?
    {
        for row in group["achieve_quest_group_info"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Some(id) = row["achieve_condition_i_d"].as_i64() {
                targets.insert(id);
            }
        }
    }
    let rules = read("Achieve.json")?;
    let mut achievements = Vec::new();
    for r in rules["achieve"]["datas"]
        .as_array()
        .ok_or_else(|| invalid("missing achievement rows"))?
    {
        let id = r["i_d"].as_i64().unwrap_or(0);
        if targets.contains(&id)
            && r["new_achieve_condition"].as_i64() == Some(36)
            && !r["param"]
                .as_array()
                .is_some_and(|values| !values.is_empty())
        {
            if let Some(target) = r["count_param"].as_i64().filter(|v| *v > 0) {
                achievements.push((id, target as i32));
            }
        }
    }
    let mut equipment_systems = BTreeMap::new();
    for (name, kind, request) in [
        ("Weapon.json", "weapon", 1401),
        ("Armor.json", "armor", 1403),
    ] {
        let data = read(name)?;
        for row in data[kind]["datas"]
            .as_array()
            .ok_or_else(|| invalid("missing equipment templates"))?
        {
            let id = row["i_d"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| invalid("invalid equipment template"))?;
            equipment_systems.insert(
                (request, id),
                row["new_weapon_system_type"].as_i64().unwrap_or(0) as i32,
            );
        }
    }
    CONTENT
        .set(Catalog {
            items,
            collect_limit,
            levels,
            achievements,
            equipment_systems,
        })
        .map_err(|_| invalid("economy catalog already loaded"))?;
    Ok(())
}
