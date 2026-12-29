use super::*;
use std::collections::BTreeSet;

fn finished(id: u32, old: Option<&pb::Quest>) -> Option<pb::Quest> {
    let mut q = template(id)?;
    q.status = 3;
    q.complete_count = old.map_or(1, |v| v.complete_count.max(1));
    q.bonus_times = old.map_or(1, |v| v.bonus_times.max(1));
    for goal in &mut q.conditions {
        let prev = old
            .and_then(|v| v.conditions.iter().find(|g| g.condition_id == goal.condition_id))
            .map_or(0, |g| g.progress);
        goal.progress = prev.max(
            cfg().objectives.get(&goal.condition_id).map_or(0, |g| g.count_param),
        );
        goal.status = 3;
    }
    Some(q)
}

fn live_updates(
    changed: &mut Vec<pb::Quest>,
    main: &BTreeSet<u32>,
    gates: &BTreeSet<u32>,
    before: &Map<u32, pb::Quest>,
) {
    // The world picker looks up these quests immediately, independently of
    // SceneProcessListRsp. Other unseen main quests still wait for chapters.
    changed.retain(|q| {
        !main.contains(&q.quest_id)
            || gates.contains(&q.quest_id)
            || before.get(&q.quest_id).is_some_and(|old| matches!(old.status, 1 | 2))
    });
}

fn gate_complete(q: &pb::Quest) -> bool {
    q.status == 3 && q.complete_count > 0 && !q.conditions.is_empty()
        && q.conditions.iter().all(|goal| goal.status == 3 && goal.progress > 0)
}

/// Only called for an OFFULLSAVE profile, after merging its stored journal.
/// Repair missing or unfinished gates without replaying chapter or item grants.
pub(in crate::story) async fn repair_scene_gates(
    db: &PgPool,
    p: &Peer,
    detail: &mut pb::QuestDetail,
) -> Result<()> {
    let mut changes = Vec::new();
    for &id in &cfg().scene_gates {
        let old = detail.quests.iter().find(|q| q.quest_id == id);
        if old.is_some_and(gate_complete) {
            continue;
        }
        changes.push(finished(id, old).context("missing scene quest template")?);
    }
    if changes.is_empty() {
        return Ok(());
    }
    let mut tx = store::lock(db, p).await?;
    let uid = i64::from(p.player.uid);
    store::save_quests(&mut tx, uid, &changes).await?;
    let ids: Vec<_> = changes.iter().map(|q| i64::from(q.quest_id)).collect();
    sqlx::query("INSERT INTO of_native_regular_finished SELECT $1,unnest($2::bigint[]) ON CONFLICT DO NOTHING")
        .bind(uid).bind(ids).execute(&mut *tx).await?;
    tx.commit().await?;
    for q in changes {
        if let Some(old) = detail.quests.iter_mut().find(|old| old.quest_id == q.quest_id) {
            *old = q;
        } else {
            detail.quests.push(q);
        }
    }
    Ok(())
}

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
        let old = before.get(&id);
        let Some(q) = finished(id, old) else { continue };
        if old != Some(&q) || c.scene_gates.contains(&id) {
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
    live_updates(&mut changed, &main, &c.scene_gates, &before);
    Ok((changed, skipped))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn done(quest_id: u32) -> pb::Quest {
        pb::Quest {
            quest_id,
            status: 3,
            complete_count: 1,
            conditions: vec![pb::Condition { condition_id: 11000211, status: 3, progress: 1 }],
            ..Default::default()
        }
    }

    #[test]
    fn full_save_live_notice_includes_scene_gates_without_revealing_other_main_steps() {
        let gates = BTreeSet::from([100011, 100021, 100094, 102021, 103012, 200141]);
        let main = BTreeSet::from([100011, 100021, 100022, 100023, 100094, 102021, 103012]);
        let mut changed: Vec<_> = main.iter().copied().map(done).collect();
        changed.extend([done(200141), done(401001)]);
        let mut fresh = changed.clone();
        live_updates(&mut fresh, &main, &gates, &Map::new());
        let ids: BTreeSet<_> = fresh.iter().map(|q| q.quest_id).collect();
        assert_eq!(ids, BTreeSet::from([100011, 100021, 100094, 102021, 103012, 200141, 401001]));
        let active = pb::Quest { quest_id: 100022, status: 1, ..Default::default() };
        live_updates(&mut changed, &main, &gates, &Map::from([(100022, active)]));
        assert!(changed.iter().any(|q| q.quest_id == 100022 && q.status == 3));
        assert!(!changed.iter().any(|q| q.quest_id == 100023));
    }

    #[test]
    fn full_save_login_repairs_incomplete_scene_records_only() {
        let mut gate = done(100021);
        assert!(gate_complete(&gate));
        gate.status = 1;
        assert!(!gate_complete(&gate));
        gate.status = 3;
        gate.conditions[0].progress = 0;
        assert!(!gate_complete(&gate));
        gate.conditions.clear();
        assert!(!gate_complete(&gate));
        let mut plaza = done(100011);
        plaza.complete_count = 0;
        assert!(!gate_complete(&plaza));
    }
}
