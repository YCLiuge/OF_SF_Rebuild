//! Map events are assigned by the realm, never by AcceptQuestReq. Keep the
//! one-shot journal entries across visits, including unclaimed victories.
use super::*;

// The first visit to map 1 in chapter 1 unlocks the map-event feature.
const UNLOCK: u32 = 101012;

pub(super) async fn visit(
    tx: &mut Tx<'_>,
    uid: i64,
    map: &config::EventMap,
    out: &mut Frames,
) -> Result<Vec<u32>> {
    let c = cfg();
    let mut ids = map.quests.clone();
    ids.extend([UNLOCK, map.gate]);
    let journal = store::quests(tx, uid, &ids).await?;
    let occupied = map.quests.iter().filter(|id| {
        journal.get(*id).is_some_and(|q| matches!(q.status, 1 | 2))
    }).count();
    let mut slots = c.map_slots.saturating_sub(occupied);
    if slots == 0 || ![UNLOCK, map.gate]
        .iter()
        .all(|id| journal.get(id).is_some_and(|q| q.status == 3))
        || map.quests.iter().all(|id| journal.get(id).is_some_and(|q| q.status == 3))
    {
        return Ok(vec![]);
    }

    let (full, paid): (bool, Vec<i64>) = sqlx::query_as(
        "SELECT EXISTS(SELECT FROM of_native_permanent_codes WHERE uid=$1 AND code='OFFULLSAVE'),
                ARRAY(SELECT key FROM of_native_goal_claims
                      WHERE uid=$1 AND system='map_event' AND key=ANY($2))",
    )
    .bind(uid)
    .bind(map.quests.iter().copied().map(i64::from).collect::<Vec<_>>())
    .fetch_one(&mut **tx)
    .await?;
    if full {
        return Ok(vec![]);
    }

    let mut flags = vec![];
    let mut assigned = vec![];
    for &id in &map.quests {
        if slots == 0 {
            break;
        }
        if journal.get(&id).is_some_and(|q| q.status != 0 || q.complete_count != 0)
            || paid.contains(&i64::from(id))
        {
            continue;
        }
        if let Some(q) = fresh(id) {
            flags.push(c.map_events[&id].flag);
            assigned.push(q);
            slots -= 1;
        }
    }
    let added = assigned.iter().map(|q| q.quest_id).collect();
    if !assigned.is_empty() {
        store::save_quests(tx, uid, &assigned).await?;
        out.push(notice(assigned));
    }
    if !flags.is_empty() {
        out.push(native(
            1580,
            0,
            pb::FlagUnlockAddNotice { status: 1, flag_ids: flags },
        ));
    }
    Ok(added)
}

/// Both pools must resolve before any item is credited. Use one typed grant
/// so a failed inscription roll cannot leave behind the regular reward.
pub(super) async fn reward(
    tx: &mut Tx<'_>,
    uid: i64,
    quest: &pb::Quest,
) -> Result<Result<(Vec<pb::ItemDetail>, Frames), i32>> {
    let event = &cfg().map_events[&quest.quest_id];
    if !matches!(quest.conditions.as_slice(), [goal] if goal.condition_id == event.condition
        && goal.status == 3 && goal.progress == 1)
    {
        return Ok(Err(1450));
    }
    let won: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM of_native_field_counters
                       WHERE uid=$1 AND scene=$2 AND kind='flag_wins' AND point=$3 AND count>0)
         AND NOT EXISTS(SELECT FROM of_native_permanent_codes WHERE uid=$1 AND code='OFFULLSAVE')",
    )
    .bind(uid)
    .bind(i64::from(event.scene))
    .bind(i64::from(event.point))
    .fetch_one(&mut **tx)
    .await?;
    if !won {
        return Ok(Err(1450));
    }
    let step = &cfg().steps[&quest.quest_id];
    let (world, level) = reward_levels(tx, uid).await?;
    let mut amounts = economy::ordered_reward(step.reward, world, level)?;
    let first = economy::ordered_reward(step.first_reward, world, level)?;
    let &[(item, 1)] = first.as_slice() else {
        return Ok(Err(12));
    };
    if amounts.is_empty() || economy::item_tag(item)? != Some(17) {
        return Ok(Err(12));
    }
    amounts.extend(first);
    Ok(economy::code_rewards(tx, uid, &amounts).await?)
}
