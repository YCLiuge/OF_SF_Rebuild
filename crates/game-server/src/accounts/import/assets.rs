//! Portable public progress imports. The source's equipment IDs are references into its
//! gear list. Actual instance keys are allocated once under the destination player's lock.
use super::{bad, number, rows, Catalog, Result, Tx};
use crate::{economy, proto as pb};
use pb::item_info::Item;
use prost::Message;
use serde_json::{json, Value};
use std::collections::{BTreeMap as Map, BTreeSet as Set};
mod restore;
mod selections;
pub(super) use restore::apply;
pub(super) const TABLES: &[&str] = &[
    "of_native_econ_items",
    "of_native_econ_instance_watermark",
    "of_native_econ_characters",
    "of_native_econ_owned",
    "of_native_econ_pet_limits",
    "of_native_life_base",
];
fn n(v: &Value) -> Result<u32> {
    Ok(number(v, i32::MAX as u64)? as u32)
}
fn full(v: &Value) -> Result<u32> {
    Ok(number(v, u32::MAX as u64)? as u32)
}
fn array(v: &Value, size: usize) -> Result<&Vec<Value>> {
    let a = rows(v, size)?;
    if a.len() != size {
        return Err(bad());
    }
    Ok(a)
}
fn ns(v: &Value, size: usize) -> Result<Vec<u32>> {
    array(v, size)?.iter().map(n).collect()
}
fn optional<'a>(v: &'a Value, key: &str, limit: usize) -> Result<&'a [Value]> {
    match v.get(key) {
        Some(a) => Ok(rows(a, limit)?),
        None => Ok(&[]),
    }
}
fn u(v: &Value, k: &str) -> u32 {
    v[k].as_u64().unwrap_or(0) as u32
}
#[derive(serde::Deserialize)]
struct Entitlements {
    items: Map<u32, i64>,
    automatic: Set<u32>,
    phone: Set<u32>,
    tools: Set<u32>,
}
fn policy() -> &'static Entitlements {
    static POLICIES: std::sync::LazyLock<[Entitlements; 2]> = std::sync::LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../content/import-entitlements.json"))
            .expect("bundled original starter policies")
    });
    &POLICIES[usize::from(crate::management::rules::active().starter_teachable_actions != 0)]
}
fn tool(r: &Value) -> bool {
    policy().tools.contains(&u(r, "i_d"))
}
pub(super) fn validate(
    c: &Catalog,
    data: &Value,
    plan: &mut Value,
    counts: &mut Value,
) -> Result<()> {
    let mut stacks = Map::new();
    for v in rows(&data["stacks"], super::STACK_LIMIT)? {
        let a = ns(v, 2)?;
        let (id, amount) = (a[0], a[1]);
        let Some(item) = c.row("Item", "item", id) else {
            continue;
        };
        let tag = u(item, "new_bag_item_tag");
        if amount == 0
            || !matches!(
                tag,
                4 | 6
                    | 7
                    | 8
                    | 10
                    | 13
                    | 14
                    | 15
                    | 18
                    | 19
                    | 20
                    | 25
                    | 26
                    | 30
                    | 31
                    | 33
                    | 34
                    | 39
                    | 40
                    | 42
                    | 43
                    | 44
                    | 45
                    | 46
                    | 52
                    | 54
            )
        {
            continue;
        }
        if matches!(id,101..=105|107..=114|117|119..=122|124..=126|131..=134|1600..=1607|6007|6013|6019|6030..=6036|6039|6040|6043|6053)
        {
            continue;
        }
        if policy().automatic.contains(&id)
            || policy()
                .items
                .get(&id)
                .is_some_and(|&quantity| quantity >= i64::from(amount) || tag == 40)
        {
            continue;
        }
        stacks.insert(id, json!([id, amount.min(99999), tag]));
    }
    let max_styles = c
        .table("GlobalConfig", "config")
        .and_then(|v| v["datas"].as_array())
        .and_then(|a| a.iter().find(|v| v["key"] == "Fashion_ColoringPlan_Count"))
        .and_then(|v| {
            v["values"][0]
                .as_str()
                .and_then(|s| s.parse::<u32>().ok())
                .or_else(|| v["values"][0].as_u64().map(|n| n as u32))
        })
        .ok_or_else(bad)?;
    let mut outfits = Map::new();
    for r in rows(&data["outfits"], 3500)? {
        let a = array(r, 2)?;
        let id = n(&a[0])?;
        let mut clean = Map::new();
        for scheme in rows(&a[1], 16)? {
            let s = array(scheme, 2)?;
            let index = n(&s[0])?;
            let mut colors = Map::new();
            for value in rows(&s[1], economy::dye::REGION_LIMIT)? {
                let rgba = ns(value, 4)?;
                if (rgba[0] as usize) < economy::dye::REGION_LIMIT
                    && rgba[1..].iter().all(|&v| v <= 255)
                {
                    colors.insert(rgba[0], rgba);
                }
            }
            if index < max_styles {
                clean.insert(index, colors.into_values().collect::<Vec<_>>());
            }
        }
        if c.row("Fashion", "fashion_info", id)
            .and_then(|r| r["asset_full_name"].as_str())
            .is_none_or(str::is_empty)
        {
            continue;
        }
        if policy().items.contains_key(&id)
            && clean
                .iter()
                .all(|(index, colors)| *index == 0 && colors.is_empty())
        {
            continue;
        }
        outfits.insert(id, json!([id, clean.into_iter().collect::<Vec<_>>()]));
    }
    counts["背包物品"] = json!(stacks.len());
    counts["服饰"] = json!(outfits.len());
    plan["stacks"] = json!(stacks.into_values().collect::<Vec<_>>());
    plan["outfits"] = json!(outfits.into_values().collect::<Vec<_>>());
    let (actors, refs) = equipment(c, data, plan, counts, true)?;
    selections::validate(c, data, plan, counts, &actors, &refs)?;
    Ok(())
}

