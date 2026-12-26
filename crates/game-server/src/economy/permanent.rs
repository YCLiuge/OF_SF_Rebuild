//! One-time national warehouse redemption. All durable state and its receipt share the caller's transaction.
mod medals;
pub(crate) use medals::home_display_unlocked;
mod moons;
mod world;
pub(crate) use moons::{field_request, moon_refresh_notice, moon_scene_has_collectibles};
mod full;
mod repair;
pub(crate) use repair::restore_owned;
mod import;
mod actors;
pub(super) use actors::load as load_actors;
use super::{catalog, invalid, settle::Trade, Frames, Tx};
use crate::proto::{self as pb, item_info::Item};
pub(crate) use full::{functions, try_full};
pub(crate) use import::import as import_field;
use prost::Message;
use serde::Deserialize;
use sqlx::Acquire;
use std::{collections::BTreeSet, sync::LazyLock};

#[derive(Deserialize)]
struct Warehouse {
    ids: Vec<u32>,
    collection: BTreeSet<u32>,
    characters: Vec<u32>,
    pets: BTreeSet<u32>,
}
static STOCK: LazyLock<Warehouse> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../content/all-items.json"))
        .expect("national warehouse catalogue")
});
pub(super) async fn roster(
    tx: &mut Tx<'_>,
    uid: i64,
) -> Result<Result<Vec<pb::ItemDetail>, i32>, sqlx::Error> {
    let fresh: bool =
        sqlx::query_scalar("SELECT main_snapshot IS NULL FROM of_native_players WHERE uid=$1")
            .bind(uid)
            .fetch_one(&mut **tx)
            .await?;
    let owned = super::gear::roster(tx, uid, fresh).await?;
    let mut changed = vec![];
    for &id in &STOCK.characters {
        if !owned.contains_key(&id) {
            match super::recruit::gift_characters(tx, uid, id, 1, false).await? {
                Ok((_, pack)) => changed.extend(pack),
                Err(s) => return Ok(Err(s)),
            }
        }
    }
    Ok(Ok(changed))
}
pub(super) fn packs(frames: &mut Frames, items: &[pb::ItemDetail]) -> Result<(), sqlx::Error> {
    for group in items.chunks(256) {
        let p = pb::PackNotice {
            status: 1,
            items: group.to_vec(),
            ..Default::default()
        };
        if p.encoded_len() > crate::wire::MAX_BODY {
            return Err(invalid("full warehouse notice exceeds maximum frame"));
        }
        frames.push((1400, 0, p.encode_to_vec()));
    }
    Ok(())
}
async fn mail(
    tx: &mut Tx<'_>,
    uid: i64,
    frames: &mut Frames,
    title: &str,
    body: &str,
    items: Vec<pb::BaseItem>,
) -> Result<(), sqlx::Error> {
    let m = super::letter(tx, uid, "区服公告", title.to_string(), body, items, false).await?;
    frames.push((
        1128,
        0,
        pb::ReceiveMailNotice {
            status: 1,
            mail: Some(m),
            ..Default::default()
        }
        .encode_to_vec(),
    ));
    Ok(())
}
fn warehouse_ids() -> impl Iterator<Item = u32> {
    STOCK.ids.iter().copied().filter(|id| !super::poster_compat::blocked(*id))
}
async fn warehouse(tx: &mut Tx<'_>, uid: i64) -> Result<Result<Frames, i32>, sqlx::Error> {
    let mut changed = match roster(tx, uid).await? {
        Ok(p) => p,
        Err(s) => return Ok(Err(s)),
    };
    let mut slots = super::pets::free_slots(tx, uid).await?;
    let stamp: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch FROM transaction_timestamp()))::bigint")
            .fetch_one(&mut **tx)
            .await?;
    let cfg = catalog::get()?;
    let mut overflow = vec![];
    let required = actors::requirements(tx, uid).await?;
    let keys: Vec<_> = warehouse_ids().chain(required.keys().copied()).map(i64::from).collect();
    let mut bag = Trade::load(tx, uid, &keys).await?;
    if let Err(status) = actors::ensure_tokens(&mut bag, &required) {
        return Ok(Err(status));
    }
    for id in warehouse_ids() {
        if required.contains_key(&id) {
            continue;
        }
        let t = cfg
            .items
            .get(&id)
            .ok_or_else(|| invalid("warehouse template missing"))?;
        if STOCK.pets.contains(&id) {
            if slots == 0 {
                overflow.push(pb::BaseItem {
                    item_id: id,
                    num: 1,
                });
                continue;
            }
            if let Err(s) = bag.grant_pet(id, stamp) {
                return Ok(Err(s));
            }
            slots -= 1;
            continue;
        }
        let current = bag
            .current(id)
            .and_then(|d| d.main_item.as_ref())
            .and_then(|i| i.item.as_ref());
        if matches!(
            (t.tag, current),
            (17, Some(Item::Inscription(_))) | (21, Some(Item::Outfit(_)))
        ) {
            continue;
        }
        if matches!(t.tag, 17 | 21) && current.is_some() {
            bag.repair_collection_type(id);
        }
        let balance = bag.balance(id);
        if balance >= i64::from(u32::MAX) || balance > 0 && STOCK.collection.contains(&id) {
            continue;
        }
        if let Err(s) = bag.grant(id, None) {
            return Ok(Err(s));
        }
    }
    changed.extend(bag.save(tx, uid).await?.items);
    let mut frames = vec![];
    packs(&mut frames, &changed)?;
    if !overflow.is_empty() {
        mail(
            tx,
            uid,
            &mut frames,
            "全物品兑换 · 宠物",
            "这些宠物已为你保留，腾出仓库空间后可领取。",
            overflow,
        )
        .await?;
    }
    mail(
        tx,
        uid,
        &mut frames,
        "全物品兑换完成",
        "物品已发到当前角色。宠物仓空间不足时，剩余宠物会寄到邮箱。",
        vec![],
    )
    .await?;
    Ok(Ok(frames))
}

