//! Player-owned dye schemes, reloggable unfinished rolls and stock swatch generation.
mod palette;
use super::{payments::Receipt, settle::Trade, Frames, Tx};
use crate::{network::Peer, proto as pb, scene::Scene, wire::Packet};
use anyhow::{Context, Result};
pub(crate) use palette::load;
use pb::item_info::Item;
use prost::Message;
use rand::Rng;
use sqlx::PgPool;

// PosColor.pos is a model region key, independent of both swatches and saved
// scheme slots. The stock renderer has seven regions. Fashion.json doesn't
// specify per-model regions, so share the portable save format's safety bound.
pub(crate) const REGION_LIMIT: usize = 64;

#[derive(Debug)]
struct Status(i32);
impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "dye status {}", self.0)
    }
}
impl std::error::Error for Status {}
fn check(ok: bool, code: i32) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(Status(code).into())
    }
}
type Dyes = Vec<(u32, pb::SceneCharacterOutfitPreset)>;

async fn outfit(tx: &mut Tx<'_>, uid: i64, id: u32) -> Result<(pb::ItemDetail, pb::Outfit)> {
    check(palette::get().outfits.contains(&id), 1404)?;
    let bag = Trade::load(tx, uid, &[i64::from(id)]).await?;
    let o = bag.outfit(id).ok_or(Status(1404))?;
    let item = bag.current(id).ok_or(Status(1404))?;
    Ok((item.clone(), o.clone()))
}
async fn store(
    tx: &mut Tx<'_>,
    uid: i64,
    mut item: pb::ItemDetail,
    scheme: pb::Outfit,
    pack: &mut pb::PackNotice,
) -> Result<pb::ItemDetail> {
    let id = scheme.outfit_id;
    item.main_item
        .as_mut()
        .context("dye item missing main")?
        .item = Some(Item::Outfit(scheme));
    sqlx::query("INSERT INTO of_native_econ_items VALUES($1,false,$2,$3) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload").bind(uid).bind(i64::from(id)).bind(item.encode_to_vec()).execute(&mut **tx).await?;
    pack.items.push(item.clone());
    Ok(item)
}
async fn unlock(
    tx: &mut Tx<'_>,
    uid: i64,
    id: u32,
    index: Option<u32>,
    pack: &mut pb::PackNotice,
) -> Result<()> {
    let (item, mut o) = outfit(tx, uid, id).await?;
    let slots = palette::get().slots;
    let index = index.unwrap_or_else(|| first_locked(&o, slots));
    unlock_slot(&mut o, index, slots).map_err(Status)?;
    store(tx, uid, item, o, pack).await?;
    Ok(())
}

fn first_locked(o: &pb::Outfit, slots: u32) -> u32 {
    o.dye_schemes
        .iter()
        .take(slots as usize)
        .take_while(|s| s.is_un_lock)
        .count() as u32
}

fn unlock_slot(o: &mut pb::Outfit, index: u32, slots: u32) -> Result<(), i32> {
    if index >= slots {
        return Err(3);
    }
    if o.dye_schemes
        .get(index as usize)
        .is_some_and(|s| s.is_un_lock)
    {
        return Err(1405);
    }
    while o.dye_schemes.len() <= index as usize {
        o.dye_schemes.push(pb::OutfitDyeScheme {
            scheme_index: o.dye_schemes.len() as u32,
            ..Default::default()
        });
    }
    o.dye_schemes[index as usize].is_un_lock = true;
    Ok(())
}