pub(super) fn equipment(
    c: &Catalog, data: &Value, plan: &mut Value, counts: &mut Value, deduct_realm_grants: bool,
) -> Result<(Set<u32>, Map<u32, u32>)> {
    let raw_rods = optional(data, "fishing_rods", super::GEAR_LIMIT)?
        .iter()
        .map(|v| ns(v, 3))
        .collect::<Result<Vec<_>>>()?;
    let mut gear = vec![];
    let mut refs = Map::new();
    let mut rod_wear = Map::new();
    for rod in &raw_rods {
        let (durability, equipped) = rod_wear.entry(rod[1]).or_insert((u32::MAX, false));
        *durability = (*durability).min(rod[2]);
        *equipped |= rod[0] != 0;
    }
    let has_appearance = data.get("appearance").is_some();
    for (index, row) in rows(&data["gear"], super::GEAR_LIMIT)?.iter().enumerate() {
        let kind = n(&row[0])?;
        let resource = match kind {
            1 => "Weapon",
            2 => "Armor",
            3 => "Poster",
            _ => return Err(bad()),
        };
        let a = ns(row, if kind == 3 { 3 } else { 4 })?;
        let key = a[1];
        let lower = resource.to_lowercase();
        let Some(cfg) = c.row(resource, &lower, key) else {
            continue;
        };
        if c.row("Item", "item", key).map(|r| u(r, "new_bag_item_tag"))
            != Some([2, 3, 5][kind as usize - 1])
        {
            continue;
        }
        let orig = index as u32 + 1;
        let value = if kind == 3 {
            json!([kind, key, a[2].clamp(1, 5)])
        } else {
            let field = format!("{lower}_property");
            let ranks = c
                .row(resource, &field, u(cfg, &format!("{field}_i_d")))
                .and_then(|r| r[format!("{field}_group_info")].as_array());
            let level = a[2].clamp(1, 100);
            if u(cfg, "item_i_d") == 0
                || !ranks.is_some_and(|r| {
                    r.iter()
                        .any(|e| (u(e, "min_level")..=u(e, "max_level")).contains(&level))
                })
            {
                continue;
            }
            let rank = a[3].min(if kind == 1 { 5 } else { 20 });
            let needs_wear = rod_wear.get(&orig).is_some_and(|&(durability, equipped)| {
                durability < u(cfg, "durability") || (equipped && !has_appearance)
            });
            if deduct_realm_grants && kind == 1 && tool(cfg) && level == 1 && rank <= 1 && !needs_wear {
                continue;
            }
            json!([kind, key, level, rank])
        };
        gear.push(value);
        refs.insert(orig, gear.len() as u32);
    }
    let actors: Set<_> = plan["heroes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r[0].as_u64().map(|n| n as u32))
        .collect();
    let mut rods = Map::new();
    let mut wear = Map::new();
    for r in raw_rods {
        let actor = r[0];
        let Some(&ix) = refs.get(&r[1]) else { continue };
        let g = &gear[ix as usize - 1];
        let Some(cfg) = c.row("Weapon", "weapon", n(&g[1])?) else {
            continue;
        };
        if (actor != 0 && !actors.contains(&actor))
            || n(&g[0])? != 1
            || u(cfg, "new_weapon_type") != 18
            || u(cfg, "new_weapon_system_type") != 6
        {
            continue;
        }
        let remaining = r[2].min(u(cfg, "durability"));
        if (actor != 0 && rods.insert(actor, ix).is_some())
            || wear
                .insert(ix, remaining)
                .is_some_and(|prior| prior != remaining)
        {
            return Err(bad());
        }
    }
    let mut rod_list = vec![];
    let mut worn = Set::new();
    for (&actor, &ix) in &rods {
        rod_list.push([actor, ix, wear[&ix]]);
        worn.insert(ix);
    }
    for (&ix, &durability) in &wear {
        if !worn.contains(&ix) {
            rod_list.push([0, ix, durability]);
        }
    }
    if !rod_list.is_empty() {
        counts["探索员鱼竿"] = json!(rods.len());
        counts["鱼竿耐久"] = json!(wear.len());
    }
    counts["装备"] = json!(gear.len());
    plan["gear"] = json!(gear);
    plan["fishing_rods"] = json!(rod_list);
    Ok((actors, refs))
}
