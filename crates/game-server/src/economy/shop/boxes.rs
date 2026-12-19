use super::*;
use crate::{
    dungeon::loot::{self, WeaponAffinity},
    economy::{equipment, recruit},
    proto::{ItemUseReq, ItemUseRsp, PackNotice},
};
use rand::{rngs::OsRng, seq::SliceRandom, Rng};
use sqlx::Acquire;

pub(super) fn equipment_placeholder(id: u32) -> Option<(i32, u32)> {
    // These Boss Rush rows all point at Reward item pool 111
    // (1,000 gold). The item labels and qualities still describe gear boxes.
    match id {
        6022000 | 6022040 => Some((3, 3)),
        6022020 | 6022060 => Some((2, 3)),
        6022030 | 6022070 => Some((2, 4)),
        _ => None,
    }
}

fn poster(id: u32) -> bool {
    matches!(
        id,
        6025010 | 6025030 | 6025050 | 6025070 | 6025090 | 6025110
    )
}
fn random_box(id: u32) -> bool {
    matches!(
        id,
        6000040 | 6000090 | 6000150 | 6020330 | 6020910 | 6020930 | 6020960 | 6020980
    )
}
fn wrapper(id: u32) -> bool {
    matches!(
        id,
        6020820 | 6020920 | 6020950 | 6025000 | 6025020 | 6025040 | 6025060 | 6025080 | 6025100
    )
}
fn quantities(row: &Value) -> (u32, u32) {
    (n(row, "item_min_count", 1), n(row, "item_max_count", 1))
}
fn add(v: &mut Vec<(u32, i64)>, id: u32, q: i64) -> Option<()> {
    if id == 0 || q <= 0 {
        return None;
    }
    if let Some((_, qty)) = v.iter_mut().find(|p| p.0 == id) {
        *qty = qty.checked_add(q)?;
    } else {
        v.push((id, q));
    }
    Some(())
}
pub(super) fn groups<'a>(
    cfg: &'a Catalog,
    template: u32,
    c: &Context,
) -> Option<Vec<Vec<&'a Value>>> {
    let mut pools = vec![template];
    if let Some(rows) = cfg
        .world
        .get(&template)
        .map(|v| list(v, "world_level_pool_group"))
        .filter(|v| !v.is_empty())
    {
        let for_world = |w| {
            rows.iter()
                .filter(|r| n(r, "world_level", 0) == w)
                .map(|r| n(r, "pool_i_d", 0))
                .collect::<Vec<_>>()
        };
        pools = for_world(c.world);
        if pools.is_empty() {
            pools = for_world(0);
        }
        if pools.is_empty() {
            return None;
        }
    }
    let mut sets = Vec::new();
    for pool in pools {
        let leaves = list(cfg.groups.get(&pool)?, "reward_pool_group");
        if leaves.is_empty() {
            return None;
        }
        for leaf in leaves {
            let mut rows = Vec::new();
            for r in list(
                cfg.leaves.get(&n(leaf, "reward_pool_group_i_d", 0))?,
                "reward_item_pool_group",
            ) {
                if (n(r, "min_level_limit", 0)..=n(r, "max_level_limit", u32::MAX))
                    .contains(&c.level)
                    && !rows.contains(&r)
                {
                    rows.push(r);
                }
            }
            if rows.is_empty() {
                return None;
            }
            sets.push(rows);
        }
    }
    Some(sets)
}
fn pick(cfg: &Catalog, c: &Context, id: u32, qty: i64, choice: u32) -> Option<Vec<(u32, i64)>> {
    let bag = cfg.bags.get(&id)?;
    if c.level < n(bag, "player_lv", 1) {
        return None;
    }
    let mut rng = OsRng;
    let mut rewards = Vec::new();
    if poster(id) {
        if choice != 0 {
            return None;
        }
        let mut ids = vec![];
        for r in list(cfg.leaves.get(&id)?, "reward_item_pool_group")
            .iter()
            .filter(|r| {
                (n(r, "min_level_limit", 0)..=n(r, "max_level_limit", u32::MAX)).contains(&c.level)
            })
        {
            let item = n(r, "item_i_d", 0);
            if quantities(r) != (1, 1)
                || !list(r, "need_items").is_empty()
                || ids.contains(&item)
                || !catalog::get()
                    .ok()?
                    .items
                    .get(&item)
                    .is_some_and(|t| t.tag == 5)
            {
                return None;
            }
            ids.push(item);
        }
        for _ in 0..qty {
            add(&mut rewards, *ids.choose(&mut rng)?, 1)?;
        }
        return Some(rewards);
    }
    if wrapper(id) {
        let fixed = super::fixed(cfg, id, c)?;
        let [(inner, units)] = fixed.into_iter().collect::<Vec<_>>()[..] else {
            return None;
        };
        if !poster(inner) && !random_box(inner) {
            return None;
        }
        return pick(cfg, c, inner, qty.checked_mul(units)?, choice);
    }
    if bag["new_special_gift_bag"] == true || n(bag, "new_special_gift_bag", 0) != 0 {
        return Some(vec![(
            choice,
            super::fixed(cfg, id, c)?.get(&choice)?.checked_mul(qty)?,
        )]);
    }
    if choice != 0 {
        return None;
    }
    if matches!(id, 6022010 | 6022050) {
        let sets = groups(cfg, 6022050, c)?;
        let [entries] = sets.as_slice() else {
            return None;
        };
        let mut rare = vec![];
        let mut orange = vec![];
        for row in entries {
            let key = n(row, "item_i_d", 0);
            let item = catalog::get().ok()?.items.get(&key)?;
            if item.tag != 3
                || !matches!(item.quality, 3 | 4)
                || quantities(row) != (1, 1)
                || !list(row, "need_items").is_empty()
            {
                return None;
            }
            if item.quality == 4 {
                orange.push(key)
            } else {
                rare.push(key)
            }
        }
        if rare.is_empty() || orange.is_empty() {
            return None;
        }
        for _ in 0..qty {
            let options = if rng.gen_range(0..100) < 90 {
                &orange
            } else {
                &rare
            };
            add(&mut rewards, *options.choose(&mut rng)?, 1)?;
        }
        return Some(rewards);
    }
    let mut sets = Vec::new();
    for g in list(bag, "gift_bag_group") {
        sets.extend(groups(cfg, n(g, "reward_pool_group_i_d", 0), c)?);
    }
    if random_box(id) {
        sets.truncate(1);
    } else if sets.iter().any(|rows| rows.len() != 1) {
        return None;
    }
    for rows in sets {
        if rows.iter().any(|r| {
            let (lo, hi) = quantities(r);
            !list(r, "need_items").is_empty() || lo == 0 || hi < lo
        }) {
            return None;
        }
        for _ in 0..qty {
            let r = rows.choose(&mut rng)?;
            let (lo, hi) = quantities(r);
            add(
                &mut rewards,
                n(r, "item_i_d", 0),
                i64::from(rng.gen_range(lo..=hi)),
            )?;
        }
    }
    (!rewards.is_empty()).then_some(rewards)
}

