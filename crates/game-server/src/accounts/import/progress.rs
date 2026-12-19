use super::*;
use crate::proto as pb;
use prost::Message;
use std::collections::{BTreeMap, HashMap, HashSet};

pub(super) const TABLES: &[&str] = &[
    "of_native_econ_characters",
    "of_native_econ_achievements",
    "of_native_journal_quests",
    "of_native_journal_chapters",
    "of_native_import_quest_history",
    "of_native_life_base",
];
const LIMITS: [(&str, usize); 7] = [
    ("heroes", 100),
    ("quests", 6000),
    ("chapters", 100),
    ("achievements", 32_000),
    ("stacks", super::STACK_LIMIT),
    ("outfits", 3500),
    ("gear", super::GEAR_LIMIT),
];
const EXTRA: &[&str] = &[
    "format",
    "player",
    "identity",
    "team",
    "loadouts",
    "progress_location",
    "head",
    "gather_totals",
    "pets",
    "field_progress",
    "highest_world_level",
    "fishing_rods",
    "profile_sign",
    "profile_birthday",
    "badge_tree",
    "character_achievements",
    "achievement_book",
    "map_history",
    "achievements_observed_at",
    "home",
    "appearance",
];
fn n(v: &Value) -> u32 {
    v.as_u64().unwrap_or(0) as u32
}
fn arr(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}
fn nums(v: &Value, len: usize) -> Result<Vec<u32>> {
    rows(v, len)?
        .iter()
        .map(|x| Ok(number(x, i32::MAX as u64)? as u32))
        .collect::<Result<Vec<_>>>()
        .and_then(|a| if a.len() == len { Ok(a) } else { Err(bad()) })
}
fn nested(c: &Catalog, file: &str, table: &str, id: u32, key: &str) -> Vec<Value> {
    c.row(file, table, id)
        .and_then(|v| v[key].as_array())
        .cloned()
        .unwrap_or_default()
}
fn records<'a>(c: &'a Catalog, f: &str, k: &str) -> impl Iterator<Item = &'a Value> {
    c.table(f, k)
        .and_then(|v| v["datas"].as_array())
        .into_iter()
        .flatten()
}
fn looks(v: &Value) -> Result<Vec<Value>> {
    let mut used = HashSet::new();
    let mut out = vec![];
    for (pos, look) in rows(v, 3)?.iter().enumerate() {
        let (slot, parts, dyes, hide, braid) = if look.as_array().is_some_and(|r| r.len() == 8) {
            let old = nums(look, 8)?;
            let mut parts = vec![0u32; 13];
            for (from, to) in [0, 1, 2, 3, 5, 6, 11, 12].into_iter().enumerate() {
                parts[to] = old[from]
            }
            (pos as u64, parts, vec![0; 13], 0, 0)
        } else {
            if rows(look, 5)?.len() != 5 {
                return Err(bad());
            }
            (
                number(&look[0], 2)?,
                nums(&look[1], 13)?,
                nums(&look[2], 13)?,
                number(&look[3], 1)?,
                number(&look[4], 1)?,
            )
        };
        if !used.insert(slot) {
            return Err(bad());
        }
        out.push(json!([slot, parts, dyes, hide, braid]));
    }
    Ok(out)
}
fn birth(v: &Value) -> Result<String> {
    let txt = v.as_str().ok_or_else(bad)?;
    let p: Vec<_> = txt.split('-').collect();
    if p.len() != 3
        || p[0].len() != 4
        || p.iter()
            .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
        || p[1..].iter().any(|s| s.len() > 2)
    {
        return Err(bad());
    }
    let digits: Vec<u32> = p.iter().map(|s| s.parse().unwrap_or(0)).collect();
    let (y, m, d) = (digits[0], digits[1], digits[2]);
    let end = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        _ => 0,
    };
    if y == 0 || d == 0 || d > end {
        return Err(bad());
    }
    Ok(format!("{y:04}-{m:02}-{d:02}"))
}
fn goals(c: &Catalog, id: u32) -> HashSet<u32> {
    let Some(q) = c.row("Quest", "quest", id) else {
        return HashSet::new();
    };
    nested(
        c,
        "Quest",
        "condition_set_group",
        n(&q["condition_set_group_i_d"]),
        "quest_condition_set",
    )
    .into_iter()
    .flat_map(|r| arr(&r["achieve_condition_i_d"]).map(n).collect::<Vec<_>>())
    .collect()
}
pub(super) fn daily_fish_goals(c: &Catalog) -> HashSet<u32> {
    records(c, "Fishing", "fishing_level")
        .flat_map(|r| arr(&r["fishing_level_quest"]))
        .map(|r| n(&r["achieve_condition_i_d"]))
        .collect()
}

