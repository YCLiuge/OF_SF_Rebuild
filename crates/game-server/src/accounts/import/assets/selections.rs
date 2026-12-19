use super::*;
use unicode_normalization::UnicodeNormalization;
fn pet_text(input: &str) -> String {
    use icu_properties::{
        props::{GeneralCategory, GeneralCategoryGroup},
        CodePointMapData,
    };
    if input.chars().count() > 180 {
        return String::new();
    }
    let normalized: String = input.nfc().collect();
    let clean = normalized.trim();
    if clean.encode_utf16().count() > 180
        || clean.chars().any(|c| {
            c != '\u{200d}'
                && GeneralCategoryGroup::Other
                    .contains(CodePointMapData::<GeneralCategory>::new().get(c))
        })
    {
        return String::new();
    }
    let lower = clean.to_ascii_lowercase();
    for (i, _) in lower.char_indices() {
        let suffix = &lower[i..];
        let boundary = i == 0
            || lower[..i]
                .chars()
                .next_back()
                .is_some_and(|c| c != '_' && !c.is_alphanumeric());
        if boundary {
            for prefix in ["ofk_", "oft_", "ofp_"] {
                if suffix.strip_prefix(prefix).is_some_and(|rest| {
                    rest.bytes()
                        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
                        .count()
                        >= 12
                }) {
                    return String::new();
                }
            }
            if suffix.strip_prefix("bearer").is_some_and(|rest| {
                rest.starts_with(char::is_whitespace) && !rest.trim_start().is_empty()
            }) {
                return String::new();
            }
        }
        if [
            "login_token",
            "login-token",
            "logintoken",
            "sdk_uid",
            "sdk-uid",
            "sdkuid",
            "access_token",
            "access-token",
            "accesstoken",
            "authorization",
            "profile_key",
            "profile-key",
            "profilekey",
        ]
        .iter()
        .any(|k| {
            suffix
                .strip_prefix(k)
                .is_some_and(|rest| rest.trim_start().starts_with([':', '=']))
        }) {
            return String::new();
        }
    }
    clean.replace('<', "＜").replace('>', "＞")
}
pub(super) const TOOLS: [(&str, u32); 8] = [
    ("insect_net_instance_id", 7),
    ("logging_axe_instance_id", 5),
    ("water_bottle_instance_id", 8),
    ("mining_hammer_instance_id", 6),
    ("collection_gloves_instance_id", 4),
    ("fishing_rod_instance_id", 18),
    ("vehicle_instance_id", 21),
    ("shovel_instance_id", 22),
];
const PROFILE: [(&str, u32); 4] = [
    ("avatar_frame", 44),
    ("pendant", 43),
    ("phone_background", 39),
    ("phone_case", 42),
];
const ACTOR: [(&str, u32); 2] = [("badge", 33), ("umbrella_id", 31)];
fn fields(v: &Value, allowed: &[&str], exact: bool) -> Result<()> {
    let map = v.as_object().ok_or_else(bad)?;
    if map.keys().any(|k| !allowed.contains(&k.as_str())) || (exact && map.len() != allowed.len()) {
        return Err(bad());
    }
    Ok(())
}
fn chosen(c: &Catalog, v: &Value, spec: &[(&str, u32)]) -> Result<Value> {
    fields(v, &spec.iter().map(|v| v.0).collect::<Vec<_>>(), false)?;
    let mut result = json!({});
    for &(k, tag) in spec {
        let Some(raw) = v.get(k) else { continue };
        let mut id = full(raw)?;
        if k == "phone_case" && id == 0 {
            id = 7000
        }
        if id != 0
            && !(k == "badge" && id == 5000)
            && c.row("Item", "item", id).map(|r| u(r, "new_bag_item_tag")) != Some(tag)
        {
            continue;
        }
        if k.starts_with("phone_") && !policy().phone.contains(&id) {
            continue;
        }
        result[k] = json!(id);
    }
    Ok(result)
}
fn pets(c: &Catalog, v: &Value) -> Result<Value> {
    const NUMS: [&str; 10] = [
        "item_id",
        "level",
        "nature_id",
        "integrity_id",
        "star",
        "catch_scene_id",
        "catch_area_id",
        "catch_time",
        "size",
        "weight",
    ];
    fields(v, &["total", "capacity", "entries"], true)?;
    let total = number(&v["total"], 3000)?;
    number(&v["capacity"], 3000)?;
    let records = rows(&v["entries"], 3000)?;
    if records.len() as u64 > total {
        return Err(bad());
    }
    let keys = NUMS
        .into_iter()
        .chain(["integrity", "special_color", "name", "active"])
        .collect::<Vec<_>>();
    let mut active = false;
    let mut valid = vec![];
    for r in records {
        fields(r, &keys, true)?;
        for k in NUMS {
            full(&r[k])?;
        }
        let used = r["active"].as_bool().ok_or_else(bad)?;
        r["special_color"].as_bool().ok_or_else(bad)?;
        let mut attrs = Set::new();
        for pair in rows(&r["integrity"], 6)? {
            let q = ns(pair, 2)?;
            if q[0] > 5 || !attrs.insert(q[0]) {
                return Err(bad());
            }
        }
        let text = r["name"].as_str().ok_or_else(bad)?;
        let name = pet_text(text);
        if u(r, "level") == 0
            || [
                ("pet", "item_id"),
                ("nature", "nature_id"),
                ("completeness", "integrity_id"),
            ]
            .iter()
            .any(|&(t, k)| c.row("Pet", t, u(r, k)).is_none())
        {
            continue;
        }
        if used && active {
            return Err(bad());
        }
        active |= used;
        let mut item = r.clone();
        item["name"] = json!(name);
        valid.push(item);
    }
    Ok(json!({"total":total,"capacity":v["capacity"],"entries":valid}))
}
pub(super) fn validate(
    c: &Catalog,
    data: &Value,
    plan: &mut Value,
    counts: &mut Value,
    actors: &Set<u32>,
    refs: &Map<u32, u32>,
) -> Result<()> {
    if let Some(raw) = data.get("pets") {
        let p = pets(c, raw)?;
        let count = p["entries"].as_array().unwrap().len();
        counts["可恢复宠物"] = json!(count);
        counts["缺少可用明细的宠物"] = json!(u(&p, "total") - count as u32);
        plan["pets"] = p;
    }
    let mut appearances = vec![];
    let mut seen = Set::new();
    if let Some(v) = data.get("appearance") {
        fields(v, &["profile", "actors"], true)?;
        let profile = chosen(c, &v["profile"], &PROFILE)?;
        let mut count = profile.as_object().unwrap().len();
        let max = c
            .table("Character", "character")
            .and_then(|v| v["datas"].as_array())
            .ok_or_else(bad)?
            .len();
        for r in rows(&v["actors"], max)? {
            let a = array(r, 3)?;
            let id = n(&a[0])?;
            if !seen.insert(id) {
                return Err(bad());
            }
            let picked = chosen(c, &a[1], &ACTOR)?;
            fields(&a[2], &TOOLS.iter().map(|v| v.0).collect::<Vec<_>>(), false)?;
            let mut tools = json!({});
            for (k, kind) in TOOLS {
                let Some(reference) = a[2].get(k) else {
                    continue;
                };
                let pair = ns(reference, 2)?;
                let (template, index) = (pair[0], pair[1]);
                if template == 0 && index == 0 {
                    tools[k] = json!([0, 0]);
                    continue;
                }
                if !c.row("Weapon", "weapon", template).is_some_and(|w| {
                    u(w, "new_weapon_system_type") == 6 && u(w, "new_weapon_type") == kind
                }) {
                    continue;
                }
                if index > 0
                    && !data["gear"]
                        .get((index - 1) as usize)
                        .is_some_and(|g| g[0] == 1 && g[1] == template)
                {
                    continue;
                }
                let mapped = refs.get(&index).copied().unwrap_or(0);
                if mapped != 0 || policy().tools.contains(&template) {
                    tools[k] = json!([template, mapped]);
                }
            }
            let total = picked.as_object().unwrap().len() + tools.as_object().unwrap().len();
            if actors.contains(&id) && total > 0 {
                count += total;
                appearances.push(json!([id, picked, tools]));
            }
        }
        if count > 0 {
            counts["外观选择"] = json!(count);
            plan["appearance"] = json!({"profile":profile,"actors":appearances});
        }
    }
    let mut all = vec![];
    let mut equipped = Set::new();
    let mut accepted = Set::new();
    for r in optional(data, "loadouts", 100)? {
        let a = array(r, 3)?;
        let actor = n(&a[0])?;
        let selected = n(&a[1])?;
        let mut presets = Map::new();
        for v in rows(&a[2], 3)? {
            let p = array(v, 2)?;
            let ix = n(&p[0])?;
            let slots = ns(&p[1], 8)?
                .into_iter()
                .map(|j| refs.get(&j).copied().unwrap_or(0))
                .collect::<Vec<_>>();
            let keys: Vec<_> = slots.iter().copied().filter(|x| *x != 0).collect();
            if ix > 2
                || keys.is_empty()
                || keys.iter().copied().collect::<Set<_>>().len() != keys.len()
            {
                continue;
            }
            let mut ok = true;
            for (i, id) in slots.iter().copied().enumerate().filter(|(_, j)| *j != 0) {
                let g = &plan["gear"][(id - 1) as usize];
                let k = if i == 0 {
                    1
                } else if i < 5 {
                    2
                } else {
                    3
                };
                if g[0] != k {
                    ok = false;
                    break;
                }
                if i < 5 {
                    let file = if k == 1 { "Weapon" } else { "Armor" };
                    let cfg = c
                        .row(file, &file.to_lowercase(), n(&g[1])?)
                        .ok_or_else(bad)?;
                    let actor_system = c.row("Character", "character", actor)
                        .map_or(0, |x| u(x, "new_weapon_system_type"));
                    if !crate::economy::wearable_system(actor_system, u(cfg, "new_weapon_system_type"))
                        || (k == 2 && u(cfg, "new_equip_type") != i as u32 - 1)
                    {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                presets.insert(ix, slots);
            }
        }
        if !actors.contains(&actor) || accepted.contains(&actor) {
            continue;
        }
        let Some(active) = presets.get(&selected) else {
            continue;
        };
        if active.iter().any(|j| *j != 0 && equipped.contains(j)) {
            continue;
        }
        equipped.extend(active.iter().copied().filter(|j| *j != 0));
        accepted.insert(actor);
        all.push(json!([
            actor,
            selected,
            presets.into_iter().collect::<Vec<_>>()
        ]));
    }
    counts["装备预设"] = json!(all
        .iter()
        .map(|r| r[2].as_array().unwrap().len())
        .sum::<usize>());
    plan["loadouts"] = json!(all);
    Ok(())
}
