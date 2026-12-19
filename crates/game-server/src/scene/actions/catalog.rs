use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::OnceLock,
};

#[derive(Clone, Copy)]
pub(super) struct Pair {
    pub lead: u32,
    pub guest: u32,
    pub need: u32,
    pub intimacy: i64,
}
pub(super) struct Rules {
    pub emojis: BTreeSet<u32>,
    pub menus: BTreeSet<u32>,
    pub clips: BTreeSet<u32>,
    pub fireworks: BTreeSet<u32>,
    pub pairs: BTreeMap<u32, Pair>,
    pub menus_study: BTreeMap<u32, (u32, u32)>,
    pub study: BTreeMap<u32, Vec<u32>>,
    pub manuals: BTreeMap<u32, u32>,
    pub instruments: BTreeSet<u32>,
    pub notes: BTreeSet<u32>,
    pub fires: BTreeMap<u32, (u32, i64, i64)>,
    pub die: (u32, i64),
    pub fire_distance: f64,
    pub clap_distance: f64,
    pub clap_dot: f64,
    pub dice_distance: f64,
    pub pair_distance: f64,
    pub teaching_distance: f64,
    pub pair_seconds: i64,
    pub teaching_seconds: i64,
}
static RULES: OnceLock<Rules> = OnceLock::new();
pub(super) fn rules() -> &'static Rules {
    RULES.get().expect("plaza catalogs loaded")
}
fn n(v: &Value) -> u32 {
    v.as_u64().unwrap_or(0) as u32
}
fn rows<'a>(v: &'a Value, section: &str) -> Result<&'a Vec<Value>> {
    v[section]["datas"]
        .as_array()
        .with_context(|| format!("missing {section} table"))
}
pub(crate) fn load(root: &Path) -> Result<()> {
    if RULES.get().is_some() {
        return Ok(());
    }
    let read = |name: &str| -> Result<Value> {
        Ok(serde_json::from_slice(&std::fs::read(
            root.join("data").join(format!("{name}.json")),
        )?)?)
    };
    let globals = read("GlobalConfig")?;
    let vars: BTreeMap<_, _> = rows(&globals, "config")?
        .iter()
        .filter_map(|s| Some((s["key"].as_str()?, &s["values"])))
        .collect();
    let number = |key: &str| -> Result<i64> {
        Ok(vars
            .get(key)
            .and_then(|v| v[0].as_str())
            .with_context(|| format!("missing {key}"))?
            .parse()?)
    };
    let dist = |key: &str| -> Result<f64> { Ok((100. * number(key)? as f64).powi(2)) };
    let mut durations = BTreeMap::new();
    for row in vars["BonfireTime"].as_array().context("campfire times")? {
        let (i, t) = row
            .as_str()
            .and_then(|s| s.split_once(':'))
            .context("campfire duration row")?;
        durations.insert(i.parse::<u32>()?, t.parse::<i64>()?);
    }
    let act = read("Action")?;
    let clips: BTreeSet<_> = rows(&act, "action_info")?
        .iter()
        .filter(|r| r["anim_prefab"].as_str().is_some_and(|s| !s.is_empty()))
        .map(|r| n(&r["i_d"]))
        .collect();
    let fire_clips:BTreeSet<_>=rows(&act,"action_info")?.iter()
        .filter(|r| r["anim_prefab"].as_str().is_some_and(|path| path.contains("烟花") || path.to_ascii_lowercase().contains("firework")))
        .map(|r|n(&r["i_d"])).collect();
    let mut fireworks=fire_clips.clone();
    let expr = read("Expression")?;
    let details: BTreeMap<_, _> = rows(&expr, "multiplayer_expression")?
        .iter()
        .map(|r| (n(&r["i_d"]), r))
        .collect();
    let mut menus = BTreeSet::new();
    let mut study = BTreeMap::<_, Vec<_>>::new();
    let mut menus_study = BTreeMap::new();
    let mut pairs = BTreeMap::new();
    let mut fires = BTreeMap::new();
    let mut die = None;
    for menu in rows(&expr, "expression")? {
        let id = n(&menu["i_d"]);
        for group in menu["expression_group_info"]
            .as_array()
            .context("expression variants")?
        {
            let clip = n(&group["action_i_d"]);
            let cost = (
                n(&group["need_item_i_d"]),
                i64::from(n(&group["need_item_count"])),
            );
            if fire_clips.contains(&clip) {
                fireworks.insert(id);
            }
            if clips.contains(&clip) {
                menus.insert(id);
            }
            if group["is_study"].as_bool() == Some(true) {
                let cond = n(&group["achieve_condition_i_d"]);
                study.entry(clip).or_default().push(cond);
                menus_study.insert(id, (clip, cond));
            }
            if let Some(m) = details.get(&n(&group["multiplayer_i_d"])) {
                pairs.insert(
                    clip,
                    Pair {
                        lead: n(&m["starter_play_action_i_d"]),
                        guest: n(&m["requester_play_action_i_d"]),
                        need: n(&m["player_number"]).saturating_sub(1),
                        intimacy: m["intimacy_limit"].as_i64().unwrap_or(-1),
                    },
                );
            }
            if let Some(t) = durations.get(&clip) {
                fires.insert(clip, (cost.0, cost.1, *t));
            }
            if id == 1020 && die.is_none() {
                die = Some(cost);
            }
        }
    }
    let ach = read("Achieve")?;
    let manuals = rows(&ach, "achieve")?
        .iter()
        .filter_map(|r| {
            let id = n(&r["i_d"]);
            study
                .values()
                .any(|v| v.contains(&id))
                .then(|| (id, n(&r["param"][0])))
        })
        .collect();
    let chat = read("Chat")?;
    let expressions = rows(&chat, "chat_emotion")?;
    let emojis = expressions
        .iter()
        .filter(|r| n(&r["icon_i_d"]) != 0 || n(&r["icon_sketch_i_d"]) != 0)
        .map(|r| n(&r["i_d"]))
        .filter(|&id| crate::scene::emotes::missing_sprite(id).is_none())
        .collect();
    let music = read("PlazaMusic")?;
    ensure!(fires.len() == durations.len(), "unmapped campfire model");
    crate::scene::emotes::load(expressions, rows(&ach, "achieve")?);
    let _ = RULES.set(Rules {
        emojis,
        menus,
        clips,
        fireworks,
        pairs,
        study,
        menus_study,
        manuals,
        fires,
        die: die.context("national dice material")?,
        notes: serde_json::from_value(music["notes"].clone())?,
        instruments: serde_json::from_value(music["instruments"].clone())?,
        fire_distance: dist("CampsiteDetectionRadius")?,
        clap_distance: dist("ClapDetectionRadius")?,
        clap_dot: number("ClapDotProduct")? as f64 / 10.,
        dice_distance: dist("DiceDetectionRadius")?,
        pair_distance: dist("MultiplayerExpressionRange")?,
        teaching_distance: dist("ExpressionLearningDistance")?,
        pair_seconds: number("MultiplayerExpressionTimeout")?,
        teaching_seconds: number("ExpressionLearningTimer")?,
    });
    Ok(())
}
