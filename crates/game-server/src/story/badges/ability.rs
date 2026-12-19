use super::*;
use crate::economy::payments::Receipt;

impl Ability {
    fn effects_through(&self, level: u32) -> impl Iterator<Item = u32> + '_ {
        self.levels
            .range(..=level)
            .map(|(_, &(_, _, effect))| effect)
    }
}

pub(crate) async fn levels(tx: &mut Tx<'_>, uid: i64) -> Result<Map<u32, u32>> {
    let prior: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT abilities FROM of_native_panel_state WHERE uid=$1")
            .bind(uid)
            .fetch_optional(&mut **tx)
            .await?;
    let mut levels = Map::new();
    for row in pb::PlayerAbilityListRsp::decode(prior.as_deref().unwrap_or_default())?.ability_list
    {
        let known = levels.entry(row.ability_id).or_insert(0);
        *known = (*known).max(row.level);
    }
    let native: Vec<(i64, i32)> =
        sqlx::query_as("SELECT ability,level FROM of_native_learned_abilities WHERE uid=$1")
            .bind(uid)
            .fetch_all(&mut **tx)
            .await?;
    for (id, level) in native {
        if let (Ok(id), Ok(level)) = (u32::try_from(id), u32::try_from(level)) {
            let known = levels.entry(id).or_insert(0);
            *known = (*known).max(level);
        }
    }
    Ok(levels)
}

pub(super) async fn earned_effects(tx: &mut Tx<'_>, uid: i64) -> Result<Set<u32>> {
    Ok(levels(tx, uid)
        .await?
        .into_iter()
        .filter_map(|(id, level)| {
            let rule = RULES.abilities.get(&id)?;
            rule.levels
                .contains_key(&level)
                .then_some(rule.effects_through(level))
        })
        .flatten()
        .collect())
}

pub(super) fn fill_effects(
    trade: &mut Trade,
    ids: impl IntoIterator<Item = u32>,
) -> Result<Vec<u32>, i32> {
    let mut added = Vec::new();
    for id in ids {
        if trade.balance(id) == 0 {
            trade.change(id, 1)?;
            added.push(id);
        }
    }
    Ok(added)
}

async fn apply(
    tx: &mut Tx<'_>,
    uid: i64,
    id: u32,
    r: &mut pb::PlayerAbilityLevelUpRsp,
    out: &mut Frames,
) -> Result<i32> {
    let Some(rule) = RULES.abilities.get(&id) else {
        return Ok(12);
    };
    let level = match levels(tx, uid).await?.get(&id).copied() {
        Some(v) if v > rule.levels.keys().copied().max().unwrap_or_default() => return Ok(3),
        Some(v) => v,
        None if owned(tx, uid, rule.manual).await? => 0,
        None => return Ok(1340),
    };
    r.ability = Some(pb::PlayerAbility {
        ability_id: id,
        level,
    });
    let next = level + 1;
    let Some(&(item, cost, _)) = rule.levels.get(&next) else {
        return Ok(1341);
    };
    let effects = rule.effects_through(next);
    let keys: Vec<_> = std::iter::once(item)
        .chain(rule.effects_through(next))
        .map(i64::from)
        .collect();
    let mut trade = Trade::load(tx, uid, &keys).await?;
    if let Err(status) = trade.change(item, -cost) {
        return Ok(status);
    }
    let added = match fill_effects(&mut trade, effects) {
        Ok(ids) => ids,
        Err(status) => return Ok(status),
    };
    r.items = std::iter::once(item)
        .chain(added)
        .filter_map(|key| trade.current(key).cloned())
        .collect();
    let mut pack = trade.save(tx, uid).await?;
    pack.items.clone_from(&r.items);
    crate::dungeon::bag::ability_capacity(tx, uid, &mut pack).await?;
    out.push(native(1400, 0, pack));
    sqlx::query("INSERT INTO of_native_learned_abilities(uid,ability,level) VALUES($1,$2,$3) ON CONFLICT(uid,ability) DO UPDATE SET level=excluded.level")
        .bind(uid).bind(i64::from(id)).bind(next as i32).execute(&mut **tx).await?;
    r.ability = Some(pb::PlayerAbility {
        ability_id: id,
        level: next,
    });
    out.extend(
        crate::progress::increment(tx, uid, 138, crate::progress::Audience::Book)
            .await?
            .into_iter()
            .map(|(id, body)| (id, 0, body)),
    );
    Ok(1)
}

pub(super) async fn upgrade(mut tx: Tx<'_>, p: &Peer, req: &Packet) -> Result<bool> {
    let uid = i64::from(p.player.uid);
    let session: i64 =
        sqlx::query_scalar("SELECT economic_session FROM of_native_players WHERE uid=$1")
            .bind(uid)
            .fetch_one(&mut *tx)
            .await?;
    let receipt = Receipt::new(uid, session, req);
    if let Some(raw) = receipt.prior(&mut tx).await? {
        let mut reply = pb::PlayerAbilityLevelUpRsp::decode(raw.as_slice())?;
        // Old receipts still describe removing the previous level's effect.
        reply.items.retain(|detail| {
            !detail.main_item.as_ref().is_some_and(|item| {
                item.item_tag == pb::EBagItemTag::AbilityItem as i32
                    && matches!(&item.item, Some(pb::item_info::Item::BaseItem(base)) if base.num == 0)
            })
        });
        tx.commit().await?;
        p.send(1614, req.packet_id, reply.encode_to_vec().into())?;
        return Ok(true);
    }
    let mut out = vec![];
    let mut r = pb::PlayerAbilityLevelUpRsp::default();
    r.status = apply(
        &mut tx,
        uid,
        pb::PlayerAbilityLevelUpReq::decode(req.body.clone())?.ability_id,
        &mut r,
        &mut out,
    )
    .await?;
    if r.status == 1 {
        receipt.save(&mut tx, &r.encode_to_vec()).await?;
    }
    out.push(native(1614, req.packet_id, r));
    tx.commit().await?;
    send(p, out)?;
    Ok(true)
}
