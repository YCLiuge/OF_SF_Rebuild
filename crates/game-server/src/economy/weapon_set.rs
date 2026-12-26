//! One new native instance for each released, playable combat weapon template.
//! The manager can read the same ordered IDs without loading the realm catalogs.
use super::{catalog, equipment, permanent, settle::Trade, shop, Frames, ItemDetail, Tx};
use crate::wire::MAX_BODY;
use prost::Message;
use sqlx::Acquire;

// Reviewed against ReleasedEquipment, Item and Weapon. Different qualities
// keep distinct IDs. The resource test also excludes the empty 1302108 model.
const IDS: &[u32] = &include!("weapon_set/ids.json");

pub(crate) fn ids() -> &'static [u32] {
    IDS
}

fn eligible(items: &catalog::Catalog, gear: &equipment::Catalog, id: u32) -> bool {
    items
        .items
        .get(&id)
        .is_some_and(|item| item.tag == 2 && item.related == i64::from(id) && item.quality <= 4)
        && gear.playable_weapon(id)
}

/// The caller holds the player lock and owns the claim/quota transaction.
/// One trade reserves all instance IDs and persists the entire set together.
pub(crate) async fn grant(
    tx: &mut Tx<'_>,
    uid: i64,
) -> Result<Result<(Vec<ItemDetail>, Frames), i32>, sqlx::Error> {
    let items = catalog::get()?;
    let gear = equipment::get()?;
    let released = shop::released_equipment()?;
    if !ids()
        .iter()
        .all(|&id| released.contains(&id) && eligible(items, gear, id))
    {
        return Ok(Err(12));
    }
    let mut save = tx.begin().await?;
    let mut bag = Trade::load(&mut save, uid, &[]).await?;
    // A corrupt bigint watermark must never wrap in the shared allocator.
    if u32::try_from(bag.high).is_err() {
        return Ok(Err(1350));
    }
    for &id in ids() {
        if let Err(status) = bag.grant(id, None) {
            return Ok(Err(status));
        }
    }

    let notice = bag.save(&mut save, uid).await?;
    // PackNotice.items and both code replies use one-byte repeated field
    // keys. Allow for the echoed 48-byte code plus its tag and length.
    if notice.encoded_len() > MAX_BODY - 50 {
        return Ok(Err(1350));
    }
    let mut frames = Vec::new();
    permanent::packs(&mut frames, &notice.items)?;
    save.commit().await?;
    Ok(Ok((notice.items, frames)))
}

#[cfg(test)]
mod tests;
