//! A single optional explorer. Tables are extended in memory at server startup;
//! the stock roster, stock data files, banners and save templates stay intact.
use super::{invalid, recruit, Frames, Tx, OK};
use crate::profile::roster::{EXPLORER, EXPLORER_FALLBACK as FEI};
use crate::proto::{PackNotice, UseRedemptionCodeRsp};
use prost::Message;
use serde_json::Value;
use sqlx::Acquire;

pub(super) const SHARD: u32 = 31199;
pub(super) const MEDAL: u32 = 51199;
const CLAIM: &str = "MILLTINA101099";

pub(crate) fn is_claim(input: &str) -> bool {
    input.len() <= 128 && input.trim().eq_ignore_ascii_case(CLAIM)
}

pub(super) fn refuse(packet: u32, status: i32) -> Frames {
    let reply = UseRedemptionCodeRsp {
        status,
        ..Default::default()
    };
    vec![(2152, packet, reply.encode_to_vec())]
}

/// Called only after validating the game ticket + catalogue and locking the
/// player's current epoch. The new actor row is the durable one-time receipt.
pub(super) async fn claim(tx: &mut Tx<'_>, uid: i64, packet: u32) -> Result<Frames, sqlx::Error> {
    // Imported characters can also live in the original snapshot only.
    if super::gear::saved_actor(tx, uid, EXPLORER).await?.is_some() {
        return Ok(refuse(packet, 891));
    }
    let mut grant = tx.begin().await?;
    let (mut rewards, mut items) = match recruit::claim_explorer(&mut grant, uid).await? {
        Ok(delivery) => delivery,
        Err(status) => {
            grant.rollback().await?;
            return Ok(refuse(packet, status));
        }
    };
    // No draw pool carries this explorer. Award the five step costs once
    // and let the player choose when to advance. Commit both grants together.
    let mut bag = super::settle::Trade::load(&mut grant, uid, &[i64::from(SHARD)]).await?;
    match bag.change(SHARD, 16) {
        Ok(item) => rewards.push(item),
        Err(status) => {
            grant.rollback().await?;
            return Ok(refuse(packet, status));
        }
    }
    items.extend(bag.save(&mut grant, uid).await?.items);
    let pack = PackNotice {
        status: OK,
        items,
        ..Default::default()
    };
    let ack = UseRedemptionCodeRsp {
        status: OK,
        code: CLAIM.into(),
        rewards,
    };
    grant.commit().await?;
    Ok(vec![
        (1400, 0, pack.encode_to_vec()),
        (2152, packet, ack.encode_to_vec()),
    ])
}

fn append<'a>(
    table: &'a mut Value,
    name: &str,
    source: u32,
    target: u32,
    ids: &[&str],
) -> Result<&'a mut Value, sqlx::Error> {
    let rows = table[name]["datas"]
        .as_array_mut()
        .ok_or_else(|| invalid("missing explorer table"))?;
    let mut matches = rows.iter().filter(|row| row["i_d"] == source);
    let mut row = matches
        .next()
        .ok_or_else(|| invalid("missing explorer template"))?
        .clone();
    if matches.next().is_some() || rows.iter().any(|row| row["i_d"] == target) {
        return Err(invalid("explorer catalogue ID collision"));
    }
    row["i_d"] = target.into();
    for &key in ids {
        if row[key] != source {
            return Err(invalid("unexpected explorer reference"));
        }
        row[key] = target.into();
    }
    rows.push(row);
    Ok(rows.last_mut().expect("appended row"))
}

pub(crate) fn items(mut table: Value) -> Result<Value, sqlx::Error> {
    append(
        &mut table,
        "item",
        FEI,
        EXPLORER,
        &["text_i_d", "icon_i_d", "relate_i_d"],
    )?;
    append(&mut table, "item", 31101, SHARD, &["text_i_d", "icon_i_d"])?;
    append(&mut table, "item", 51101, MEDAL, &["text_i_d", "icon_i_d"])?;
    Ok(table)
}

pub(crate) fn achievements(mut table: Value) -> Result<Value, sqlx::Error> {
    for index in 0..8 {
        let goal = append(
            &mut table,
            "achieve",
            41010010 + index,
            41010990 + index,
            &["unlock_condition_content_i_d"],
        )?;
        if goal["param"]
            .as_array()
            .is_none_or(|p| p.len() != 1 || p[0] != FEI)
        {
            return Err(invalid("unexpected character achievement"));
        }
        goal["param"][0] = EXPLORER.into();
    }
    Ok(table)
}

pub(crate) fn characters(mut table: Value) -> Result<Value, sqlx::Error> {
    let actor = append(
        &mut table,
        "character",
        FEI,
        EXPLORER,
        &[
            "item_i_d",
            "growth_model_i_d",
            "rule_i_d",
            "star_effect_i_d",
            "character_achieve_i_d",
            "achieve_reward_i_d",
            "name_i_d",
            "character_icon",
            "practice_i_d",
        ],
    )?;
    actor["repeat_item_i_d"] = SHARD.into();
    for section in ["growth_model", "level_rule"] {
        append(&mut table, section, FEI, EXPLORER, &[])?;
    }
    let stars = append(&mut table, "character_star", FEI, EXPLORER, &[])?;
    for star in stars["star_info"]
        .as_array_mut()
        .ok_or_else(|| invalid("missing explorer stars"))?
    {
        if star["item_i_d"] == 31101 {
            star["item_i_d"] = SHARD.into();
        }
    }
    // The authoritative medal rows are read from permanent::world, not from
    // the two client-only sections of Character.json.
    Ok(table)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explorer_additions_never_replace_existing_templates() {
        let mut data = serde_json::json!({"item":{"datas":[{"i_d":101001,"text_i_d":101001}]}});
        let original = data["item"]["datas"][0].clone();
        assert!(append(&mut data, "item", FEI, EXPLORER, &["bad"]).is_err());
        append(&mut data, "item", FEI, EXPLORER, &["text_i_d"]).unwrap();
        assert!(append(&mut data, "item", FEI, EXPLORER, &[]).is_err());
        assert_eq!(data["item"]["datas"][0], original);
        assert_eq!(data["item"]["datas"][1]["text_i_d"], EXPLORER);
        assert!(is_claim(" milltina101099 "));
        assert!(!is_claim("milltina1010990"));
    }
}