async fn promotion_topup(tx: &mut Tx<'_>, uid: i64) -> Result<Result<Frames, i32>, sqlx::Error> {
    let required = actors::requirements(tx, uid).await?;
    let keys = required.keys().map(|id| i64::from(*id)).collect::<Vec<_>>();
    let mut bag = Trade::load(tx, uid, &keys).await?;
    if let Err(status) = actors::ensure_tokens(&mut bag, &required) {
        return Ok(Err(status));
    }
    let mut frames = vec![];
    packs(&mut frames, &bag.save(tx, uid).await?.items)?;
    mail(tx, uid, &mut frames, "晋升凭证补发完成", "已按当前探索员的晋升进度补足凭证。", vec![]).await?;
    Ok(Ok(frames))
}
pub(crate) async fn redeem(
    tx: &mut Tx<'_>,
    uid: i64,
    raw: &str,
    packet: u32,
) -> Result<Option<Frames>, sqlx::Error> {
    let key = raw.trim().to_ascii_uppercase();
    if !matches!(key.as_str(), "OFALLITEMS" | "OFMAXROSTER") {
        return Ok(None);
    }
    let mut save = tx.begin().await?;
    let inserted =
        sqlx::query("INSERT INTO of_native_permanent_codes VALUES($1,$2) ON CONFLICT DO NOTHING")
            .bind(uid)
            .bind(&key)
            .execute(&mut *save)
            .await?
            .rows_affected();
    let result = if key == "OFALLITEMS" {
        let topup = sqlx::query("INSERT INTO of_native_permanent_codes VALUES($1,'OFALLITEMS-PROMOTION') ON CONFLICT DO NOTHING")
            .bind(uid).execute(&mut *save).await?.rows_affected();
        if inserted > 0 {
            warehouse(&mut save, uid).await?
        } else if topup > 0 {
            promotion_topup(&mut save, uid).await?
        } else {
            Err(891)
        }
    } else if inserted == 0 {
        Err(891)
    } else {
        actors::max_roster(&mut save, uid).await?
    };
    let (code, mut frames) = match result {
        Ok(f) => {
            save.commit().await?;
            (1, f)
        }
        Err(s) => {
            save.rollback().await?;
            (s, vec![])
        }
    };
    frames.push((
        2152,
        packet,
        pb::UseRedemptionCodeRsp {
            status: code,
            code: if code == 1 { raw.into() } else { String::new() },
            ..Default::default()
        }
        .encode_to_vec(),
    ));
    Ok(Some(frames))
}
