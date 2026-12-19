use super::*;
use std::{collections::BTreeMap, path::Path, sync::OnceLock};

struct Progression {
    level: u32,
    stars: Vec<Star>,
}

#[derive(Deserialize)]
struct Star {
    star: u32,
    #[serde(rename = "item_i_d")]
    item: u32,
    item_num: i64,
}

static RULES: OnceLock<BTreeMap<u32, Progression>> = OnceLock::new();

pub(crate) fn load(resources: &Path) -> Result<(), sqlx::Error> {
    let config: serde_json::Value = serde_json::from_slice(&std::fs::read(resources.join("data/Character.json"))?)
        .map_err(|_| invalid("invalid character promotion catalogue"))?;
    let table = |name: &str, key: u32| {
        config[name]["datas"].as_array().and_then(|rows| rows.iter().find(|r| r["i_d"].as_u64() == Some(u64::from(key))))
            .ok_or_else(|| invalid("missing character progression rule"))
    };
    let mut rules = BTreeMap::new();
    for &id in &STOCK.characters {
        let role = table("character", id)?;
        let rule = role["rule_i_d"].as_u64().and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| invalid("invalid character level rule"))?;
        let level = table("level_rule", rule)?["level_rule_info"].as_array().into_iter().flatten()
            .filter_map(|step| step["top_max_level"].as_u64().and_then(|v| u32::try_from(v).ok()))
            .max().filter(|n| *n > 0).ok_or_else(|| invalid("missing character cap"))?;
        let mut stars: Vec<Star> = serde_json::from_value(table("character_star", id)?["star_info"].clone())
            .map_err(|_| invalid("invalid character promotion costs"))?;
        stars.sort_unstable_by_key(|step| step.star);
        if stars.is_empty() || stars.iter().enumerate().any(|(i, step)| step.star as usize != i + 1 || step.item == 0 || step.item_num <= 0) {
            return Err(invalid("invalid character promotion ladder"));
        }
        rules.insert(id, Progression { level, stars });
    }
    RULES.set(rules).map_err(|_| invalid("character progression already loaded"))
}

async fn current(tx: &mut Tx<'_>, uid: i64) -> Result<BTreeMap<u32, pb::Character>, sqlx::Error> {
    let fresh = sqlx::query_scalar("SELECT main_snapshot IS NULL FROM of_native_players WHERE uid=$1")
        .bind(uid).fetch_one(&mut **tx).await?;
    super::super::gear::roster(tx, uid, fresh).await
}

pub(super) async fn requirements(tx: &mut Tx<'_>, uid: i64) -> Result<BTreeMap<u32, i64>, sqlx::Error> {
    let roster = current(tx, uid).await?;
    let mut result = BTreeMap::new();
    let rules = RULES.get().ok_or_else(|| invalid("character progression not loaded"))?;
    for (id, rule) in rules {
        let Some(actor) = roster.get(id) else { continue };
        for star in rule.stars.iter().filter(|step| step.star > actor.star) {
            *result.entry(star.item).or_default() += star.item_num;
        }
    }
    Ok(result)
}

pub(super) fn ensure_tokens(bag: &mut Trade, requirements: &BTreeMap<u32, i64>) -> Result<(), i32> {
    for (&item, &quantity) in requirements {
        let missing = quantity - bag.balance(item);
        if missing > 0 {
            bag.change(item, missing)?;
        }
    }
    Ok(())
}

pub(super) async fn max_roster(tx: &mut Tx<'_>, uid: i64) -> Result<Result<Frames, i32>, sqlx::Error> {
    let mut changed = match roster(tx, uid).await? {
        Ok(changed) => changed,
        Err(status) => return Ok(Err(status)),
    };
    let rules = RULES.get().ok_or_else(|| invalid("character progression not loaded"))?;
    let mut roster = current(tx, uid).await?;
    let mut actors = BTreeMap::new();
    for (&id, rule) in rules {
        let mut actor = roster.remove(&id).ok_or_else(|| invalid("unavailable supported character"))?;
        actor.level = rule.level;
        actor.max_level = rule.level;
        actor.exp = 0;
        actor.star = rule.stars.len() as u32;
        sqlx::query("INSERT INTO of_native_econ_characters(uid,character_id,payload) VALUES($1,$2,$3) \
                     ON CONFLICT(uid,character_id) DO UPDATE SET payload=EXCLUDED.payload")
            .bind(uid).bind(i64::from(id)).bind(actor.encode_to_vec()).execute(&mut **tx).await?;
        actors.insert(id, actor);
    }
    for item in &mut changed {
        if let Some(info) = item.main_item.as_mut() {
            if matches!(info.item, Some(Item::Character(_))) {
                if let Some(actor) = actors.remove(&info.item_id) {
                    info.item = Some(Item::Character(actor));
                }
            }
        }
    }
    changed.extend(actors.into_iter().map(|(id, actor)| pb::ItemDetail {
        main_item: Some(pb::ItemInfo { item_id: id, item_tag: 7, item: Some(Item::Character(actor)), ..Default::default() }),
        ..Default::default()
    }));
    let mut frames = vec![];
    packs(&mut frames, &changed)?;
    mail(tx, uid, &mut frames, "全探索员培养完成", "已补齐本服支持的探索员，并提升至各自的等级与晋升上限。重新登录可刷新阵容页面。", vec![]).await?;
    Ok(Ok(frames))
}
