use super::{id, table, Index};
use crate::{economy::payments::Trade, proto as pb};
use anyhow::{Context, Result};
use serde_json::Value;
use sqlx::{Postgres, Transaction};
use std::collections::HashMap;

pub(super) struct Stars {
    steps: Index,
    exchanges: HashMap<u32, Vec<(u32, i64)>>,
}

impl Stars {
    pub fn load(roles: &Value, globals: &Value, items: &Index) -> Result<Self> {
        let configs: HashMap<_, _> = globals["config"]["datas"].as_array().context("GlobalConfig.config")?
            .iter().filter_map(|row| Some((row["key"].as_str()?, &row["values"]))).collect();
        let mut exchanges = HashMap::new();
        for role in roles["character"]["datas"].as_array().context("Character.character")? {
            let Some(item) = items.get(&id(&role["item_i_d"])) else {continue};
            let key = format!("Character_FullStarQuality{}_Exchange", id(&item["quality"]));
            let Some(values) = configs.get(key.as_str()).and_then(|v| v.as_array()) else {continue};
            let mut rewards = Vec::new();
            for entry in values {
                let (item, quantity) = entry.as_str().and_then(|s| s.split_once(':')).context("invalid full-star exchange")?;
                rewards.push((item.parse()?, quantity.parse()?));
            }
            exchanges.insert(id(&role["i_d"]), rewards);
        }
        Ok(Self { steps: table(roles, "character_star")?, exchanges })
    }

    pub async fn advance(&self, tx: &mut Transaction<'_, Postgres>, uid: i64, actor: &mut pb::Character,
        reply: &mut pb::CharacterStarUpRsp) -> Result<Result<pb::PackNotice, i32>, sqlx::Error> {
        let cid = actor.character_id;
        let Some(steps) = self.steps.get(&cid).and_then(|v| v["star_info"].as_array()) else { return Ok(Err(12)) };
        let Some(last) = steps.iter().map(|row| id(&row["star"])).max() else { return Ok(Err(12)) };
        let improved = actor.star < last;
        let next = if improved { actor.star + 1 } else { last };
        let Some(step) = steps.iter().find(|r| id(&r["star"]) == next) else { return Ok(Err(12)) };
        let shard = id(&step["item_i_d"]);
        let cost = i64::from(id(&step["item_num"]));
        if shard == 0 || cost == 0 { return Ok(Err(12)) }
        let exchanges = self.exchanges.get(&cid);
        let mut keys = vec![i64::from(shard)];
        if next == last {
            keys.extend(exchanges.into_iter().flatten().map(|(item,_)| i64::from(*item)));
        }
        let mut trade = Trade::load(tx, uid, &keys).await?;
        if improved {
            if let Err(status) = trade.change(shard, -cost) { return Ok(Err(status)) }
            actor.star += 1;
        }
        if next == last {
            let remaining = trade.balance(shard);
            if remaining > 0 {
                let Some(exchanges) = exchanges.filter(|r| !r.is_empty()) else {return Ok(Err(12))};
                if let Err(status) = trade.change(shard, -remaining) {return Ok(Err(status))}
                for &(item, count) in exchanges {
                    let Some(amount) = count.checked_mul(remaining) else {return Ok(Err(1350))};
                    match trade.grant_many(item, amount, None) {
                        Ok(mut items) => { for item in &mut items { item.extra_quality=0; } reply.items.append(&mut items) },
                        Err(status) => return Ok(Err(status)),
                    }
                }
            } else if !improved { return Ok(Err(13)) }
        }
        reply.char_id = cid;
        reply.star = actor.star;
        Ok(Ok(trade.save(tx,uid).await?))
    }
}
