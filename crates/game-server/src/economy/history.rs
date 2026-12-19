use super::{catalog, decode, invalid, seed::record, Tx};
use crate::proto::{Character, ItemDetail};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

fn rows<'a>(seed: &'a Value, field: &str) -> Result<&'a [Value], sqlx::Error> {
    match seed.get(field) {
        None => Ok(&[]),
        Some(v) => v
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(|| invalid("invalid historical table")),
    }
}
fn id(v: &Value) -> Result<i64, sqlx::Error> {
    v.as_i64()
        .filter(|n| (1..=i64::from(u32::MAX)).contains(n))
        .ok_or_else(|| invalid("invalid historical identifier"))
}
#[derive(Default)]
struct Pool {
    count: i64,
    hard: i32,
    sr: i32,
    saved: Option<i32>,
    pick: Option<i64>,
}

pub(super) async fn import(tx: &mut Tx<'_>, uid: i64, seed: &Value) -> Result<(), sqlx::Error> {
    super::shop::gifts::import(tx, uid, seed).await?;
    super::wishes::history(tx,uid,seed).await?;
    super::treasure::import(tx,uid,seed).await?;
    super::life::import(tx,uid,seed).await?;
    if let Some(v)=seed.get("profile_appearance"){
        let (frame,pendant,background,badge):(Option<i64>,Option<i64>,Option<i64>,Option<i64>)=serde_json::from_value(v.clone()).map_err(|_|invalid("invalid legacy appearance"))?;
        let phone=seed["original_phone_case"].as_i64().or_else(||seed["original_phone_case"].as_str().and_then(|s|s.parse().ok()));
        sqlx::query("UPDATE of_native_players SET avatar_frame=$2,pendant=$3,wallpaper=$4,team_leader_badge=$5,phone_case=$6 WHERE uid=$1").bind(uid).bind(frame).bind(pendant).bind(background).bind(badge).bind(phone).execute(&mut **tx).await?;
    }
    if let Some(effects)=seed.get("consumables"){
        let rows:Vec<(i32,u32,i64)>=serde_json::from_value(effects.clone()).map_err(|_|invalid("invalid consumable history"))?;
        for (system,id,ends) in rows{sqlx::query("INSERT INTO of_native_consumable_effects VALUES($1,$2,$3,$4)").bind(uid).bind(system).bind(i64::from(id)).bind(ends).execute(&mut **tx).await?;}
        sqlx::query("UPDATE of_native_players SET consumables_imported=true WHERE uid=$1").bind(uid).execute(&mut **tx).await?;
    }
    if let Some(v)=seed.get("pet_capacity").filter(|v|!v.is_null()){
        let capacity=v.as_i64().ok_or_else(||invalid("invalid pet warehouse capacity"))?;
        sqlx::query("INSERT INTO of_native_econ_pet_limits VALUES($1,$2)").bind(uid).bind(capacity).execute(&mut **tx).await?;
    }
    if let Some(v) = seed.get("starter_rod_wear").filter(|v| !v.is_null()) {
        let wear = v.as_i64().ok_or_else(|| invalid("invalid starter fishing rod wear"))?;
        if wear > 0 {
            sqlx::query("INSERT INTO of_native_econ_tool_wear VALUES($1,$2)")
                .bind(uid).bind(wear).execute(&mut **tx).await?;
        }
    }
    let mut chars = Vec::new();
    let mut payloads = Vec::new();
    for row in rows(seed, "characters")? {
        let (key, bytes) = record(row)?;
        let character: Character = decode(&bytes)?;
        if character.character_id != key {
            return Err(invalid("native character key mismatch"));
        }
        chars.push(i64::from(key));
        payloads.push(bytes);
    }
    sqlx::query(
        "INSERT INTO of_native_econ_characters SELECT $1,* FROM unnest($2::bigint[],$3::bytea[])",
    )
    .bind(uid)
    .bind(chars)
    .bind(payloads)
    .execute(&mut **tx)
    .await?;
    let mut owned = BTreeSet::new();
    for key in rows(seed, "got_ids")? {
        owned.insert(id(key)?);
    }
    let mut high = match seed.get("instance_high") {
        None | Some(Value::Null) => 0,
        Some(v) => v
            .as_i64()
            .filter(|n| (0..=i64::from(u32::MAX)).contains(n))
            .ok_or_else(|| invalid("invalid instance watermark"))?,
    };
    for name in ["instances", "items"] {
        for row in rows(seed, name)? {
            let (key, bytes) = record(row)?;
            if name == "instances"
                && !matches!(
                    key,
                    1001001 | 1002001 | 1003001 | 1004001 | 1005001 | 1006001
                )
            {
                high = high.max(i64::from(key));
            }
            if let Some(id) = super::seed::positive(&decode::<ItemDetail>(&bytes)?) {
                owned.insert(i64::from(id));
            }
        }
    }
    for row in rows(seed, "fashion_wishes")? {
        let (group, item) = (id(&row[0])?, id(&row[1])?);
        let misses = row[2]
            .as_i64()
            .filter(|v| (0..=100).contains(v))
            .ok_or_else(|| invalid("invalid imported fashion boost"))?;
        if !matches!(group, 40002..=40004) {
            return Err(invalid("invalid imported fashion group"));
        }
        sqlx::query("INSERT INTO of_native_econ_fashion_wishes VALUES($1,$2,$3,$4)")
            .bind(uid)
            .bind(group)
            .bind(item)
            .bind(misses as i32)
            .execute(&mut **tx)
            .await?;
    }
    sqlx::query("INSERT INTO of_native_econ_instance_watermark VALUES($1,$2)")
        .bind(uid)
        .bind(high)
        .execute(&mut **tx)
        .await?;
    let mut pools: BTreeMap<i64, Pool> = BTreeMap::new();
    for row in rows(seed, "shop_counts")? {
        let product = row[0]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| invalid("missing native shop counter key"))?;
        let count = row[1]
            .as_i64()
            .or_else(|| row[1].as_str().and_then(|s| s.parse().ok()))
            .filter(|v| (0..=i64::from(u32::MAX)).contains(v))
            .ok_or_else(|| invalid("invalid prior purchase count"))?;
        sqlx::query("INSERT INTO of_native_econ_shop_counts VALUES($1,$2,$3)")
            .bind(uid)
            .bind(product)
            .bind(count)
            .execute(&mut **tx)
            .await?;
    }
    let mut ordered = BTreeMap::new();
    for row in rows(seed, "gacha_records")? {
        let record_id = row[0]
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or_else(|| invalid("invalid draw history key"))?;
        if row.as_array().map(Vec::len) != Some(7) || ordered.insert(record_id, row).is_some() {
            return Err(invalid("duplicate or malformed historical draw"));
        }
    }
    let mut logs = Vec::new();
    for (key, row) in ordered {
        let (pool, item) = (id(&row[1])?, id(&row[2])?);
        let at = row[3]
            .as_i64()
            .ok_or_else(|| invalid("invalid draw time"))?;
        let origin = match &row[4] {
            Value::Null => None,
            Value::String(s) => Some(s.as_str()),
            _ => return Err(invalid("invalid historical draw origin")),
        };
        let fresh = match &row[5] {
            Value::Null => None,
            Value::Bool(v) => Some(*v),
            v if v.as_i64() == Some(0) || v.as_i64() == Some(1) => Some(v.as_i64() == Some(1)),
            _ => return Err(invalid("invalid historical acquisition flag")),
        };
        let extras = match &row[6] {
            Value::String(s) => {
                serde_json::from_str(s).map_err(|_| invalid("invalid historical grant JSON"))?
            }
            v => v.clone(),
        };
        if origin.is_some() != fresh.is_some() || origin.is_some() == extras.is_null() {
            return Err(invalid("incomplete historical grant metadata"));
        }
        let state = pools.entry(pool).or_default();
        state.count += 1;
        if pool == 2000 {
            let p = catalog::get()?.items.get(&(item as u32));
            let quality = p.filter(|p| p.tag == 7).map_or(0, |p| p.quality);
            state.hard = if quality >= 4 {
                0
            } else {
                state.hard.saturating_add(1)
            };
            state.sr = if quality >= 3 {
                0
            } else {
                state.sr.saturating_add(1)
            };
        }
        owned.insert(item);
        logs.push(json!({"pool":pool,"seq":state.count,"item":item,"at":at,"source_record_id":key,"source_origin":origin,"source_is_new":fresh,"source_extras":extras}));
    }
    for chunk in logs.chunks(2048) {
        sqlx::query("INSERT INTO of_native_econ_recruit_log(uid,pool,seq,item,at,source_record_id,source_origin,source_is_new,source_extras)
            SELECT $1,r.* FROM jsonb_to_recordset($2::jsonb) AS r(pool bigint,seq bigint,item bigint,at bigint,source_record_id bigint,source_origin text,source_is_new boolean,source_extras jsonb)")
            .bind(uid).bind(serde_json::to_string(chunk).map_err(|_|invalid("historical draw encoding error"))?).execute(&mut **tx).await?;
    }
    for row in rows(seed, "gacha_guarantees")? {
        let pool = pools.entry(id(&row[0])?).or_default();
        let value = row[1]
            .as_i64()
            .and_then(|v| i32::try_from(v).ok())
            .filter(|v| *v >= 0 && *v < i32::MAX)
            .ok_or_else(|| invalid("invalid pity count"))?;
        if pool.saved.replace(value).is_some() {
            return Err(invalid("duplicate pity count"));
        }
    }
    for row in rows(seed, "gacha_choices")? {
        let banner = id(&row[0])?;
        let selected = id(&row[1])?;
        if !matches!(banner, 9000 | 9001) {
            return Err(invalid("unexpected historical choice banner"));
        }
        sqlx::query("INSERT INTO of_native_econ_choices VALUES($1,$2,$3)")
            .bind(uid)
            .bind(banner)
            .bind(selected)
            .execute(&mut **tx)
            .await?;
    }
    for row in rows(seed, "gacha_picks")? {
        let pool = pools.entry(id(&row[0])?).or_default();
        if pool.pick.replace(id(&row[1])?).is_some() {
            return Err(invalid("duplicate selected reward"));
        }
    }
    for (key, p) in pools {
        sqlx::query("INSERT INTO of_native_econ_recruit(uid,pool,pulls,misses,sr_misses,picked,picked_item) VALUES($1,$2,$3,$4,$5,$6,$7)")
            .bind(uid).bind(key).bind(p.count).bind(p.saved.unwrap_or(p.hard)).bind(p.sr).bind(p.pick.is_some()).bind(p.pick).execute(&mut **tx).await?;
    }
    sqlx::query("INSERT INTO of_native_econ_owned SELECT $1,unnest($2::bigint[])")
        .bind(uid)
        .bind(owned.into_iter().collect::<Vec<_>>())
        .execute(&mut **tx)
        .await?;
    Ok(())
}