pub(super) async fn handle(
    tx: &mut Tx<'_>,
    uid: i64,
    q: ItemUseReq,
    packet: u32,
) -> Result<Frames, sqlx::Error> {
    let fail = |status| {
        vec![(
            1960,
            packet,
            ItemUseRsp {
                status,
                ..Default::default()
            }
            .encode_to_vec(),
        )]
    };
    if !(1..=999).contains(&q.num) {
        return Ok(fail(3));
    }
    let mut nested = tx.begin().await?;
    let mut payment = Trade::load(&mut nested, uid, &[i64::from(q.item_id)]).await?;
    if payment.balance(q.item_id) < i64::from(q.num) {
        return Ok(fail(13));
    }
    let c = context(&mut nested, uid).await?;
    let cfg = rules()?;
    let boss = matches!(q.item_id, 6022010 | 6022050);
    let mut reply = ItemUseRsp {
        status: OK,
        ..Default::default()
    };
    let eligible = || cfg.bags.get(&q.item_id).is_some_and(|r| c.level >= n(r, "player_lv", 1));
    let amounts = if let Some(category) = equipment_placeholder(q.item_id) {
        if q.choose_item_id != 0 || !eligible() {
            return Ok(fail(3));
        }
        let affinity = if category.0 == 2 {
            WeaponAffinity::load(&mut nested, uid)
                .await
                .map_err(|err| invalid(&err.to_string()))?
        } else {
            WeaponAffinity::default()
        };
        let Some(rolls) = loot::get().map_err(|err| invalid(&err.to_string()))?
            .equipment_box(category, c.level, c.world, q.num as usize, affinity)
        else {
            return Ok(fail(12));
        };
        for (id, level) in rolls {
            match payment.grant(id, Some(level)) {
                Ok(item) => reply.items.push(item),
                Err(status) => return Ok(fail(status)),
            }
        }
        Vec::new()
    } else {
        let Some(amounts) = pick(cfg, &c, q.item_id, i64::from(q.num), q.choose_item_id) else {
            return Ok(fail(if boss && q.choose_item_id == 0 && eligible() { 12 } else { 3 }));
        };
        amounts
    };
    if let Err(s) = payment.change(q.item_id, -i64::from(q.num)) {
        return Ok(fail(s));
    }
    let mut pack = payment.save(&mut nested, uid).await?;
    let mut size = reply.encoded_len();
    let tier = cfg
        .monster_levels
        .last_key_value()
        .map_or(0, |(max, _)| c.world.min(*max));
    for (id, quantity) in amounts {
        let Some(tag) = catalog::get()?.items.get(&id).map(|i| i.tag) else {
            return Ok(fail(12));
        };
        let (awarded, changed) = if tag == 7 {
            match recruit::gift_characters(&mut nested, uid, id, quantity, true).await? {
                Ok(pair) => pair,
                Err(_) => return Ok(fail(12)),
            }
        } else {
            if matches!(tag, 17 | 56) {
                return Ok(fail(12));
            }
            let mut bag = Trade::load(&mut nested, uid, &[i64::from(id)]).await?;
            let awarded = if boss {
                let mut result = vec![];
                for _ in 0..quantity {
                    let lv = if tier > 0 {
                        let cap = cfg
                            .monster_levels
                            .get(&tier)
                            .copied()
                            .ok_or_else(|| invalid("invalid world level"))?;
                        if !cfg.released.contains(&id) {
                            return Ok(fail(12));
                        }
                        let Some(level) =
                            equipment::get()?.level_in_band(id, cap.saturating_sub(10).max(1), cap)
                        else {
                            return Ok(fail(12));
                        };
                        level
                    } else {
                        c.level
                    };
                    match bag.grant(id, Some(lv)) {
                        Ok(d) => result.push(d),
                        Err(_) => return Ok(fail(12)),
                    }
                }
                result
            } else {
                match bag.grant_many(id, quantity, None) {
                    Ok(v) => v,
                    Err(_) => return Ok(fail(12)),
                }
            };
            (awarded, bag.save(&mut nested, uid).await?.items)
        };
        for d in &awarded {
            let n = d.encoded_len();
            size += 1 + prost::length_delimiter_len(n) + n;
        }
        if size > crate::wire::MAX_BODY {
            return Ok(fail(1350));
        }
        reply.items.extend(awarded);
        pack.items.extend(changed);
    }
    if pack.encoded_len() > crate::wire::MAX_BODY || reply.encoded_len() > crate::wire::MAX_BODY {
        return Ok(fail(1350));
    }
    nested.commit().await?;
    Ok(vec![
        (1400, 0, PackNotice::encode_to_vec(&pack)),
        (1960, packet, reply.encode_to_vec()),
    ])
}
