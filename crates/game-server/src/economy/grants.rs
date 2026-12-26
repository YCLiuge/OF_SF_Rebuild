use super::{catalog, decode, invalid, Frames, Letter, Tx, OK};
use crate::proto::{
    item_info::Item, BaseItem, ItemDetail, ItemInfo, OperateMailsRsp, PackNotice,
    PlayerLevelExpNotice,
};
use prost::Message;
use sqlx::Acquire;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn delta(id: u32, quantity: i64, tag: i32, quality: u32) -> ItemDetail {
    ItemDetail {
        main_item: Some(ItemInfo {
            item_id: id,
            item_tag: tag,
            item: Some(Item::BaseItem(BaseItem {
                item_id: id,
                num: quantity,
            })),
            ..Default::default()
        }),
        extra_quality: quality,
        ..Default::default()
    }
}

enum Award {
    Stack(u32, i64),
    Instance(ItemDetail),
}

/// The caller owns the player lock and code quota. A failing mixed reward
/// batch discards all of its changes before returning a native business error.
pub(crate) async fn code_rewards(
    tx: &mut Tx<'_>,
    uid: i64,
    amounts: &[(u32, i64)],
) -> Result<Result<(Vec<ItemDetail>, Frames), i32>, sqlx::Error> {
    typed_rewards(tx, uid, amounts, true).await
}
pub(crate) async fn activity_rewards(
    tx: &mut Tx<'_>,
    uid: i64,
    amounts: &[(u32, i64)],
) -> Result<Result<(Vec<ItemDetail>, Frames), i32>, sqlx::Error> {
    typed_rewards(tx, uid, amounts, false).await
}
async fn typed_rewards(
    tx: &mut Tx<'_>,
    uid: i64,
    amounts: &[(u32, i64)],
    from_code: bool,
) -> Result<Result<(Vec<ItemDetail>, Frames), i32>, sqlx::Error> {
    if amounts.is_empty() {
        return Ok(Err(12));
    }
    let mut save = tx.begin().await?;
    let mut received = Vec::new();
    let mut pack = PackNotice {
        status: OK,
        ..Default::default()
    };
    let cfg = catalog::get()?;
    let mut exp = 0i64;
    // Replies echo up to 128 bytes of input, plus protobuf tags and status.
    let mut size = if from_code { 136usize } else { 0 };
    let character = |id: u32| cfg.items.get(&id).is_some_and(|t| t.tag == 7);
    // One inventory snapshot per run. Flush before each group of character
    // rewards: duplicate characters may credit the very same fragment stacks.
    for run in amounts.chunk_by(|a, b| from_code && character(a.0) == character(b.0)) {
        let mut bag = if character(run[0].0) {
            None
        } else {
            let ids: Vec<_> = run.iter().map(|&(id, _)| i64::from(id)).collect();
            let bag = super::settle::Trade::load(&mut save, uid, &ids).await?;
            if u32::try_from(bag.high).is_err() {
                return Ok(Err(1350));
            }
            Some(bag)
        };
        for &(id, quantity) in run {
            if quantity <= 0
                || !cfg.items.contains_key(&id)
                || from_code && super::poster_compat::blocked(id)
            {
                return Ok(Err(12));
            }
            let items = if let Some(bag) = bag.as_mut() {
                match bag.grant_many(id, quantity, None) {
                    Ok(items) => items,
                    Err(s) => return Ok(Err(s)),
                }
            } else {
                match super::recruit::gift_characters(&mut save, uid, id, quantity, false).await? {
                    Ok((items, changed)) => {
                        pack.items.extend(changed);
                        items
                    }
                    Err(s) => return Ok(Err(s)),
                }
            };
            for d in &items {
                let n = d.encoded_len();
                size += 1 + prost::length_delimiter_len(n) + n;
            }
            if size > crate::wire::MAX_BODY {
                return Ok(Err(1350));
            }
            received.extend(items);
            if id == 1 && from_code {
                let Some(n) = exp.checked_add(quantity) else {
                    return Ok(Err(1350));
                };
                exp = n;
            }
        }
        if let Some(bag) = bag {
            pack.items.extend(bag.save(&mut save, uid).await?.items);
        }
    }
    let mut frames = vec![];
    if !pack.items.is_empty() {
        let bytes = pack.encoded_len();
        if bytes > crate::wire::MAX_BODY || from_code && bytes + size > super::mail_batch::OUTBOUND
        {
            return Ok(Err(1350));
        }
        if from_code {
            super::permanent::packs(&mut frames, &pack.items)?;
        } else {
            frames.push((1400, 0, pack.encode_to_vec()));
        }
    }
    if exp > 0 {
        let Some(v) = credit_experience(&mut save, uid, exp).await? else {
            return Ok(Err(1350));
        };
        frames.push((1520, 0, v.encode_to_vec()));
    }
    save.commit().await?;
    Ok(Ok((received, frames)))
}

