use super::{catalog, decode, invalid, seed, settle::Trade, Frames, Tx, OK};
mod names;
mod operations;
pub(crate) use operations::pet_request;
use crate::proto::{
    item_info::Item, ItemDetail, ItemInfo, ItemUseReq, ItemUseRsp, PetInstance, PetIntegrityData,
    PetWarehouseLimitNotice,
};
use prost::Message;
use rand::{rngs::OsRng, seq::SliceRandom, Rng};
use serde_json::Value;
use sqlx::{PgPool, Postgres};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::OnceLock,
};

struct Rules {
    capture:operations::CaptureRules,
    species: BTreeMap<u32, [u32; 6]>,
    natures: Vec<u32>,
    integrity: Vec<u32>,
    initial: u32,
    maximum: u32,
    factor: u32,
}
static RULES: OnceLock<Rules> = OnceLock::new();
fn rules() -> Result<&'static Rules, sqlx::Error> {
    RULES.get().ok_or_else(|| invalid("pet catalog not loaded"))
}
pub(super) fn load(dir: &Path, config: &Value) -> Result<(), sqlx::Error> {
    let pet: Value = serde_json::from_slice(&std::fs::read(dir.join("data/Pet.json"))?)
        .map_err(|_| invalid("invalid pet catalog"))?;
    let rows = |table: &str| {
        pet[table]["datas"]
            .as_array()
            .ok_or_else(|| invalid("missing pet data"))
    };
    let number = |v: &Value| {
        v.as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| invalid("invalid pet ID"))
    };
    let mut species = BTreeMap::new();
    for r in rows("pet")? {
        species.insert(
            number(&r["i_d"])?,
            ["hp", "pow", "str", "int", "dex", "luc"].map(|k| r[k].as_u64().unwrap_or(50) as u32),
        );
    }
    let ids = |table: &str| -> Result<Vec<u32>, sqlx::Error> {
        let ids = rows(table)?
            .iter()
            .map(|r| number(&r["i_d"]))
            .collect::<Result<Vec<_>, _>>()?;
        if ids.is_empty() {
            return Err(invalid("empty pet resource table"));
        }
        Ok(ids)
    };
    let conf = |key: &str| {
        config["config"]["datas"]
            .as_array()
            .and_then(|v| v.iter().find(|r| r["key"] == key))
            .and_then(|r| r["values"][0].as_str())
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|x| *x > 0)
            .ok_or_else(|| invalid("missing pet warehouse setting"))
    };
    RULES
        .set(Rules {
            capture:operations::CaptureRules::load(dir,&pet)?,
            species,
            natures: ids("nature")?,
            integrity: ids("completeness")?,
            initial: conf("PetBagOriginal")?,
            maximum: conf("PetBagMax")?,
            factor: conf("PetBagExpandRadix")?,
        })
        .map_err(|_| invalid("duplicate pet catalog"))
}
pub(super) fn species(id: u32) -> bool {
    RULES.get().is_some_and(|r| r.species.contains_key(&id))
}
pub(super) fn roll(id: u32, key: u32, quality: u32, now: i64) -> Result<ItemDetail, i32> {
    let r = rules().map_err(|_| 12)?;
    let stats = r.species.get(&id).ok_or(12)?;
    let mut rng = OsRng;
    let mut attrs = [0usize, 1, 2, 3, 4, 5];
    attrs.shuffle(&mut rng);
    let integrity = attrs[..rng.gen_range(2..=4)]
        .iter()
        .map(|&attr| PetIntegrityData {
            attr: attr as i32,
            value: rng.gen_range((stats[attr] / 10).max(1)..=(stats[attr] / 3).max(1)),
        })
        .collect();
    Ok(ItemDetail {
        extra_quality: quality,
        main_item: Some(ItemInfo {
            item_id: id,
            item_tag: 56,
            is_new: true,
            item: Some(Item::Pet(PetInstance {
                item_id: id,
                instance_id: key,
                level: 1,
                nature_id: *r.natures.choose(&mut rng).ok_or(12)?,
                integrity_id: *r.integrity.choose(&mut rng).ok_or(12)?,
                integrity,
                catch_scene_id: 1,
                catch_time: now,
                size: rng.gen_range(80..=150),
                weight: rng.gen_range(100000..=300000),
                ..Default::default()
            })),
            ..Default::default()
        }),
        ..Default::default()
    })
}
async fn limit<'e>(
    db: impl sqlx::Executor<'e, Database = Postgres>,
    uid: i64,
) -> Result<u32, sqlx::Error> {
    let r = rules()?;
    let value: Option<i64> =
        sqlx::query_scalar("SELECT capacity FROM of_native_econ_pet_limits WHERE uid=$1")
            .bind(uid)
            .fetch_optional(db)
            .await?;
    Ok(value
        .unwrap_or(0)
        .clamp(i64::from(r.initial), i64::from(r.maximum)) as u32)
}
pub(crate) async fn pet_capacity(db: &PgPool, uid: i64) -> Result<u32, sqlx::Error> {
    limit(db, uid).await
}
pub(super) async fn has_room(
    tx: &mut Tx<'_>,
    uid: i64,
    incoming: u64,
) -> Result<bool, sqlx::Error> {
    Ok(incoming <= free_slots(tx,uid).await?)
}
pub(super) async fn free_slots(tx:&mut Tx<'_>,uid:i64)->Result<u64,sqlx::Error>{
    let cap=u64::from(limit(&mut **tx,uid).await?);
    let shared: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM of_native_econ_roots WHERE uid=$1 AND version=$2)",
    )
    .bind(uid)
    .bind(seed::starter_version()?)
    .fetch_one(&mut **tx)
    .await?;
    let mut pets = BTreeSet::new();
    if shared {
        for d in seed::starter_instances().into_iter().flatten() {
            if let Some(Item::Pet(p)) = d.main_item.as_ref().and_then(|m| m.item.as_ref()) {
                pets.insert(i64::from(p.instance_id));
            }
        }
        let removed: Vec<i64> = sqlx::query_scalar(
            "SELECT item_key FROM of_native_econ_removed WHERE uid=$1 AND instance",
        )
        .bind(uid)
        .fetch_all(&mut **tx)
        .await?;
        for key in removed {
            pets.remove(&key);
        }
    }
    let rows: Vec<(i64, Vec<u8>)> = sqlx::query_as(
        "SELECT item_key,payload FROM of_native_econ_items WHERE uid=$1 AND instance",
    )
    .bind(uid)
    .fetch_all(&mut **tx)
    .await?;
    for (key, raw) in rows {
        if matches!(
            decode::<ItemDetail>(&raw)?.main_item.and_then(|i| i.item),
            Some(Item::Pet(_))
        ) {
            pets.insert(key);
        } else {
            pets.remove(&key);
        }
    }
    Ok(cap.saturating_sub(pets.len() as u64))
}
pub(super) async fn expand(
    tx: &mut Tx<'_>,
    uid: i64,
    q: ItemUseReq,
    packet: u32,
) -> Result<Frames, sqlx::Error> {
    let response = |status| {
        (
            1960,
            packet,
            ItemUseRsp {
                status,
                ..Default::default()
            }
            .encode_to_vec(),
        )
    };
    if q.choose_item_id != 0
        || q.num == 0
        || !catalog::get()?
            .items
            .get(&q.item_id)
            .is_some_and(|v| v.tag == 57)
    {
        return Ok(vec![response(3)]);
    }
    let r = rules()?;
    let cap = limit(&mut **tx, uid).await?;
    let Some(new) = q
        .num
        .checked_mul(r.factor)
        .and_then(|n| cap.checked_add(n))
        .filter(|n| *n <= r.maximum)
    else {
        return Ok(vec![response(1812)]);
    };
    let mut bag = Trade::load(tx, uid, &[i64::from(q.item_id)]).await?;
    if let Err(code) = bag.change(q.item_id, -i64::from(q.num)) {
        return Ok(vec![response(code)]);
    }
    sqlx::query("INSERT INTO of_native_econ_pet_limits VALUES($1,$2) ON CONFLICT(uid) DO UPDATE SET capacity=EXCLUDED.capacity").bind(uid).bind(i64::from(new)).execute(&mut **tx).await?;
    Ok(vec![
        (1400, 0, bag.save(tx, uid).await?.encode_to_vec()),
        (
            4538,
            0,
            PetWarehouseLimitNotice {
                status: OK,
                warehouse_limit: new,
            }
            .encode_to_vec(),
        ),
        response(OK),
    ])
}
