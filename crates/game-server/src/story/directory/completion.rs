use super::*;
use std::collections::BTreeSet;

/// Called inside the opt-in full-save redemption transaction. Returns journal
/// updates for the live client and chapter claims a previously open panel may replay.
pub(crate) async fn complete(tx: &mut Tx<'_>, uid: i64) -> Result<(Vec<pb::Quest>, Vec<u32>)> {
    let c = cfg();
    let main: BTreeSet<u32> = c
        .stories
        .values()
        .flat_map(|s| c.groups[&s.head].iter().copied())
        .collect();
    let ids: Vec<u32> = c
        .steps
        .iter()
        .filter_map(|(&id, s)| {
            (main.contains(&id)
                || (matches!(s.new_type, 2 | 3 | 8 | 9)
                    && s.limit_num == 1
                    && !c.event_quests.contains(&id)
                    && (s.new_type != 8 || c.commissions.contains_key(&id))))
            .then_some(id)
        })
        .collect();
    let before = store::quests(tx, uid, &ids).await?;
    let mut changed = vec![];
    let mut receipts = Vec::<&str>::new();
    let mut keys = Vec::<i64>::new();
    for id in ids {
        let Some(mut q) = template(id) else { continue };
        let old = before.get(&id);
        q.status = 3;
        q.complete_count = old.map_or(1, |v| v.complete_count.max(1));
        q.bonus_times = old.map_or(1, |v| v.bonus_times.max(1));
        for goal in &mut q.conditions {
            let prev = old
                .and_then(|v| {
                    v.conditions
                        .iter()
                        .find(|g| g.condition_id == goal.condition_id)
                })
                .map_or(0, |g| g.progress);
            goal.progress = prev.max(
                c.objectives
                    .get(&goal.condition_id)
                    .map_or(0, |g| g.count_param),
            );
            goal.status = 3;
        }
        if old != Some(&q) {
            changed.push(q);
        }
        let def = &c.steps[&id];
        if c.commissions.contains_key(&id)
            && def.reward != 0
            && !def.is_immed_reward
            && def.limit_num == 1
        {
            receipts.push("commission");
            keys.push(i64::from(id));
        } else if c.extra_ends.contains(&id) {
            receipts.push("extra_story");
            keys.push(i64::from(id));
        }
    }
    store::save_quests(tx, uid, &changed).await?;
    sqlx::query("INSERT INTO of_native_goal_claims SELECT $1,* FROM unnest($2::text[],$3::bigint[]) ON CONFLICT DO NOTHING").bind(uid).bind(receipts).bind(keys).execute(&mut **tx).await?;
    let finished: Vec<i64> = before
        .keys()
        .chain(changed.iter().map(|q| &q.quest_id))
        .copied()
        .map(i64::from)
        .collect();
    sqlx::query("INSERT INTO of_native_regular_finished SELECT $1,unnest($2::bigint[]) ON CONFLICT DO NOTHING").bind(uid).bind(finished).execute(&mut **tx).await?;
    let mut skipped = Vec::new();
    let mut chapters = Vec::new();
    for (key, def) in &c.chapters {
        let mut ch = store::chapter(tx, uid, *key).await?;
        let new: Vec<_> = def
            .story_list
            .iter()
            .copied()
            .filter(|v| !ch.rewarded_story_ids.contains(v))
            .collect();
        if !new.is_empty() {
            ch.rewarded_story_ids.extend_from_slice(&new);
            skipped.extend(new);
            chapters.push(ch);
        }
    }
    store::save_chapters(tx, uid, &chapters).await?;
    sqlx::query("INSERT INTO of_native_intro(uid,step,claimed,awarded,departed) VALUES($1,4,true,true,true) ON CONFLICT(uid) DO UPDATE SET step=4,claimed=true,awarded=true,departed=true").bind(uid).execute(&mut **tx).await?;
    // Close main quests already shown to the player. The client receives newly
    // completed main quests together with their chapter receipts on its next login.
    changed.retain(|q| {
        !main.contains(&q.quest_id)
            || before.get(&q.quest_id).is_some_and(|old| matches!(old.status, 1 | 2))
    });
    Ok((changed, skipped))
}