fn rewards(letters: &[&Letter]) -> Option<Vec<Award>> {
    let mut awards = Vec::new();
    for letter in letters {
        if letter.external {
            return None;
        }
        for item in &letter.data.items {
            awards.push(Award::Stack(item.item_id, item.num));
        }
        for detail in &letter.data.reward {
            let m = detail.main_item.as_ref()?;
            match m.item.as_ref()? {
                Item::BaseItem(b) if b.item_id == 0 || b.item_id == m.item_id => {
                    awards.push(Award::Stack(m.item_id, b.num))
                }
                Item::Weapon(_)
                | Item::Armor(_)
                | Item::Poster(_)
                | Item::Treasure(_)
                | Item::Pet(_) => awards.push(Award::Instance(detail.clone())),
                _ => return None,
            }
        }
    }
    Some(awards)
}

pub(crate) async fn experience(
    tx: &mut Tx<'_>,
    uid: i64,
    quantity: i64,
) -> Result<Option<PlayerLevelExpNotice>, sqlx::Error> {
    if quantity == 0 {
        return Ok(None);
    }
    credit_experience(tx, uid, quantity)
        .await?
        .map(Some)
        .ok_or_else(|| invalid("experience exceeds native range"))
}

fn next_experience(
    levels: &BTreeMap<i32, i64>,
    mut level: i32,
    stored: i64,
    quantity: i64,
) -> Option<(i32, u32)> {
    let mut exp = stored.checked_add(quantity)?;
    while levels.contains_key(&level.checked_add(1)?) {
        let need = levels.get(&level).copied().unwrap_or(0);
        if need <= 0 || exp < need {
            break;
        }
        exp -= need;
        level += 1;
    }
    Some((level, u32::try_from(exp).ok()?))
}