/// Sewing still awards its tickets when the wardrobe has no free slots.
pub(super) fn unlock_woven(o: &mut pb::Outfit) -> Result<(), i32> {
    let slots = palette::get().slots;
    let index = first_locked(o, slots);
    if index < slots {
        unlock_slot(o, index, slots)?;
    }
    Ok(())
}
async fn costs(
    tx: &mut Tx<'_>,
    uid: i64,
    amounts: &[(u32, i64)],
    supplement: bool,
) -> Result<pb::PackNotice> {
    let mut keys: Vec<i64> = amounts.iter().map(|p| i64::from(p.0)).collect();
    if supplement {
        keys.push(108)
    }
    let mut bag = Trade::load(tx, uid, &keys).await?;
    for &(id, n) in amounts {
        let used = if supplement {
            n.min(bag.balance(id))
        } else {
            n
        };
        if used > 0 {
            bag.change(id, -used).map_err(Status)?;
        }
        if used < n {
            bag.change(108, used - n).map_err(Status)?;
        }
    }
    Ok(bag.save(tx, uid).await?)
}
async fn selected(tx: &mut Tx<'_>, p: &Peer, id: u32, y: f32) -> Result<(u32, pb::OutfitDyeParam)> {
    check((0.0..=1.0).contains(&y), 3)?;
    let (d,raw):(i64,Vec<u8>)=sqlx::query_as("SELECT dye,params FROM of_native_dye_palette WHERE uid=$1 AND epoch=$2 AND outfit=$3 AND dye>0")
        .bind(i64::from(p.player.uid)).bind(p.player.epoch).bind(i64::from(id)).fetch_optional(&mut **tx).await?.ok_or(Status(3))?;
    let param = pb::OutfitDyeParam::decode(raw.as_slice())?;
    anyhow::ensure!(
        param.params.len() == 64 && (1..=4).contains(&param.picture_id),
        "invalid stored dye palette"
    );
    Ok((u32::try_from(d)?, param))
}
async fn execute(
    tx: &mut Tx<'_>,
    p: &Peer,
    actor: Option<&pb::ScenePlayer>,
    r: &Packet,
    out: &mut Frames,
    appearance: &mut Dyes,
) -> Result<Vec<u8>> {
    let uid = i64::from(p.player.uid);
    let cfg = palette::get();
    let mut pack = pb::PackNotice {
        status: 1,
        ..Default::default()
    };
    let response = match r.msg_id {
        1645 => {
            let q = pb::OutfitDyeUnlockIndexReq::decode(r.body.clone())?;
            unlock(tx, uid, q.outfit_id, Some(q.index), &mut pack).await?;
            pack.items
                .extend(costs(tx, uid, &[cfg.slot_price], false).await?.items);
            pb::OutfitDyeUnlockIndexRsp { status: 1 }.encode_to_vec()
        }
        1651 => {
            let q = pb::OutfitColorantSelectReq::decode(r.body.clone())?;
            outfit(tx, uid, q.outfit_id).await?;
            if q.colorant_item_id != 0 {
                check(cfg.dyes.contains_key(&q.colorant_item_id), 12)?;
                check(
                    Trade::load(tx, uid, &[i64::from(q.colorant_item_id)])
                        .await?
                        .balance(q.colorant_item_id)
                        > 0,
                    13,
                )?;
            }
            let old:Option<Vec<u8>>=sqlx::query_scalar("SELECT params FROM of_native_dye_palette WHERE uid=$1 AND epoch=$2 AND outfit=$3 AND dye=$4")
                .bind(uid).bind(p.player.epoch).bind(i64::from(q.outfit_id)).bind(i64::from(q.colorant_item_id)).fetch_optional(&mut **tx).await?;
            let param = if let Some(v) = old {
                pb::OutfitDyeParam::decode(v.as_slice())?
            } else {
                let v = palette::generate();
                sqlx::query("INSERT INTO of_native_dye_palette VALUES($1,$2,$3,$4,$5) ON CONFLICT(uid) DO UPDATE SET epoch=excluded.epoch,outfit=excluded.outfit,dye=excluded.dye,params=excluded.params")
                    .bind(uid).bind(p.player.epoch).bind(i64::from(q.outfit_id)).bind(i64::from(q.colorant_item_id)).bind(v.encode_to_vec()).execute(&mut **tx).await?;
                v
            };
            pb::OutfitColorantSelectRsp {
                status: 1,
                param: Some(param),
            }
            .encode_to_vec()
        }
        1653 => {
            let q = pb::OutfitRandomColorReq::decode(r.body.clone())?;
            let (d, param) = selected(tx, p, q.outfit_id, q.uvy).await?;
            check(cfg.dyes[&d].is_none(), 1400)?;
            let swatches = palette::swatches(&param, q.uvy);
            let [red, green, blue] = swatches[rand::thread_rng().gen_range(0..swatches.len())];
            pb::OutfitRandomColorRsp {
                status: 1,
                outfit_id: q.outfit_id,
                pos_color: Some(pb::PosColor {
                    pos: 0,
                    red,
                    green,
                    blue,
                }),
            }
            .encode_to_vec()
        }
        1647 => {
            let q = pb::OutfitDyeReq::decode(r.body.clone())?;
            let (_, o) = outfit(tx, uid, q.outfit_id).await?;
            check(
                o.dye_schemes
                    .get(q.scheme_index as usize)
                    .is_some_and(|s| s.is_un_lock),
                1401,
            )?;
            check((q.pos as usize) < REGION_LIMIT, 3)?;
            check(q.add_rate_color_index as usize <= palette::SWATCH_COUNT, 3)?;
            let (mut misses, pending): (i32, Option<Vec<u8>>) =
                sqlx::query_as("SELECT dye_misses,dye_pending FROM of_native_players WHERE uid=$1")
                    .bind(uid)
                    .fetch_one(&mut **tx)
                    .await?;
            check(pending.is_none(), 3)?;
            let (d, param) = selected(tx, p, q.outfit_id, q.uvy).await?;
            let fixed = cfg.dyes[&d];
            let mut amounts = vec![(d, 1)];
            let [red, green, blue] = if let Some(custom) = q.specify_color {
                check(
                    fixed.is_none()
                        && q.add_rate_color_index == 0
                        && custom.red.max(custom.green).max(custom.blue) <= 255,
                    3,
                )?;
                amounts.push(cfg.custom_price);
                [custom.red, custom.green, custom.blue]
            } else if let Some(rgb) = fixed {
                rgb
            } else {
                let candidates = palette::swatches(&param, q.uvy);
                let key = q.add_rate_color_index as usize;
                let mut rng = rand::thread_rng();
                if key == 0 {
                    candidates[rng.gen_range(0..candidates.len())]
                } else if misses as u32 >= cfg.threshold
                    || rng.gen_range(0..100u32) < 100 / candidates.len() as u32 + cfg.bonus
                {
                    misses = 0;
                    candidates[key - 1]
                } else {
                    let pick = rng.gen_range(0..candidates.len() - 1);
                    let rgb = candidates[if pick >= key - 1 { pick + 1 } else { pick }];
                    misses = if rgb == candidates[key - 1] {
                        0
                    } else {
                        misses + 1
                    };
                    rgb
                }
            };
            pack = costs(tx, uid, &amounts, false).await?;
            let color = Some(pb::PosColor {
                pos: q.pos,
                red,
                green,
                blue,
            });
            let pending = pb::UnSaveOutfitDyeScheme {
                outfit_id: q.outfit_id,
                color,
                scheme_index: q.scheme_index,
                pos: q.pos,
                dye_item_id: d,
            };
            sqlx::query("UPDATE of_native_players SET dye_misses=$2,dye_pending=$3 WHERE uid=$1")
                .bind(uid)
                .bind(misses)
                .bind(pending.encode_to_vec())
                .execute(&mut **tx)
                .await?;
            out.extend(
                crate::progress::increment(tx, uid, 164, crate::progress::Audience::Newcomer)
                    .await?
                    .into_iter()
                    .map(|(id, v)| (id, 0, v)),
            );
            pb::OutfitDyeRsp {
                status: 1,
                outfit_id: q.outfit_id,
                pos_color: color,
                total_guarantee_dye_num: misses as u32,
            }
            .encode_to_vec()
        }
        1655 => {
            let q = pb::OutFitDyeSaveReq::decode(r.body.clone())?;
            let raw: Option<Vec<u8>> =
                sqlx::query_scalar("SELECT dye_pending FROM of_native_players WHERE uid=$1")
                    .bind(uid)
                    .fetch_one(&mut **tx)
                    .await?;
            let old = pb::UnSaveOutfitDyeScheme::decode(raw.as_deref().unwrap_or_default())?;
            check(
                old.outfit_id != 0
                    && (old.outfit_id, old.scheme_index, old.pos)
                        == (q.outfit_id, q.scheme_index, q.pos),
                1404,
            )?;
            let mut result = pb::OutFitDyeSaveRsp {
                status: 1,
                scheme_index: q.scheme_index,
                is_save_dye_result: q.is_save_dye_result,
                ..Default::default()
            };
            if q.is_save_dye_result {
                let (item, mut o) = outfit(tx, uid, q.outfit_id).await?;
                let scheme = o
                    .dye_schemes
                    .get_mut(q.scheme_index as usize)
                    .filter(|s| s.is_un_lock)
                    .ok_or(Status(1401))?;
                let color = old.color.context("saved dye color missing")?;
                if let Some(v) = scheme.colors.iter_mut().find(|v| v.pos == q.pos) {
                    *v = color
                } else {
                    scheme.colors.push(color)
                }
                result.pos_color = Some(color);
                result.items.push(store(tx, uid, item, o, &mut pack).await?);
                if let Some(actor) = actor {
                    *appearance =
                        crate::profile::worn_dyes(tx, uid, actor, q.outfit_id, q.scheme_index)
                            .await?;
                }
            }
            sqlx::query("UPDATE of_native_players SET dye_pending=NULL WHERE uid=$1")
                .bind(uid)
                .execute(&mut **tx)
                .await?;
            result.encode_to_vec()
        }
        _ => {
            let q = pb::GenericGameAReq::decode(r.body.clone())?;
            let mut result = pb::GenericGameARsp {
                status: 1,
                generic_msg_id: q.generic_msg_id,
                ..Default::default()
            };
            check(matches!(q.generic_msg_id, 2 | 5 | 7), 2)?;
            check(
                q.param_map.is_empty() && q.params.iter().all(|v| (0..=1).contains(&v.param_type)),
                3,
            )?;
            let key = q
                .params
                .first()
                .and_then(|v| u32::try_from(v.int_value).ok())
                .filter(|v| *v > 0)
                .ok_or(Status(3))?;
            result.params = q.params;
            if q.generic_msg_id == 2 {
                check(cfg.sweep.contains(&key), 3)?;
                match result.params.as_slice() {
                    [_] => {
                        let n:Option<i32>=sqlx::query_scalar("SELECT multiplier FROM of_native_dungeon_multiplier WHERE uid=$1 AND did=$2").bind(uid).bind(i64::from(key)).fetch_optional(&mut **tx).await?;
                        result.params.push(pb::CommonParam {
                            int_value: i64::from(n.unwrap_or(1)),
                            ..Default::default()
                        });
                    }
                    [_, v] => {
                        check((1..=3).contains(&v.int_value), 3)?;
                        sqlx::query("INSERT INTO of_native_dungeon_multiplier VALUES($1,$2,$3) ON CONFLICT(uid,did) DO UPDATE SET multiplier=excluded.multiplier").bind(uid).bind(i64::from(key)).bind(v.int_value as i32).execute(&mut **tx).await?;
                    }
                    _ => return Err(Status(3).into()),
                }
            } else {
                check(result.params.len() == 1, 3)?;
                if q.generic_msg_id == 7 {
                    let (d, _) = selected(tx, p, key, 0.).await.map_err(|e| {
                        if e.downcast_ref::<Status>().is_some() {
                            anyhow::Error::new(Status(1400))
                        } else {
                            e
                        }
                    })?;
                    check(cfg.dyes[&d].is_none(), 1400)?;
                    sqlx::query("DELETE FROM of_native_dye_palette WHERE uid=$1")
                        .bind(uid)
                        .execute(&mut **tx)
                        .await?;
                } else {
                    unlock(tx, uid, key, None, &mut pack).await?;
                    pack.items
                        .extend(costs(tx, uid, &[cfg.slot_price], true).await?.items);
                }
            }
            result.encode_to_vec()
        }
    };
    if !pack.items.is_empty() {
        out.insert(0, (1400, 0, pack.encode_to_vec()));
    }
    Ok(response)
}
pub(crate) async fn handle(db: &PgPool, scene: &Scene, p: &Peer, r: &Packet) -> Result<()> {
    if r.msg_id == 2301 {
        let q = pb::GenericGameAReq::decode(r.body.clone())?;
        if matches!(q.generic_msg_id, 8 | 9) {
            return Ok(crate::profile::channel_preference(db, p, r.packet_id, q).await?);
        }
    }
    let uid = i64::from(p.player.uid);
    let mut tx = db.begin().await?;
    let session = super::operation_session(&mut tx, uid, p.player.epoch).await?;
    let receipt = Receipt::new(uid, session, r);
    let actor = if r.msg_id == 1655 {
        scene.actor_snapshot(p)
    } else {
        None
    };
    if let Some(raw) = receipt.prior(&mut tx).await? {
        tx.commit().await?;
        p.send(r.msg_id + 1, r.packet_id, raw.into())?;
        return Ok(());
    }
    let mut out = vec![];
    let mut changes = vec![];
    let raw = match execute(&mut tx, p, actor.as_ref(), r, &mut out, &mut changes).await {
        Ok(raw) => {
            receipt.save(&mut tx, &raw).await?;
            tx.commit().await?;
            raw
        }
        Err(e) => {
            let Some(code) = e.downcast_ref::<Status>() else {
                return Err(e);
            };
            tx.rollback().await?;
            out.clear();
            changes.clear();
            if r.msg_id == 2301 {
                let q = pb::GenericGameAReq::decode(r.body.clone())?;
                pb::GenericGameARsp {
                    status: code.0,
                    generic_msg_id: q.generic_msg_id,
                    ..Default::default()
                }
                .encode_to_vec()
            } else {
                pb::OutfitDyeUnlockIndexRsp { status: code.0 }.encode_to_vec()
            }
        }
    };
    for (id, n, msg) in out {
        p.send(id, n, msg.into())?
    }
    scene.publish_dyes(p, &changes)?;
    p.send(r.msg_id + 1, r.packet_id, raw.into())?;
    Ok(())
}
