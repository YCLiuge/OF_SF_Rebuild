use super::*;
use crate::proto::{item_info::Item, ItemDetail, PackNotice};
use std::collections::BTreeSet;
type Slots = BTreeMap<u32, ItemDetail>;
pub type Outcome<T> = std::result::Result<T, i32>;
fn info(d: &ItemDetail) -> Result<&pb::ItemInfo> {
    d.main_item.as_ref().context("empty exploration item")
}
fn quantity(d: &ItemDetail) -> Option<i64> {
    match d.main_item.as_ref()?.item.as_ref()? {
        Item::BaseItem(b) => Some(b.num),
        _ => None,
    }
}
fn inventory(d: &ItemDetail) -> Result<ItemDetail> {
    let mut out = d.clone();
    out.pack_type = 0;
    out.main_item
        .as_mut()
        .context("empty exploration reward")?
        .temp_pack_index = 0;
    Ok(out)
}
pub(super) fn instance(d: &ItemDetail) -> Option<u32> {
    match d.main_item.as_ref()?.item.as_ref()? {
        Item::Weapon(w) => Some(w.instance_id),
        Item::Armor(a) => Some(a.instance_id),
        _ => None,
    }
}
pub(super) async fn capacity(tx: &mut Tx<'_>, uid: i64) -> Result<u32> {
    let cfg = loot::get()?;
    let mut amount = i64::from(cfg.base);
    let keys: Vec<_> = cfg.abilities.keys().copied().collect();
    let raw:Vec<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND ((NOT instance AND item_key=ANY($2)) OR (instance AND item_key=(SELECT exploration_pet FROM of_native_players WHERE uid=$1)))").bind(uid).bind(keys).fetch_all(&mut **tx).await?;
    let mut effect = None;
    for b in raw {
        let d = ItemDetail::decode(b.as_slice())?;
        let m = info(&d)?;
        if let Some(Item::Pet(p)) = &m.item {
            effect = cfg.natures.get(&p.nature_id).map(|&(plus, value)| {
                let &(gain, loss) = cfg.integrity.get(&p.integrity_id).unwrap_or(&(0, 0));
                if plus {
                    value * (10000 + gain)
                } else {
                    -value * (20000 - loss)
                }
            })
        } else if quantity(&d).is_some_and(|copies| copies > 0) {
            // Each permanent tier contributes once, even in saves with duplicate stacks.
            if let Some(&slots) = cfg.abilities.get(&i64::from(m.item_id)) {
                amount = amount.saturating_add(slots);
            }
        }
    }
    let change = i128::from(amount) * i128::from(effect.unwrap_or(0)) / 100000000;
    Ok((i128::from(amount) + change).clamp(0, i128::from(i32::MAX)) as u32)
}
pub(crate) async fn ability_capacity(tx: &mut Tx<'_>, uid: i64, pack: &mut PackNotice) -> Result<()> {
    let abilities = &loot::get()?.abilities;
    if pack
        .items
        .iter()
        .filter_map(|d| d.main_item.as_ref())
        .any(|item| abilities.contains_key(&i64::from(item.item_id)))
    {
        pack.temp_pack_max_size = capacity(tx, uid).await?;
    }
    Ok(())
}
async fn slots(tx: &mut Tx<'_>, uid: i64) -> Result<Slots> {
    let rows: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT slot,data FROM of_native_temp_pack WHERE uid=$1 ORDER BY slot")
            .bind(uid)
            .fetch_all(&mut **tx)
            .await?;
    rows.into_iter()
        .map(|(i, b)| Ok((u32::try_from(i)?, ItemDetail::decode(b.as_slice())?)))
        .collect()
}
async fn upsert<'a>(
    tx: &mut Tx<'_>,
    uid: i64,
    values: impl IntoIterator<Item = (&'a u32, &'a ItemDetail)>,
) -> Result<()> {
    let (idx, data): (Vec<i64>, Vec<_>) = values
        .into_iter()
        .map(|(&i, d)| (i64::from(i), d.encode_to_vec()))
        .unzip();
    if !idx.is_empty() {
        sqlx::query("INSERT INTO of_native_temp_pack SELECT $1,* FROM unnest($2::bigint[],$3::bytea[]) ON CONFLICT(uid,slot) DO UPDATE SET data=excluded.data").bind(uid).bind(idx).bind(data).execute(&mut **tx).await?;
    }
    Ok(())
}
fn append(held: &mut Slots, source: &ItemDetail, cap: u32) -> Result<Outcome<Vec<ItemDetail>>> {
    let m = info(source)?;
    let n = quantity(source);
    let mut left = n.unwrap_or(1);
    anyhow::ensure!(left > 0, "empty exploration reward");
    let limit = loot::get()?.stack(m.item_id);
    let mut added = vec![];
    let record = |idx: u32, count: i64| {
        let mut d = source.clone();
        let mi = d.main_item.as_mut().unwrap();
        d.pack_type = 1;
        mi.temp_pack_index = idx;
        if let Some(Item::BaseItem(b)) = mi.item.as_mut() {
            b.num = count
        }
        d
    };
    if n.is_some() && limit > 1 {
        for (&idx, d) in held.iter_mut() {
            let mi = d.main_item.as_mut().context("empty exploration slot")?;
            if mi.item_id != m.item_id {
                continue;
            }
            if let Some(Item::BaseItem(b)) = mi.item.as_mut() {
                let take = left.min((limit - b.num).max(0));
                if take > 0 {
                    b.num += take;
                    left -= take;
                    added.push(record(idx, take));
                    if left == 0 {
                        break;
                    }
                }
            }
        }
    }
    for idx in 1..=cap {
        if left == 0 {
            break;
        }
        if let std::collections::btree_map::Entry::Vacant(v) = held.entry(idx) {
            let count = left.min(limit);
            let d = record(idx, count);
            v.insert(d.clone());
            added.push(d);
            left -= count;
        }
    }
    Ok(if left > 0 { Err(1410) } else { Ok(added) })
}
async fn deposit(
    tx: &mut Tx<'_>,
    uid: i64,
    items: &[ItemDetail],
) -> Result<Outcome<Vec<ItemDetail>>> {
    let mut out = vec![];
    for source in items {
        let mut d = inventory(source)?;
        let m = info(&d)?;
        let id = i64::from(m.item_id);
        let uuid = instance(&d);
        let key = uuid.map(i64::from).unwrap_or(id);
        let old:Option<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND instance=$2 AND item_key=$3").bind(uid).bind(uuid.is_some()).bind(key).fetch_optional(&mut **tx).await?;
        if let Some(key) = uuid {
            if key == 0 || old.is_some() {
                return Ok(Err(1350));
            }
        } else {
            let old = old.as_deref().map(ItemDetail::decode).transpose()?;
            match d.main_item.as_mut().and_then(|m| m.item.as_mut()) {
                Some(Item::BaseItem(b)) => {
                    let Some(n) = b
                        .num
                        .checked_add(old.as_ref().and_then(quantity).unwrap_or(0))
                        .filter(|n| (0..=i64::from(u32::MAX)).contains(n))
                    else {
                        return Ok(Err(1350));
                    };
                    b.num = n;
                }
                Some(Item::Outfit(_)) => {
                    if let Some(old) = old {
                        out.push(old);
                        continue;
                    }
                }
                _ => return Ok(Err(1350)),
            }
        }
        sqlx::query("INSERT INTO of_native_econ_items(uid,instance,item_key,payload) VALUES($1,$2,$3,$4) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload").bind(uid).bind(uuid.is_some()).bind(key).bind(d.encode_to_vec()).execute(&mut **tx).await?;
        sqlx::query("INSERT INTO of_native_econ_owned VALUES($1,$2) ON CONFLICT DO NOTHING")
            .bind(uid)
            .bind(id)
            .execute(&mut **tx)
            .await?;
        out.push(d);
    }
    Ok(Ok(out))
}
fn notice(items: Vec<ItemDetail>, clear: bool, cap: u32) -> (u32, u32, Vec<u8>) {
    (
        1400,
        0,
        PackNotice {
            status: 1,
            items,
            temp_pack_max_size: cap,
            is_clear_temp_pack: clear,
            ..Default::default()
        }
        .encode_to_vec(),
    )
}
pub(crate) async fn receive(
    tx: &mut Tx<'_>,
    uid: i64,
    picks: &[ItemDetail],
) -> Result<Outcome<(Vec<ItemDetail>, Frames)>> {
    let limit = capacity(tx, uid).await?;
    let mut held = slots(tx, uid).await?;
    let mut direct = vec![];
    let mut acquired = vec![];
    let mut touched = BTreeSet::new();
    for d in picks {
        if loot::get()?.bag.contains(&info(d)?.item_tag) {
            let placed = match append(&mut held, d, limit)? {
                Ok(v) => v,
                Err(code) => return Ok(Err(code)),
            };
            for t in placed {
                touched.insert(info(&t)?.temp_pack_index);
                acquired.push(t)
            }
        } else {
            let item = inventory(d)?;
            acquired.push(item.clone());
            direct.push(item)
        }
    }
    let mut changed = match deposit(tx, uid, &direct).await? {
        Ok(v) => v,
        Err(code) => return Ok(Err(code)),
    };
    upsert(tx, uid, touched.iter().map(|k| (k, &held[k]))).await?;
    changed.extend(touched.iter().map(|k| held[k].clone()));
    let frames = if changed.is_empty() {
        vec![]
    } else {
        vec![notice(changed, false, limit)]
    };
    Ok(Ok((acquired, frames)))
}
pub(crate) async fn restore(db: &PgPool, p: &Peer) -> Result<()> {
    let uid = i64::from(p.player.uid);
    let mut tx = db.begin().await?;
    let limit = capacity(&mut tx, uid).await?;
    let held = slots(&mut tx, uid).await?;
    tx.commit().await?;
    let mut frames = vec![notice(vec![], true, limit)];
    if !held.is_empty() {
        frames.push(notice(held.into_values().collect(), false, limit))
    }
    publish(p, frames)
}
async fn store(
    tx: &mut Tx<'_>,
    uid: i64,
    held: Slots,
    limit: u32,
) -> Result<Outcome<(Vec<ItemDetail>, Frames)>> {
    let items: Vec<_> = held.values().map(inventory).collect::<Result<_>>()?;
    let changed = match deposit(tx, uid, &items).await? {
        Ok(v) => v,
        Err(code) => return Ok(Err(code)),
    };
    if !held.is_empty() {
        sqlx::query("DELETE FROM of_native_temp_pack WHERE uid=$1")
            .bind(uid)
            .execute(&mut **tx)
            .await?;
    }
    Ok(Ok((items, vec![notice(changed, true, limit)])))
}
pub(crate) async fn on_plaza(db: &PgPool, p: &Peer) -> Result<()> {
    let uid = i64::from(p.player.uid);
    let mut tx = db.begin().await?;
    sqlx::query("SELECT FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE")
        .bind(uid)
        .bind(p.player.epoch)
        .fetch_one(&mut *tx)
        .await?;
    let held = slots(&mut tx, uid).await?;
    let limit = capacity(&mut tx, uid).await?;
    if let Ok((_, f)) = store(&mut tx, uid, held, limit).await? {
        tx.commit().await?;
        publish(p, f)?
    }
    Ok(())
}
fn compact(items: impl IntoIterator<Item = ItemDetail>) -> Slots {
    items
        .into_iter()
        .enumerate()
        .map(|(n, mut d)| {
            let slot = n as u32 + 1;
            d.main_item.as_mut().unwrap().temp_pack_index = slot;
            (slot, d)
        })
        .collect()
}
fn pack(held: &Slots, limit: u32) -> pb::TempPack {
    pb::TempPack {
        max_size: limit,
        item_infos: held.values().filter_map(|d| d.main_item.clone()).collect(),
    }
}
pub(super) async fn command(
    mut tx: Tx<'_>,
    uid: i64,
    p: &Peer,
    q: &Packet,
    scene: &Scene,
) -> Result<bool> {
    let mut held = slots(&mut tx, uid).await?;
    let limit = capacity(&mut tx, uid).await?;
    let mut frames = vec![];
    let mut edit = None;
    let body = match q.msg_id {
        1409 => {
            pb::TempPackItemStoreReq::decode(q.body.clone())?;
            match store(&mut tx, uid, held, limit).await? {
                Ok((items, f)) => {
                    frames = f;
                    pb::TempPackItemStoreRsp { status: 1, items }.encode_to_vec()
                }
                Err(code) => {
                    fail(p, q, code)?;
                    return Ok(true);
                }
            }
        }
        1407 | 1411 | 1413 => {
            let status = match q.msg_id {
                1407 => {
                    if held
                        .remove(&pb::TempPackItemDropReq::decode(q.body.clone())?.index)
                        .is_some()
                    {
                        held = compact(held.into_values());
                        1
                    } else {
                        3
                    }
                }
                1411 => {
                    pb::TempPackSortReq::decode(q.body.clone())?;
                    let mut ordered: Vec<_> = held.into_values().collect();
                    ordered.sort_by_key(|e| {
                        e.main_item.as_ref().map(|m| (m.item_id, m.temp_pack_index))
                    });
                    held = compact(ordered);
                    1
                }
                _ => {
                    let r = pb::TempPackWearEquipReq::decode(q.body.clone())?;
                    let Some(d) = held.get(&r.index).cloned() else {
                        fail(p, q, 3)?;
                        return Ok(true);
                    };
                    let Some(key) = instance(&d) else {
                        fail(p, q, 3)?;
                        return Ok(true);
                    };
                    if deposit(&mut tx, uid, &[d]).await?.is_err() {
                        fail(p, q, 1350)?;
                        return Ok(true);
                    }
                    let Some(mut changes) =
                        crate::economy::gear::wear_exploration(&mut tx, uid, r.char_id, key)
                            .await?
                    else {
                        fail(p, q, 3)?;
                        return Ok(true);
                    };
                    frames.push(notice(std::mem::take(&mut changes.items), false, limit));
                    edit = Some(changes);
                    held.remove(&r.index);
                    held = compact(held.into_values());
                    1
                }
            };
            if status == 1 {
                sqlx::query("DELETE FROM of_native_temp_pack WHERE uid=$1")
                    .bind(uid)
                    .execute(&mut *tx)
                    .await?;
                upsert(&mut tx, uid, &held).await?
            }
            pb::TempPackSortRsp {
                status,
                temp_pack: Some(pack(&held, limit)),
            }
            .encode_to_vec()
        }
        _ => return Ok(false),
    };
    tx.commit().await?;
    publish(p, frames)?;
    if let Some(change) = edit {
        change.publish(scene, p)?
    }
    p.send(q.msg_id + 1, q.packet_id, body.into())?;
    Ok(true)
}