async fn credit_experience(
    tx: &mut Tx<'_>,
    uid: i64,
    quantity: i64,
) -> Result<Option<PlayerLevelExpNotice>, sqlx::Error> {
    let (before, stored): (i32, i64) =
        sqlx::query_as("SELECT level,exp FROM of_native_players WHERE uid=$1")
            .bind(uid)
            .fetch_one(&mut **tx)
            .await?;
    let cfg = catalog::get()?;
    let Some((level, wire_exp)) = next_experience(&cfg.levels, before, stored, quantity) else {
        return Ok(None);
    };
    sqlx::query("UPDATE of_native_players SET level=$2,exp=$3 WHERE uid=$1")
        .bind(uid)
        .bind(level)
        .bind(i64::from(wire_exp))
        .execute(&mut **tx)
        .await?;
    for &(id, target) in &cfg.achievements {
        if before < target && target <= level {
            sqlx::query("INSERT INTO of_native_econ_achievements VALUES($1,$2,$3) ON CONFLICT(uid,achievement)
                DO UPDATE SET count=greatest(of_native_econ_achievements.count,EXCLUDED.count)")
                .bind(uid).bind(id).bind(i64::from(target)).execute(&mut **tx).await?;
        }
    }
    Ok(Some(PlayerLevelExpNotice {
        status: OK,
        level: level as u32,
        exp: wire_exp,
        ..Default::default()
    }))
}

pub(super) async fn claim(
    tx: &mut Tx<'_>,
    uid: i64,
    letters: &[&Letter],
    reply: &mut OperateMailsRsp,
) -> Result<Option<Frames>, sqlx::Error> {
    let letters = super::mail_batch::select(tx, uid, letters).await?;
    if letters.is_empty() {
        reply.status = 1812;
        return Ok(Some(vec![]));
    }
    if letters.iter().any(|m| m.external) {
        let Some(frames) = super::shop::gifts::claim_mail(tx, uid, &letters, reply).await? else {
            return Ok(None);
        };
        // The shop combines external grants and regular attachments into a
        // single notice. Re-page this merged notice on mixed claims too.
        let mut output = vec![];
        for frame in frames {
            if frame.0 == 1400 && frame.1 == 0 {
                let pack: PackNotice = decode(&frame.2)?;
                if pack.items.len() > 256 {
                    super::permanent::packs(&mut output, &pack.items)?;
                    continue;
                }
            }
            output.push(frame);
        }
        return Ok(Some(output));
    }
    regular_claim(tx, uid, &letters, reply).await
}

pub(super) async fn regular_claim(
    tx: &mut Tx<'_>,
    uid: i64,
    letters: &[&Letter],
    reply: &mut OperateMailsRsp,
) -> Result<Option<Frames>, sqlx::Error> {
    let Some(awards) = rewards(letters) else {
        return Ok(None);
    };
    let Some(frames) = apply_attachments(tx, uid, awards, reply).await? else {
        return Ok(None);
    };
    let claim_ids: Vec<i64> = letters.iter().map(|l| i64::from(l.data.mail_id)).collect();
    sqlx::query("INSERT INTO of_native_econ_claims(uid,mail_id) SELECT $1,unnest($2::bigint[])")
        .bind(uid)
        .bind(claim_ids)
        .execute(&mut **tx)
        .await?;
    for l in letters {
        let mut m = l.data.clone();
        m.mail_state = 3;
        reply.mails.push(m);
    }
    Ok(Some(frames))
}

pub(crate) async fn admin_rewards(
    tx: &mut Tx<'_>,
    uid: i64,
    amounts: &[(u32, i64)],
) -> Result<Result<(Vec<ItemDetail>, Frames), i32>, sqlx::Error> {
    let incoming = amounts
        .iter()
        .filter(|(id, _)| super::pets::species(*id))
        .fold(0u64, |n, (_, q)| n.saturating_add((*q).max(0) as u64));
    if incoming > 0 && !super::pets::has_room(tx, uid, incoming).await? {
        return Ok(Err(1812));
    }
    let mut nested = tx.begin().await?;
    let mut receipt = OperateMailsRsp::default();
    let mut amounts = amounts.to_vec();
    amounts.sort_by_key(|(id, _)| *id);
    let awards = amounts
        .into_iter()
        .map(|(id, q)| Award::Stack(id, q))
        .collect();
    let Some(frames) = apply_attachments(&mut nested, uid, awards, &mut receipt).await? else {
        return Ok(Err(if receipt.status == 1350 { 1350 } else { 12 }));
    };
    if receipt.encoded_len() > crate::wire::MAX_BODY
        || frames.iter().any(|r| r.2.len() > crate::wire::MAX_BODY)
        || frames.iter().map(|f| f.2.len()).sum::<usize>() > super::mail_batch::OUTBOUND
    {
        return Ok(Err(1350));
    }
    nested.commit().await?;
    Ok(Ok((receipt.claim_result, frames)))
}
// The protobuf field is signed to carry deltas. A stored balance is an unsigned
// 32-bit count. Each attachment must fit on top of every earlier one in this claim.
fn stack_total(balance: i64, quantity: i64) -> Option<i64> {
    let before = u32::try_from(balance).ok()?;
    let add = u32::try_from(quantity).ok().filter(|n| *n > 0)?;
    before.checked_add(add).map(i64::from)
}

async fn apply_attachments(
    tx: &mut Tx<'_>,
    uid: i64,
    awards: Vec<Award>,
    reply: &mut OperateMailsRsp,
) -> Result<Option<Frames>, sqlx::Error> {
    let cfg = catalog::get()?;
    let mut keys = BTreeSet::new();
    let mut has_instances = false;
    let mut needs_pet_time = false;
    let mut explicit = BTreeSet::new();
    for award in &awards {
        if let Award::Stack(id, num) = award {
            let Some(template) = cfg.items.get(id) else {
                return Ok(None);
            };
            if *num <= 0
                || matches!(template.tag, 7 | 17)
                || template.tag == 5 && super::poster_compat::blocked(*id)
                || template.tag == 56 && !super::pets::species(*id)
            {
                return Ok(None);
            }
            if matches!(template.tag, 2 | 3 | 5 | 53 | 56) {
                has_instances = true;
                needs_pet_time |= template.tag == 56;
            } else {
                keys.insert(i64::from(*id));
            }
        } else if let Award::Instance(detail) = award {
            has_instances = true;
            if let Some(key) = detail
                .main_item
                .as_ref()
                .and_then(|m| m.item.as_ref())
                .and_then(super::seed::instance_id)
                .filter(|key| *key != 0)
            {
                explicit.insert(i64::from(key));
            }
        }
    }
    let rows:Vec<(i64,Vec<u8>)>=sqlx::query_as("SELECT item_key,payload FROM of_native_econ_inventory WHERE uid=$1 AND NOT instance AND item_key=ANY($2)")
        .bind(uid).bind(keys.into_iter().collect::<Vec<_>>()).fetch_all(&mut **tx).await?;
    let mut totals = BTreeMap::new();
    for (id, raw) in rows {
        totals.insert(id as u32, decode::<ItemDetail>(&raw)?);
    }
    let mut used: BTreeSet<i64> = if !explicit.is_empty() {
        sqlx::query_scalar(
            "SELECT item_key FROM of_native_econ_inventory WHERE uid=$1 AND instance AND item_key=ANY($2)",
        )
        .bind(uid)
        .bind(explicit.into_iter().collect::<Vec<_>>())
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .collect()
    } else {
        BTreeSet::new()
    };
    let (mut high, treasure_fields) = if has_instances {
        super::settle::allocator(tx, uid).await?
    } else {
        (0, 0)
    };
    if u32::try_from(high).is_err() {
        reply.status = 1350;
        return Ok(None);
    }
    let mut owned = BTreeSet::new();
    let mut instances = BTreeMap::new();
    let mut pack = PackNotice {
        status: OK,
        ..Default::default()
    };
    let mut earned_exp = 0_i64;
    let pet_time: i64 = if needs_pet_time {
        sqlx::query_scalar("SELECT floor(extract(epoch FROM transaction_timestamp()))::bigint")
            .fetch_one(&mut **tx)
            .await?
    } else {
        0
    };
    let mut generated_bytes = 0usize;
    for award in awards {
        match award {
            Award::Stack(id, qty) => {
                let template = &cfg.items[&id];
                if matches!(template.tag, 2 | 3 | 5 | 53 | 56) {
                    if qty > crate::wire::MAX_BODY as i64 {
                        return Ok(None);
                    }
                    for _ in 0..qty {
                        let Ok(key) = super::equipment::next_id(&mut high) else {
                            reply.status = 1350;
                            return Ok(None);
                        };
                        let roll = if template.tag == 56 {
                            super::pets::roll(id, key, template.quality, pet_time)
                        } else if template.tag == 53 {
                            super::treasure::roll(id, key, template.quality, treasure_fields)
                        } else {
                            super::settle::rolled_instance(id, key, None)
                        };
                        let Ok(d) = roll else {
                            return Ok(None);
                        };
                        let n = d.encoded_len();
                        generated_bytes += 1 + prost::length_delimiter_len(n) + n;
                        if generated_bytes > crate::wire::MAX_BODY {
                            reply.status = 1350;
                            return Ok(None);
                        }
                        used.insert(i64::from(key));
                        pack.items.push(d.clone());
                        reply.claim_result.push(d.clone());
                        instances.insert(key, d);
                    }
                    owned.insert(i64::from(id));
                    continue;
                }
                if template.tag == 21 {
                    if let Some(d) = totals.get(&id) {
                        if !matches!(
                            d.main_item.as_ref().and_then(|i| i.item.as_ref()),
                            Some(Item::Outfit(_))
                        ) {
                            return Ok(None);
                        }
                        reply.claim_result.push(d.clone());
                    } else {
                        let d = ItemDetail {
                            extra_quality: template.quality,
                            main_item: Some(ItemInfo {
                                item_id: id,
                                item_tag: 21,
                                item: Some(Item::Outfit(crate::proto::Outfit {
                                    outfit_id: id,
                                    dye_schemes: vec![crate::proto::OutfitDyeScheme {
                                        is_un_lock: true,
                                        ..Default::default()
                                    }],
                                })),
                                ..Default::default()
                            }),
                            ..Default::default()
                        };
                        totals.insert(id, d.clone());
                        pack.items.push(d.clone());
                        reply.claim_result.push(d);
                    }
                    owned.insert(i64::from(id));
                    continue;
                }
                let d = delta(id, qty, template.tag, template.quality);
                let total = totals
                    .entry(id)
                    .or_insert_with(|| delta(id, 0, template.tag, template.quality));
                let Some(Item::BaseItem(b)) =
                    total.main_item.as_mut().and_then(|m| m.item.as_mut())
                else {
                    return Ok(None);
                };
                let Some(new) = stack_total(b.num, qty) else {
                    reply.status = 1350;
                    return Ok(None);
                };
                b.num = new;
                owned.insert(i64::from(id));
                pack.items.push(total.clone());
                reply.claim_result.push(d);
                if id == 1 {
                    earned_exp = earned_exp
                        .checked_add(qty)
                        .ok_or_else(|| invalid("experience overflow"))?;
                }
            }
            Award::Instance(mut detail) => {
                let m = detail
                    .main_item
                    .as_mut()
                    .ok_or_else(|| invalid("missing instance"))?;
                let expected = cfg.items.get(&m.item_id).map(|t| t.tag);
                let (slot, template, tag) = match m.item.as_mut() {
                    Some(Item::Weapon(v)) => {
                        v.wearer_id = 0;
                        (&mut v.instance_id, v.weapon_id, 2)
                    }
                    Some(Item::Armor(v)) => {
                        v.wearer_id = 0;
                        (&mut v.instance_id, v.armor_id, 3)
                    }
                    Some(Item::Poster(v)) => {
                        v.wearer_id = 0;
                        (&mut v.instance_id, v.poster_id, 5)
                    }
                    Some(Item::Treasure(v)) => (&mut v.instance_id, v.item_id, 53),
                    Some(Item::Pet(v)) if super::pets::species(v.item_id) => {
                        (&mut v.instance_id, v.item_id, 56)
                    }
                    _ => return Ok(None),
                };
                if template != m.item_id || expected != Some(tag) || m.item_tag != tag {
                    return Ok(None);
                }
                if *slot == 0 || used.contains(&i64::from(*slot)) {
                    let Ok(id) = super::equipment::next_id(&mut high) else {
                        reply.status = 1350;
                        return Ok(None);
                    };
                    *slot = id;
                }
                let id = *slot;
                high = high.max(i64::from(id));
                owned.insert(i64::from(template));
                used.insert(i64::from(id));
                m.temp_pack_index = 0;
                detail.pack_type = 0;
                pack.items.push(detail.clone());
                reply.claim_result.push(detail.clone());
                instances.insert(id, detail);
            }
        }
    }
    let mut ids = Vec::new();
    let mut kinds = Vec::new();
    let mut payloads = Vec::new();
    for (instance, records) in [(false, totals), (true, instances)] {
        for (key, detail) in records {
            ids.push(i64::from(key));
            kinds.push(instance);
            payloads.push(detail.encode_to_vec());
        }
    }
    sqlx::query(
        "INSERT INTO of_native_econ_items(uid,item_key,instance,payload)
        SELECT $1,* FROM unnest($2::bigint[],$3::boolean[],$4::bytea[])
        ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=EXCLUDED.payload",
    )
    .bind(uid)
    .bind(ids)
    .bind(kinds)
    .bind(payloads)
    .execute(&mut **tx)
    .await?;
    if has_instances {
        sqlx::query("INSERT INTO of_native_econ_instance_watermark VALUES($1,$2) ON CONFLICT(uid) DO UPDATE SET high=greatest(of_native_econ_instance_watermark.high,EXCLUDED.high)").bind(uid).bind(high).execute(&mut **tx).await?;
    }
    sqlx::query(
        "INSERT INTO of_native_econ_owned SELECT $1,unnest($2::bigint[]) ON CONFLICT DO NOTHING",
    )
    .bind(uid)
    .bind(owned.into_iter().collect::<Vec<_>>())
    .execute(&mut **tx)
    .await?;
    let mut notices = Vec::new();
    super::recovery::note(tx, uid, &pack.items).await?;
    super::prayer::grant_events(tx, uid, &reply.claim_result).await?;
    if !pack.items.is_empty() {
        super::permanent::packs(&mut notices, &pack.items)?;
    }
    if earned_exp > 0 {
        let Some(level) = credit_experience(tx, uid, earned_exp).await? else {
            reply.status = 1350;
            return Ok(None);
        };
        notices.push((1520, 0, level.encode_to_vec()));
    }
    Ok(Some(notices))
}

/// Grant deterministic native quest rewards under the caller's player row lock.
pub async fn story_grant(
    tx: &mut Tx<'_>,
    uid: i64,
    amounts: &[(u32, i64)],
    minimum: bool,
) -> Result<(Vec<ItemDetail>, Frames), sqlx::Error> {
    let cfg = catalog::get()?;
    let keys: Vec<i64> = amounts.iter().map(|x| i64::from(x.0)).collect();
    let items:Vec<(i64,Vec<u8>)>=sqlx::query_as("SELECT item_key,payload FROM of_native_econ_inventory WHERE uid=$1 AND NOT instance AND item_key=ANY($2)").bind(uid).bind(keys).fetch_all(&mut **tx).await?;
    let mut totals: BTreeMap<u32, ItemDetail> = BTreeMap::new();
    for (id, bytes) in items {
        totals.insert(id as u32, decode(&bytes)?);
    }
    let mut pack = PackNotice {
        status: OK,
        ..Default::default()
    };
    let mut out = Vec::new();
    let mut modified = BTreeSet::new();
    let mut exp = 0_i64;
    for &(id, count) in amounts {
        let template = cfg
            .items
            .get(&id)
            .ok_or_else(|| invalid("unknown story reward template"))?;
        if count <= 0 || !modified.insert(id) {
            return Err(invalid("invalid story reward quantity or duplicate"));
        }
        let d = totals
            .entry(id)
            .or_insert_with(|| delta(id, 0, template.tag, template.quality));
        let Some(Item::BaseItem(b)) = d.main_item.as_mut().and_then(|m| m.item.as_mut()) else {
            return Err(invalid("story reward requires stackable native item"));
        };
        if matches!(template.tag, 2 | 3 | 5 | 7 | 17 | 21 | 53 | 56) {
            return Err(invalid("story reward needs instance generation"));
        }
        let add = if minimum {
            (count - b.num).max(0)
        } else {
            count
        };
        if add == 0 {
            continue;
        }
        b.num = b
            .num
            .checked_add(add)
            .filter(|v| *v <= i64::from(u32::MAX))
            .ok_or_else(|| invalid("story inventory limit"))?;
        if id == 1 {
            exp = add;
        }
        pack.items.push(d.clone());
        let mut earned = d.clone();
        if let Some(Item::BaseItem(b)) = earned.main_item.as_mut().and_then(|m| m.item.as_mut()) {
            b.num = add;
        }
        out.push(earned);
    }
    if pack.items.is_empty() {
        return Ok((out, vec![]));
    }
    let keys: Vec<i64> = pack
        .items
        .iter()
        .map(|d| i64::from(d.main_item.as_ref().unwrap().item_id))
        .collect();
    let bytes: Vec<_> = pack.items.iter().map(Message::encode_to_vec).collect();
    sqlx::query(
        "INSERT INTO of_native_econ_owned SELECT $1,unnest($2::bigint[]) ON CONFLICT DO NOTHING",
    )
    .bind(uid)
    .bind(&keys)
    .execute(&mut **tx)
    .await?;
    sqlx::query("INSERT INTO of_native_econ_items(uid,instance,item_key,payload) SELECT $1,false,* FROM unnest($2::bigint[],$3::bytea[]) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=EXCLUDED.payload").bind(uid).bind(keys).bind(bytes).execute(&mut **tx).await?;
    let mut frames = Vec::new();
    super::recovery::note(tx, uid, &pack.items).await?;
    super::prayer::grant_events(tx, uid, &out).await?;
    if let Some(level) = experience(tx, uid, exp).await? {
        frames.push((1520, 0, level.encode_to_vec()));
    }
    frames.push((1400, 0, pack.encode_to_vec()));
    Ok((out, frames))
}

#[cfg(test)]
mod mail_tests {
    use super::*;

    #[test]
    fn stack_balance_checks_existing_gold_and_every_letter_in_a_batch() {
        let max = i64::from(u32::MAX);
        let claim =
            |before, batch: &[i64]| batch.iter().try_fold(before, |n, &qty| stack_total(n, qty));
        assert_eq!(claim(0, &[max]), Some(max));
        assert_eq!(claim(1, &[max]), None);
        assert_eq!(claim(19, &[max - 20, 1]), Some(max));
        assert_eq!(claim(19, &[max - 20, 2]), None);
        assert_eq!(claim(0, &[max, max]), None);
        assert_eq!(claim(-1, &[1]), None);
        assert_eq!(claim(0, &[0]), None);
        assert_eq!(claim(0, &[i64::MAX]), None);
    }

    #[test]
    fn player_exp_overflow_can_be_declined_after_level_costs() {
        let levels = BTreeMap::from([(1, 100), (2, 200)]);
        let max = i64::from(u32::MAX);
        assert_eq!(next_experience(&levels, 1, 100, max), Some((2, u32::MAX)));
        assert_eq!(next_experience(&levels, 2, 1, max), None);
        assert_eq!(next_experience(&levels, 2, i64::MAX, 1), None);
    }

    #[test]
    fn max_gold_claim_and_inventory_notices_round_trip() {
        let max = i64::from(u32::MAX);
        let mail = Letter {
            data: crate::proto::MailBriefData {
                items: vec![BaseItem {
                    item_id: 101,
                    num: max,
                }],
                ..Default::default()
            },
            external: false,
        };
        let Some(Award::Stack(id, n)) = rewards(&[&mail]).unwrap().pop() else {
            panic!()
        };
        assert_eq!((id, n), (101, max));
        let item = delta(id, n, 9, 1);
        let rsp = OperateMailsRsp {
            status: OK,
            claim_result: vec![item.clone()],
            ..Default::default()
        };
        let rsp = OperateMailsRsp::decode(rsp.encode_to_vec().as_slice()).unwrap();
        let pack = PackNotice {
            status: OK,
            items: rsp.claim_result,
            ..Default::default()
        };
        let pack = PackNotice::decode(pack.encode_to_vec().as_slice()).unwrap();
        assert_eq!(pack.items, [item]);
    }
}