pub(super) fn catch_floor(c: &Catalog, daily: &HashSet<u32>, id: u32, status: u64, cs: &[Vec<u32>]) -> u32 {
    let ids: HashSet<_> = cs.iter().map(|condition| condition[0]).collect();
    if !(1..=3).contains(&status) || ids.len() != cs.len() {
        return 1;
    }
    let authored = if id == 0 {
        ids.len() == 1 && ids.is_subset(daily)
    } else {
        ids == goals(c, id)
    };
    if !authored {
        return 1;
    }
    cs.iter().filter(|r| r[2] > 0 && (1..=3).contains(&r[1])).filter_map(|r| {
        let achievement = c.row("Achieve", "achieve", r[0])?;
        let species = achievement["param"].as_array()?;
        if n(&achievement["new_achieve_condition"]) != 28 || species.len() != 1 { return None }
        let fish = c.row("Fishing", "fishing_info", n(&species[0]))?;
        Some(n(&fish["need_level"]).max(1))
    }).max().unwrap_or(1)
}
fn book(c: &Catalog) -> HashSet<u32> {
    records(c, "AchieveQuest", "achieve_quest_group")
        .flat_map(|r| arr(&r["achieve_quest_group_info"]))
        .map(|r| n(&r["achieve_condition_i_d"]))
        .collect()
}
pub(super) fn validate(c: &Catalog, v: &Value) -> Result<(Value, Value)> {
    let map = v.as_object().ok_or_else(bad)?;
    if v["format"] != "of-sf-progress/1"
        || map
            .keys()
            .any(|k| !EXTRA.contains(&k.as_str()) && !LIMITS.iter().any(|(s, _)| *s == k))
    {
        return Err(bad());
    }
    let mut plan = json!({});
    for (key, limit) in LIMITS {
        rows(&v[key], limit)?;
        plan[key] = json!([]);
    }
    let p = nums(&v["player"], 3)?;
    let last = records(c, "Level", "player_level")
        .map(|x| n(&x["i_d"]))
        .max()
        .ok_or_else(bad)?;
    let cfg = c.row("Level", "player_level", p[0]).ok_or_else(bad)?;
    let highest = records(c, "Level", "world_level")
        .map(|x| n(&x["level"]))
        .max()
        .ok_or_else(bad)?;
    let tier = |x: u32| {
        if x <= highest + 1 {
            Ok(x.min(highest))
        } else {
            Err(bad())
        }
    };
    let current = tier(p[2])?;
    plan["player"] = json!([
        p[0],
        p[1].min(if p[0] == last {
            100000
        } else {
            n(&cfg["need_exp"]).saturating_sub(1)
        }),
        current
    ]);
    if let Some(x) = v.get("highest_world_level") {
        plan["highest_world_level"] = current
            .max(tier(number(x, i32::MAX as u64)? as u32)?)
            .into();
    }
    let mut counts = json!({"队长等级":p[0]});
    for (key, field, label) in [
        ("profile_birthday", "date", "个人生日"),
        ("profile_sign", "text", "个人签名"),
    ] {
        if let Some(x) = v.get(key) {
            if x.as_object().is_none_or(|m| m.len() != 2) || !x["hidden"].is_boolean() {
                return Err(bad());
            }
            let txt = if field == "date" {
                birth(&x[field])?
            } else {
                let t = x[field].as_str().ok_or_else(bad)?;
                let max = records(c, "GlobalConfig", "config")
                    .find(|r| r["key"] == "Player_Sign_Text_Cout")
                    .and_then(|r| r["values"][0].as_str()?.parse().ok())
                    .unwrap_or(40);
                if t.encode_utf16().count() > max
                    || crate::profile::signature(t).as_deref() != Some(t)
                {
                    return Err(bad());
                }
                t.to_owned()
            };
            plan[key] = json!({"hidden":x["hidden"],field:txt});
            counts[label] = 1.into();
        }
    }
    if let Some(h) = v.get("head") {
        let n = number(h, i32::MAX as u64)? as u32;
        if c.row("Head", "head", n).is_some() {
            plan["head"] = n.into();
        }
    }
    let mut heroes = vec![];
    let mut costumes = 0;
    for h in arr(&v["heroes"]) {
        if rows(h, 8)?.len() != 8 {
            return Err(bad());
        }
        for k in [0, 1, 2, 3, 4, 7] {
            number(&h[k], i32::MAX as u64)?;
        }
        let skills = rows(&h[5], 16)?
            .iter()
            .map(|s| nums(s, 2))
            .collect::<Result<Vec<_>>>()?;
        let outfits = looks(&h[6])?;
        let id = n(&h[0]);
        let Some(rule) = c
            .row("Character", "character", id)
            .filter(|r| n(&r["default_weapon_i_d"]) > 0)
        else {
            continue;
        };
        let cap = nested(
            c,
            "Character",
            "level_rule",
            n(&rule["rule_i_d"]),
            "level_rule_info",
        )
        .iter()
        .map(|v| n(&v["top_max_level"]))
        .filter(|x| *x <= n(&h[2]).max(20))
        .max()
        .unwrap_or(20);
        let level = n(&h[1]).clamp(1, cap);
        let exp = nested(
            c,
            "Character",
            "level",
            n(&rule["growth_level_i_d"]),
            "level_info",
        )
        .iter()
        .find(|x| n(&x["level"]) == level)
        .map_or(0, |r| n(&r["need_exp"]))
        .saturating_sub(1);
        let star = nested(
            c,
            "Character",
            "character_star",
            n(&rule["star_effect_i_d"]),
            "star_info",
        )
        .iter()
        .map(|s| n(&s["star"]))
        .max()
        .unwrap_or(0);
        costumes += outfits.len();
        heroes.push(json!([
            id,
            level,
            cap,
            n(&h[3]).min(exp),
            n(&h[4]).min(star),
            skills,
            outfits,
            n(&h[7]).min(2)
        ]));
    }
    let roster: HashSet<_> = heroes.iter().map(|h| n(&h[0])).collect();
    let team = match v.get("team") {
        Some(v) => nums(v, 3)?,
        None => vec![0; 3],
    };
    let active: Vec<_> = team.iter().filter(|i| **i > 0).collect();
    let valid = team[0] != 0
        && active.iter().all(|k| roster.contains(*k))
        && active.iter().collect::<HashSet<_>>().len() == active.len();
    counts["已编队人数"] = if valid { active.len() } else { 0 }.into();
    counts["装备预设"] = 0.into();
    counts["穿搭预设"] = costumes.into();
    counts["探索员"] = heroes.len().into();
    plan["heroes"] = heroes.into();
    plan["team"] = if valid { json!(team) } else { json!([]) };
    let mut chapters = vec![];
    for row in arr(&v["chapters"]) {
        if rows(row, 2)?.len() != 2 {
            return Err(bad());
        }
        let id = number(&row[0], i32::MAX as u64)? as u32;
        let mut ids = rows(&row[1], 256)?
            .iter()
            .map(|v| number(v, i32::MAX as u64))
            .collect::<Result<BTreeSet<_>>>()?;
        if let Some(r) = c.row("Story", "story_chapter", id) {
            ids.retain(|i| arr(&r["story_list"]).any(|v| v.as_u64() == Some(*i)));
            chapters.push(json!([id, ids]));
        }
    }
    counts["章节领奖记录"] = chapters.len().into();
    plan["chapters"] = chapters.into();
    let groups: HashSet<u32> = records(c, "Story", "story")
        .map(|r| n(&r["quest_i_d"]))
        .filter(|i| *i > 0)
        .collect();
    let legal: HashSet<u32> = records(c, "Quest", "quest")
        .filter(|r| groups.contains(&n(&r["quest_group"])))
        .map(|r| n(&r["i_d"]))
        .collect();
    let events: HashSet<u32> = records(c, "Activity", "activity")
        .map(|r| n(&r["quest_i_d"]))
        .collect();
    let pool_ids: HashSet<u32> = records(c, "NPC", "info")
        .flat_map(|a| arr(&a["funcs"]))
        .filter(|a| n(&a["new_n_p_c_function"]) == 13)
        .map(|a| n(&a["sub_meter_i_d"]))
        .collect();
    let delegates: HashSet<_> = records(c, "NPC", "delegate_quest_pool")
        .filter(|p| pool_ids.contains(&n(&p["i_d"])))
        .flat_map(|p| arr(&p["delegate_quest_pool_group_info"]))
        .map(|r| n(&r["quest_i_d"]))
        .collect();
    let mut inferred = HashMap::<BTreeSet<u32>, Vec<u32>>::new();
    for &qid in &legal {
        let set = goals(c, qid);
        if !set.is_empty() {
            inferred
                .entry(set.into_iter().collect())
                .or_default()
                .push(qid)
        }
    }
    let daily_fish = daily_fish_goals(c);
    let mut fishing_floor = 1;
    let mut quests = vec![];
    let mut extra = BTreeMap::<u32, Option<(&str, Value)>>::new();
    for q in arr(&v["quests"]) {
        if rows(q, 4)?.len() != 4 {
            return Err(bad());
        }
        let mut id = number(&q[0], i32::MAX as u64)? as u32;
        let status = number(&q[1], i32::MAX as u64)?;
        let count = number(&q[2], i32::MAX as u64)?;
        let mut cs = rows(&q[3], 64)?
            .iter()
            .map(|v| nums(v, 3))
            .collect::<Result<Vec<_>>>()?;
        let ids = cs.iter().map(|r| r[0]).collect::<BTreeSet<_>>();
        fishing_floor = fishing_floor.max(catch_floor(c, &daily_fish, id, status, &cs));
        if id == 0 {
            if let Some(qids) = inferred.get(&ids).filter(|s| s.len() == 1) {
                id = qids[0]
            }
        }
        let Some(config) = c.row("Quest", "quest", id) else {
            continue;
        };
        if !(1..=3).contains(&status)
            || ids.len() != cs.len()
            || ids != goals(c, id).into_iter().collect()
            || cs.iter().any(|x| x[1] > 3)
        {
            continue;
        }
        let main = legal.contains(&id);
        let kind = n(&config["new_type"]);
        let limit = n(&config["limit_num"]);
        let persistent = limit == 1
            && matches!(kind, 2 | 3 | 8 | 9)
            && !events.contains(&id)
            && (kind != 8 || delegates.contains(&id))
            && (count <= 1 || status == 3);
        if !main
            && (cs.is_empty()
                || ids
                    .iter()
                    .any(|i| c.row("Achieve", "achieve", *i).is_none()))
        {
            continue;
        }
        if main || persistent {
            for cond in &mut cs {
                let cap = c
                    .row("Achieve", "achieve", cond[0])
                    .and_then(|r| r["count_param"].as_u64())
                    .unwrap_or(1);
                cond[2] = cond[2].min(cap as u32);
            }
        }
        if main {
            quests.push(json!([id, status, count.min(u64::from(limit.max(1))), cs]));
        } else {
            let value = (
                if persistent {
                    "additional_quests"
                } else {
                    "import_quest_history"
                },
                json!([id, status, count, cs]),
            );
            extra
                .entry(id)
                .and_modify(|prior| {
                    if prior.as_ref() != Some(&value) {
                        *prior = None
                    }
                })
                .or_insert(Some(value));
        }
    }
    if fishing_floor > 1 {
        plan["fishing_level_floor"] = fishing_floor.into();
        counts["钓获记录证实的最低钓鱼等级"] = fishing_floor.into();
    }
    counts["剧情任务"] = quests.len().into();
    plan["quests"] = quests.into();
    for (key, label) in [
        ("additional_quests", "支线、委托及番外等一次性任务"),
        ("import_quest_history", "未激活的历史任务"),
    ] {
        let qs: Vec<_> = extra
            .values()
            .flatten()
            .filter(|(k, _)| *k == key)
            .map(|(_, v)| v)
            .collect();
        if !qs.is_empty() {
            counts[label] = qs.len().into();
            plan[key] = json!(qs);
        }
    }
    let targets = book(c);
    let mut ach = vec![];
    for a in arr(&v["achievements"]) {
        let ns = nums(a, 2)?;
        if let Some(cfg) = c.row("Achieve", "achieve", ns[0]) {
            let cap = n(&cfg["count_param"]);
            if ns[1] > 0
                && cap > 0
                && (targets.contains(&ns[0])
                    || matches!(
                        n(&cfg["new_achieve_condition"]),
                        6 | 36 | 38 | 74 | 75 | 76 | 82 | 124 | 129 | 131
                    ))
            {
                ach.push(json!([ns[0], ns[1].min(cap)]));
            }
        }
    }
    plan["achievements"] = ach.into();
    counts["个人成就"] = arr(&plan["achievements"]).count().into();
    if let Some(stamp) = v.get("achievements_observed_at") {
        let t = number(stamp, i64::MAX as u64)?;
        if (1672531200
            ..=std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
                + 86400)
            .contains(&t)
        {
            plan["achievements_observed_at"] = t.into();
        }
    }
    Ok((plan, counts))
}
pub(super) fn repair(p: Value, counts: Value, label: i64) -> Result<(Value, Value)> {
    let c = CATALOG.get().ok_or_else(bad)?;
    let targets = book(c);
    let items: Vec<_> = arr(&p["achievements"])
        .filter(|a| targets.contains(&n(&a[0])))
        .collect();
    let mut plan = json!({"achievements":items,"history_repair_uid":label});
    for k in ["map_history", "achievement_book"] {
        if let Some(v) = p.get(k) {
            plan[k] = v.clone();
        }
    }
    let mut out = json!({"成就进度记录":items.len(),"成就领奖记录":arr(&p["achievement_book"]["individual"]).count()+arr(&p["achievement_book"]["groups"]).count()});
    for k in ["地图探索进度", "地图已发现点位", "成就获得日期"] {
        if let Some(v) = counts.get(k) {
            out[k] = v.clone();
        }
    }
    if out
        .as_object()
        .is_none_or(|s| !s.values().any(|x| x.as_u64().unwrap_or(0) > 0))
    {
        return Err(bad());
    }
    Ok((plan, out))
}
pub(super) async fn apply(tx: &mut Tx<'_>, uid: i64, p: &Value, repair: bool) -> Result<()> {
    let achievements: BTreeMap<i64, i64> = arr(&p["achievements"])
        .map(|a| (i64::from(n(&a[0])), i64::from(n(&a[1]))))
        .collect();
    if !achievements.is_empty() {
        let (ids, values): (Vec<_>, Vec<_>) = achievements.into_iter().unzip();
        sqlx::query("INSERT INTO of_native_econ_achievements AS a SELECT $1,* FROM unnest($2::bigint[],$3::bigint[]) ON CONFLICT(uid,achievement) DO UPDATE SET count=greatest(a.count,excluded.count)").bind(uid).bind(ids).bind(values).execute(&mut **tx).await?;
    }
    if repair {
        return Ok(());
    }
    if let Some(floor) = p["fishing_level_floor"].as_i64().filter(|n| *n > 1) {
        sqlx::query("INSERT INTO of_native_life_base(uid,kind,level,proficiency) VALUES($1,2,$2,0) ON CONFLICT(uid,kind) DO UPDATE SET level=greatest(of_native_life_base.level,excluded.level)").bind(uid).bind(floor).execute(&mut **tx).await?;
    }
    let levels = &p["player"];
    let world = n(&levels[2]) as i32;
    let high = n(&p["highest_world_level"]).max(world as u32);
    let sig = p["profile_sign"]["text"].as_str();
    let hidden = p["profile_sign"]["hidden"].as_bool();
    sqlx::query("UPDATE of_native_players SET level=$2,exp=$3,world_selected=$4,world_highest=greatest(world_highest,$5),birthday=coalesce($6,birthday),hide_birthday=coalesce($7,hide_birthday),head=coalesce($8,head),sign=coalesce($9,sign),hide_value=CASE WHEN $10::boolean THEN hide_value | 2 WHEN NOT $10 THEN hide_value & ~2 ELSE hide_value END WHERE uid=$1")
        .bind(uid).bind(n(&levels[0])as i32).bind(i64::from(n(&levels[1]))).bind(world).bind(high as i32).bind(p["profile_birthday"]["date"].as_str()).bind(p["profile_birthday"]["hidden"].as_bool()).bind(p["head"].as_i64()).bind(sig).bind(hidden).execute(&mut **tx).await?;
    let c = CATALOG.get().ok_or_else(bad)?;
    let mut main = pb::PlayerMainDataRsp::decode(
        include_bytes!("../../../content/starter-main.pb").as_slice(),
    )
    .map_err(|_| bad())?;
    if let Some(team) = p["team"].as_array().filter(|v| v.len() == 3) {
        main.team = Some(pb::Team {
            char1: n(&team[0]),
            char2: n(&team[1]),
            char3: n(&team[2]),
        });
    }
    for h in arr(&p["heroes"]) {
        let id = n(&h[0]);
        let mut actor = main
            .characters
            .iter()
            .find(|a| a.character_id == id)
            .cloned()
            .unwrap_or_else(|| pb::Character {
                character_id: id,
                ..Default::default()
            });
        actor.level = n(&h[1]);
        actor.max_level = n(&h[2]);
        actor.exp = n(&h[3]);
        actor.star = n(&h[4]);
        let cfg = c.row("Character", "character", id).ok_or_else(bad)?;
        let saved: BTreeMap<_, _> = arr(&h[5]).map(|s| (n(&s[0]), n(&s[1]))).collect();
        let allowed = arr(&cfg["spell_i_ds"])
            .chain(arr(&cfg["ex_spell_i_ds"]))
            .map(n)
            .filter(|v| *v > 0)
            .collect::<BTreeSet<_>>();
        for spell in allowed {
            let max = c
                .raw("CharacterSkills")
                .and_then(|c| c["steps"].get(spell.to_string()))
                .and_then(Value::as_array)
                .filter(|a| a.iter().any(|x| n(x) != 0))
                .map_or(1, Vec::len) as u32;
            if let Some(existing) = actor
                .character_skill_list
                .iter_mut()
                .find(|s| s.skill_id == spell)
            {
                existing.skill_level = saved
                    .get(&spell)
                    .copied()
                    .unwrap_or(existing.skill_level)
                    .clamp(1, max);
            } else {
                actor.character_skill_list.push(pb::CharacterSkill {
                    skill_id: spell,
                    skill_level: saved.get(&spell).copied().unwrap_or(1).clamp(1, max),
                    ..Default::default()
                });
            }
        }
        sqlx::query("INSERT INTO of_native_econ_characters VALUES($1,$2,$3) ON CONFLICT(uid,character_id) DO UPDATE SET payload=excluded.payload").bind(uid).bind(i64::from(id)).bind(actor.encode_to_vec()).execute(&mut **tx).await?;
    }
    // The original first entry grants the default explorer and the seven restored roles
    // even to imported accounts. Ordinary new-account roster gifts are separate.
    main.characters.retain(|c| {
        matches!(
            c.character_id,
            101001 | 102003 | 102004 | 103001 | 202003 | 302001 | 402001 | 403003
        )
    });
    let (ids, blobs): (Vec<_>, Vec<_>) = main
        .characters
        .iter()
        .map(|c| (i64::from(c.character_id), c.encode_to_vec()))
        .unzip();
    sqlx::query("INSERT INTO of_native_econ_characters SELECT $1,* FROM unnest($2::bigint[],$3::bytea[]) ON CONFLICT(uid,character_id) DO NOTHING")
        .bind(uid).bind(ids).bind(blobs).execute(&mut **tx).await?;
    sqlx::query("UPDATE of_native_players SET main_snapshot=$2 WHERE uid=$1")
        .bind(uid)
        .bind(main.encode_to_vec())
        .execute(&mut **tx)
        .await?;
    let mut evidence = pb::QuestDetail::default();
    for (k, table) in [
        ("quests", "of_native_journal_quests"),
        ("additional_quests", "of_native_journal_quests"),
        ("import_quest_history", "of_native_import_quest_history"),
    ] {
        let mut entries = BTreeMap::new();
        for q in arr(&p[k]) {
            let id = n(&q[0]);
            let quest = pb::Quest {
                quest_id: id,
                status: n(&q[1]) as i32,
                complete_count: n(&q[2]),
                bonus_times: 1,
                conditions: arr(&q[3])
                    .map(|s| pb::Condition {
                        condition_id: n(&s[0]),
                        status: n(&s[1]) as i32,
                        progress: n(&s[2]),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            };
            if (100011..=100013).contains(&id) {
                evidence.quests.push(quest.clone());
            }
            entries.insert(i64::from(id), quest.encode_to_vec());
        }
        if !entries.is_empty() {
            let (ids, data): (Vec<_>, Vec<_>) = entries.into_iter().unzip();
            let conflict = if k == "quests" {
                "DO UPDATE SET payload=excluded.payload"
            } else {
                "DO NOTHING"
            };
            sqlx::query(&format!("INSERT INTO {table} SELECT $1,* FROM unnest($2::bigint[],$3::bytea[]) ON CONFLICT(uid,quest) {conflict}")).bind(uid).bind(ids).bind(data).execute(&mut **tx).await?;
        }
    }
    let chapters: BTreeMap<_, _> = arr(&p["chapters"])
        .map(|b| {
            let id = n(&b[0]);
            (
                i64::from(id),
                pb::Chapter {
                    chapter_id: id,
                    rewarded_story_ids: arr(&b[1]).map(n).collect(),
                    ..Default::default()
                }
                .encode_to_vec(),
            )
        })
        .collect();
    if let Some(raw) = chapters.get(&10000) {
        evidence
            .chapters
            .push(pb::Chapter::decode(raw.as_slice()).map_err(|_| bad())?);
    }
    crate::story::personal_intro(tx, uid, &evidence).await?;
    if !chapters.is_empty() {
        let (ids, data): (Vec<_>, Vec<_>) = chapters.into_iter().unzip();
        sqlx::query("INSERT INTO of_native_journal_chapters SELECT $1,* FROM unnest($2::bigint[],$3::bytea[]) ON CONFLICT(uid,chapter) DO UPDATE SET payload=excluded.payload").bind(uid).bind(ids).bind(data).execute(&mut **tx).await?;
    }
    Ok(())
}
