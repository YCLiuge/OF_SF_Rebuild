use super::*;
use serde::Deserialize;
use std::collections::BTreeSet;
use std::sync::OnceLock;
mod devices;
pub(super) use devices::device;
type Trigger = (u32, u32, Option<[f64; 3]>, f64, f64, [f64; 2]);
#[derive(Deserialize)]
struct Signals {
    mechanisms: Map<u32, Trigger>,
    dialogues: Map<u32, (u32, u32)>,
    step_rewards: Map<u32, u32>,
}
fn signals() -> &'static Signals {
    static SIGNALS: OnceLock<Signals> = OnceLock::new();
    SIGNALS.get_or_init(|| {
        serde_json::from_str(include_str!("../signals.json")).expect("checked story colliders")
    })
}
// NpcTalkReq carries the client's collider event but no position or frame.
// The last recorder sample can still be on the lower floor or above the
// landing. Check the horizontal distance to the rotated footprint, allowing
// at most one local marker range of movement since the previous sample.
fn near_footprint(x: f64, z: f64, cos: f64, sin: f64, half: f64, range: f64) -> bool {
    let dx = ((x * cos - z * sin).abs() - half).max(0.);
    let dz = ((x * sin + z * cos).abs() - half).max(0.);
    dx * dx + dz * dz <= range * range
}
fn in_entry(index: u32, map: u32, pos: pb::Vector3, range: f64) -> bool {
    let (x, y, z) = (
        pos.x as f64 / 100.,
        pos.y as f64 / 100.,
        pos.z as f64 / 100.,
    );
    match index {
        0 => {
            map == 9999
                && near_footprint(
                    x - 15.03,
                    z + 17.87,
                    0.58494,
                    (1. - 0.58494_f64.powi(2)).sqrt(),
                    2.,
                    range,
                )
        }
        1 => map == 1 && x.abs().max(y.abs()).max(z.abs()) <= 1500.,
        3 | 4 => {
            let (cx, cz, quat_y, quat_w) = if index == 3 {
                (-39.1841164, 34.4199982, 0.7171075, -0.6969626)
            } else {
                (-35.1500015, 14.8299999, 0.9998114, -0.01942035)
            };
            map == 1
                && near_footprint(
                    x - cx,
                    z - cz,
                    1. - 2. * quat_y * quat_y,
                    2. * quat_w * quat_y,
                    2.,
                    range,
                )
        }
        _ => false,
    }
}
fn in_field(t: &Trigger, pos: pb::Vector3, range: f64) -> bool {
    let Some([x, y, z]) = t.2 else { return true };
    let dy = f64::from(pos.y) / 100. - y;
    // Scene-wide triggers keep their original 3D bounds. For a local
    // landing, a stale Y indicates neither entry nor failure to enter.
    let local = t.3 < 1500. && range > 0.;
    near_footprint(
        f64::from(pos.x) / 100. - x,
        f64::from(pos.z) / 100. - z,
        t.5[0],
        t.5[1],
        t.3,
        if local { range } else { 0. },
    ) && if local {
        dy.abs() <= 1500.
    } else {
        dy >= -t.4 - 1. && dy <= t.4
    }
}

/// The client's quest_condition_set entries are alternatives. Every condition
/// inside the chosen set must be met. Missing / empty sets never count as wins.
fn satisfied(sets: &[Vec<u32>], q: &pb::Quest) -> bool {
    sets.iter().any(|set| {
        !set.is_empty()
            && set.iter().all(|id| {
                q.conditions
                    .iter()
                    .any(|c| c.condition_id == *id && c.status == 3)
            })
    })
}

#[test]
fn prologue_choice_requires_one_whole_nonempty_set() {
    let mut q = pb::Quest {
        conditions: vec![
            pb::Condition {
                condition_id: 11000531,
                status: 3,
                progress: 1,
            },
            pb::Condition {
                condition_id: 11000532,
                status: 1,
                progress: 0,
            },
        ],
        ..Default::default()
    };
    let alternatives = [vec![11000531], vec![11000532]];
    assert!(satisfied(&alternatives, &q));
    assert!(!satisfied(&[vec![], vec![11000531, 11000532]], &q));
    assert!(!satisfied(&[vec![11000531, 11000541]], &q));
    q.conditions[0].status = 1;
    assert!(!satisfied(&alternatives, &q));
    q.conditions[1].status = 3;
    assert!(satisfied(&alternatives, &q));
}

/// Only active quests consume the event. New steps can independently match
/// persistent facts, and the client sees each step's final state just once.
pub(super) async fn advance(
    tx: &mut Tx<'_>,
    p: &Peer,
    hits: &[u32],
    frames: &mut Frames,
) -> Result<bool> {
    advance_to(tx, p, hits, None, frames).await
}
pub(super) async fn advance_to(
    tx: &mut Tx<'_>,
    p: &Peer,
    hits: &[u32],
    value: Option<u32>,
    frames: &mut Frames,
) -> Result<bool> {
    let mut batch = Vec::new();
    let mut next = apply(tx, p, hits, value, frames, &mut batch).await?;
    while !next.is_empty() {
        let matched = previous(tx, i64::from(p.player.uid), &next).await?;
        if matched.is_empty() {
            break;
        }
        next = apply(tx, p, &matched, None, frames, &mut batch).await?;
    }
    if batch.is_empty() {
        return Ok(false);
    }
    frames.push(notice(batch));
    Ok(true)
}
async fn previous(tx: &mut Tx<'_>, uid: i64, quests: &[pb::Quest]) -> Result<Vec<u32>> {
    use config::Prior;
    let mut out = BTreeSet::new();
    for q in quests.iter().filter(|q| q.status == 1) {
        // A win recorded before the map assigned a side quest is not a new victory.
        if cfg().map_events.contains_key(&q.quest_id) {
            continue;
        }
        let Some(step) = cfg().steps.get(&q.quest_id) else {
            continue;
        };
        for &id in step.phases.iter().flatten() {
            let Some(prior) = cfg().prior.get(&id) else {
                continue;
            };
            // Absolute objectives are verified against the map in apply(), even
            // if an older journal saved a finished tracker on an active step.
            if !matches!(prior, Prior::SceneProgress(_))
                && !q.conditions.iter().any(|g| g.condition_id == id && g.status == 1)
            {
                continue;
            }
            let done=match prior{
                Prior::SceneProgress(_) => true,
                Prior::Dungeon(did)=>{
                    let bytes:Option<Vec<u8>>=sqlx::query_scalar("SELECT data FROM of_native_dungeons WHERE uid=$1 AND did=$2")
                        .bind(uid).bind(i64::from(*did)).fetch_optional(&mut **tx).await?;
                    bytes.as_deref().map(pb::DungeonData::decode).transpose()?.is_some_and(|d|d.finish_times>0)
                }
                Prior::Field(map,kind,key)=>sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM of_native_field_counters WHERE uid=$1 AND scene=$2 AND kind=$3 AND point=$4 AND count>0)")
                    .bind(uid).bind(i64::from(*map)).bind(*kind).bind(i64::from(*key)).fetch_one(&mut **tx).await?,
            };
            if done {
                out.insert(id);
            }
        }
    }
    Ok(out.into_iter().collect())
}
pub(in crate::story) async fn restore(
    pool: &PgPool,
    p: &Peer,
    d: &mut pb::QuestDetail,
) -> Result<()> {
    restore_progress(pool, p, d).await?;
    p.story_battle.load(&d.quests);
    p.story_battle.clear_events();
    p.story_battle.add_events(d.quests.iter().filter(|q| q.status == 1).map(|q| q.quest_id));
    Ok(())
}

async fn restore_progress(pool: &PgPool, p: &Peer, d: &mut pb::QuestDetail) -> Result<()> {
    let stranded = prologue::stranded(d);
    let active: Vec<_> = d
        .quests
        .iter()
        .filter(|q| {
            q.status == 1
                && (q.quest_id == 100032
                    || cfg().steps.get(&q.quest_id).is_some_and(|s| {
                        s.phases.iter().flatten().any(|id| cfg().prior.contains_key(id))
                    }))
        })
        .cloned()
        .collect();
    if active.is_empty() && stranded.is_none() {
        return Ok(());
    }
    let mut tx = store::lock(pool, p).await?;
    let uid = i64::from(p.player.uid);
    let mut frames = vec![];
    if let Some(q) = stranded {
        prologue::repair(&mut tx, p, q, &mut frames).await?;
    }
    if active.iter().any(|q| q.quest_id == 100032) {
        learned(&mut tx, p, &mut frames).await?;
    }
    let hits = previous(&mut tx, uid, &active).await?;
    advance(&mut tx, p, &hits, &mut frames).await?;
    tx.commit().await?;
    let mut live = Vec::new();
    for frame in frames {
        if frame.0 == 1718 {
            for q in pb::QuestNotice::decode(frame.2.as_slice())?.quests {
                if let Some(old) = d.quests.iter_mut().find(|old| old.quest_id == q.quest_id) {
                    *old = q;
                } else {
                    d.quests.push(q);
                }
            }
        } else {
            live.push(frame);
        }
    }
    send(p, live)?;
    Ok(())
}
async fn apply(
    tx: &mut Tx<'_>,
    p: &Peer,
    hits: &[u32],
    value: Option<u32>,
    frames: &mut Frames,
    batch: &mut Vec<pb::Quest>,
) -> Result<Vec<pb::Quest>> {
    let rule = cfg();
    let uid = i64::from(p.player.uid);
    let possible: BTreeSet<_> = hits
        .iter()
        .flat_map(|c| rule.by_condition.get(c).into_iter().flatten().copied())
        .filter(|q| !STEPS.contains(q))
        .collect();
    if possible.is_empty() {
        return Ok(vec![]);
    }
    let existing = store::quests(tx, uid, &possible.iter().copied().collect::<Vec<_>>()).await?;
    let mut changed = Vec::new();
    let mut successors = Vec::new();
    for (id, mut q) in existing {
        if q.status != 1 {
            continue;
        }
        let def = &rule.steps[&id];
        let mut adjusted = false;
        // Some old journals kept the active quest without its sole tracker.
        if q.conditions.is_empty() && def.phases.len() == 1 && def.phases[0].len() == 1
            && matches!(rule.prior.get(&def.phases[0][0]), Some(config::Prior::SceneProgress(_)))
        {
            q.conditions = fresh(id).context("missing scene objective")?.conditions;
        }
        for c in &mut q.conditions {
            if !hits.contains(&c.condition_id)
                || !def.phases.iter().any(|set| set.contains(&c.condition_id))
            {
                continue;
            }
            let target = rule.objectives.get(&c.condition_id).map_or(1, |a| a.count_param);
            let n = match rule.prior.get(&c.condition_id) {
                Some(config::Prior::SceneProgress(map)) => {
                    let progress = match value {
                        Some(current) => current,
                        None => regions::restored_progress(tx, uid, *map, target).await?,
                    };
                    // Reconcile a stalled step only with independent evidence.
                    if progress < target && (c.status != 1 || progress <= c.progress) {
                        continue;
                    }
                    progress.min(target)
                }
                _ if c.status == 1 && c.progress < target => c.progress + 1,
                _ => continue,
            };
            c.progress = n;
            if n == target {
                c.status = 3;
            }
            adjusted = true;
        }
        if !adjusted {
            continue;
        }
        let finished = satisfied(&def.phases, &q);
        if finished {
            let manual = rule.extra_ends.contains(&id)
                || rule.map_events.contains_key(&id)
                || (rule.commissions.contains_key(&id)
                    && def.limit_num == 1
                    && def.reward != 0
                    && !def.is_immed_reward);
            if manual {
                q.status = 2;
                if let Some(event) = rule.map_events.get(&id).filter(|e| e.hide_on_win) {
                    frames.push(native(
                        1582,
                        0,
                        pb::FlagUnLockRemoveNotice {
                            status: 1,
                            flag_ids: vec![event.flag],
                        },
                    ));
                }
            } else {
                q.status = 3;
                q.complete_count = q.complete_count.max(1);
                // Retire alternative trackers without fabricating their progress.
                for c in &mut q.conditions {
                    c.status = 3;
                }
            }
            if def.is_immed_reward
                && def.reward != 0
                && (signals().step_rewards.get(&id) == Some(&def.reward) || id == 100022)
            {
                let first=sqlx::query("INSERT INTO of_native_goal_claims VALUES($1,'story_step_reward',$2) ON CONFLICT DO NOTHING").bind(uid).bind(i64::from(id)).execute(&mut **tx).await?.rows_affected()>0;
                if first {
                    let (_, notices) = payout(tx, uid, def.reward, id != 100022).await?;
                    frames.extend(notices);
                }
            }
            if q.status == 3 {
                frames.extend(
                    economy::regular_record(
                        tx,
                        uid,
                        136,
                        1,
                        Some(id),
                        economy::steam(&p.resource_version, &p.client_version),
                    )
                    .await?,
                );
            }
            if def.new_type == 8 {
                frames.extend(
                    economy::prayer::record(tx, uid, 84, &[], 1)
                        .await?
                        .into_iter()
                        .map(|(n, b)| (n, 0, b)),
                );
            }
        }
        changed.push(q);
        if finished {
            let group = &rule.groups[&def.quest_group];
            if let Some(next) = group.windows(2).find(|w| w[0] == id).map(|w| w[1]) {
                if store::quests(tx, uid, &[next]).await?.is_empty() {
                    if let Some(q) = fresh(next) {
                        successors.push(q.clone());
                        changed.push(q);
                    }
                }
            }
        }
    }
    if changed.is_empty() {
        return Ok(vec![]);
    }
    store::save_quests(tx, uid, &changed).await?;
    if changed
        .iter()
        .any(|q| q.quest_id == 101011 && matches!(q.status, 2 | 3))
    {
        frames.extend(economy::prayer::unlock(tx, p).await?);
    }
    for q in changed {
        if let Some(old) = batch.iter_mut().find(|v| v.quest_id == q.quest_id) {
            *old = q;
        } else {
            batch.push(q);
        }
    }
    Ok(successors)
}
pub(super) async fn checked(
    tx: &mut Tx<'_>,
    p: &Peer,
    step: u32,
    condition: u32,
    frames: &mut Frames,
) -> Result<i32> {
    let uid = i64::from(p.player.uid);
    let Some(q) = store::quests(tx, uid, &[step]).await?.remove(&step) else {
        return Ok(3);
    };
    if q.status == 3
        || q.conditions
            .iter()
            .any(|c| c.condition_id == condition && c.status == 3)
    {
        return Ok(1);
    }
    Ok(if advance(tx, p, &[condition], frames).await? {
        1
    } else {
        3
    })
}
pub(in crate::story) async fn learned(
    tx: &mut Tx<'_>,
    p: &Peer,
    frames: &mut Frames,
) -> Result<()> {
    let uid = i64::from(p.player.uid);
    let qs = store::quests(tx, uid, &[100032, 100033]).await?;
    if qs.contains_key(&100033) || !qs.get(&100032).is_some_and(|q| q.status == 1) {
        return Ok(());
    }
    if super::super::badges::owned(tx, uid, 101000000).await? {
        advance(tx, p, &[11000321], frames).await?;
    }
    Ok(())
}
pub(super) async fn starter(
    tx: &mut Tx<'_>,
    scene: &Scene,
    p: &Peer,
    q: pb::NpcTalkReq,
    out: &mut Frames,
    after: &mut Frames,
) -> Result<i32> {
    let uid = i64::from(p.player.uid);
    if q.talk_type != 0 || !near(10005, scene, p) {
        return Ok(3);
    }
    let qs = store::quests(tx, uid, &[100031]).await?;
    let Some(goal) = qs
        .get(&100031)
        .and_then(|q| q.conditions.iter().find(|g| g.condition_id == 11000311))
    else {
        return Ok(3);
    };
    if !matches!(goal.status, 1 | 2 | 3) {
        return Ok(3);
    }
    if goal.status == 1 {
        advance(tx, p, &[11000311], out).await?;
    }
    learned(tx, p, out).await?;
    // A previously learned double jump skips the intermediate tree guide.
    // The original client consumes a single final version of each new step.
    let mut journal = Vec::<pb::Quest>::new();
    for (_, _, body) in out.iter().filter(|f| f.0 == 1718) {
        for q in pb::QuestNotice::decode(body.as_slice())?.quests {
            if let Some(old) = journal.iter_mut().find(|v| v.quest_id == q.quest_id) {
                *old = q;
            } else {
                journal.push(q);
            }
        }
    }
    out.retain(|f| f.0 != 1718);
    if !journal.is_empty() {
        out.push(notice(journal));
    }
    let first=sqlx::query("INSERT INTO of_native_goal_claims VALUES($1,'badge_starter',100031) ON CONFLICT DO NOTHING")
        .bind(uid).execute(&mut **tx).await?.rows_affected()==1;
    if first && !super::super::badges::owned(tx, uid, 100000008).await? {
        let empty: Option<bool> = sqlx::query_scalar(
            "SELECT cardinality(nodes)=0 FROM of_native_badge_pages WHERE uid=$1 AND page=1",
        )
        .bind(uid)
        .fetch_optional(&mut **tx)
        .await?;
        if empty == Some(true) {
            after.extend(
                economy::story_grant(tx, uid, &[(100000008, 1), (301, 1)], false)
                    .await?
                    .1,
            );
        }
    }
    super::super::badges::add_functions(tx, uid, vec![100000008], after).await?;
    Ok(1)
}
pub(super) async fn talk(
    tx: &mut Tx<'_>,
    scene: &Scene,
    p: &Peer,
    q: pb::NpcTalkReq,
    frames: &mut Frames,
) -> Result<i32> {
    let open = scene.dungeon(p).is_none();
    let id = q.id;
    if let Some((step, condition)) = match id {
        1000341 => Some((100034, 11000341)),
        1000351 => Some((100035, 11000351)),
        _ => None,
    } {
        if q.talk_type != 1 || !open || scene.location(p).map(|(map, _)| map) != Some(1) {
            return Ok(3);
        }
        let uid = i64::from(p.player.uid);
        let qs = store::quests(tx, uid, &[step - 1, step]).await?;
        if !qs.get(&(step - 1)).is_some_and(|v| v.status == 3) {
            return Ok(3);
        }
        let Some(current) = qs.get(&step) else {
            return Ok(3);
        };
        if current.status == 3 {
            return Ok(1);
        }
        // The jump trigger is detected by the client and can arrive before the
        // next movement report. NpcTalkReq carries no position for this event.
        if !super::super::badges::owned(tx, uid, 101000000).await? {
            return Ok(3);
        }
        return checked(tx, p, step, condition, frames).await;
    }
    let (map, _, raw, _) = scene.pose(p).context("missing player pose")?;
    let pos = pb::Vector3::decode(raw)?;
    let range = cfg()
        .mechanism_ranges
        .get(&(map, id))
        .copied()
        .unwrap_or_default();
    let entry = match id {
        1000211 => Some(0),
        1000221 => Some(1),
        1000241 => Some(3),
        1000251 => Some(4),
        _ => None,
    };
    if let Some(i) = entry {
        if !open || q.talk_type != 1 || !in_entry(i, map, pos, range) {
            return Ok(3);
        }
        let states = store::quests(tx, i64::from(p.player.uid), &[100013, 100020 + i]).await?;
        if !states.get(&100013).is_some_and(|q| q.status == 3)
            || (i > 0 && !states.get(&(100020 + i)).is_some_and(|q| q.status == 3))
        {
            return Ok(3);
        }
        let result = checked(tx, p, 100021 + i, 11000211 + 10 * i, frames).await?;
        if i == 1 && result == 1 {
            devices::advance_opened(tx, p, frames).await?
        }
        return Ok(result);
    }
    if (11000211..=11000261).contains(&id) && (id - 11000211) % 10 == 0 {
        return Ok(3);
    }
    if let Some(t) = signals().mechanisms.get(&id) {
        let trigger_map = if (100081..=100098).contains(&t.0) {
            9999
        } else {
            1
        };
        if !open || q.talk_type != 1 || map != trigger_map || !in_field(t, pos, range) {
            return Ok(3);
        }
        return checked(tx, p, t.0, t.1, frames).await;
    }
    if let Some(&(step, actor)) = signals().dialogues.get(&id) {
        if q.talk_type != 0 || !near(actor, scene, p) {
            return Ok(3);
        }
        return checked(tx, p, step, id, frames).await;
    }
    if cfg().special_dialogues.contains(&id) {
        if q.talk_type != 0 || !near(10006, scene, p) {
            return Ok(3);
        }
        let step = cfg().by_condition[&id][0];
        let group = &cfg().groups[&cfg().steps[&step].quest_group];
        let states = store::quests(tx, i64::from(p.player.uid), group).await?;
        let prior = group.iter().take_while(|&&n| n != step);
        if !prior
            .into_iter()
            .all(|k| states.get(k).is_some_and(|v| v.status == 3))
        {
            return Ok(3);
        }
        return checked(tx, p, step, id, frames).await;
    }
    if cfg().dialogue_aliases.contains(&id) {
        return Ok(3);
    }
    let hits = match q.talk_type {
        0 if cfg()
            .objectives
            .get(&id)
            .is_some_and(|g| g.new_achieve_condition == 37) =>
        {
            std::slice::from_ref(&id)
        }
        1 => cfg().mechanisms.get(&id).map_or(&[][..], Vec::as_slice),
        _ => &[],
    };
    advance(tx, p, hits, frames).await?;
    Ok(1)
}
pub(crate) async fn entered(
    db: &PgPool,
    scene: &Scene,
    p: &Peer,
    old: u32,
    map: u32,
) -> Result<()> {
    if scene.dungeon(p).is_some() {
        return Ok(());
    }
    let mut hits = if old != map {
        cfg().entries.get(&map).cloned().unwrap_or_default()
    } else {
        vec![]
    };
    hits.retain(|v| {
        !matches!(
            v,
            11000211 | 11000221 | 11000231 | 11000241 | 11000251 | 11000261
        )
    });
    if map == 9999 {
        hits.push(11000261);
    }
    let event_map = cfg().event_maps.get(&map).filter(|_| old != map);
    if hits.is_empty() && event_map.is_none() {
        return Ok(());
    }
    let mut tx = store::lock(db, p).await?;
    let mut out = vec![];
    let changed = advance(&mut tx, p, &hits, &mut out).await?;
    let assigned = if let Some(events) = event_map {
        map_events::visit(&mut tx, i64::from(p.player.uid), events, &mut out).await?
    } else {
        vec![]
    };
    let battle = if changed && map == 1 {
        Some(
            store::quests(&mut tx, i64::from(p.player.uid), &[100053, 100054, 100055])
                .await?
                .into_values()
                .collect::<Vec<_>>(),
        )
    } else {
        None
    };
    tx.commit().await?;
    if !assigned.is_empty() {
        p.story_battle.add_events(assigned.into_iter());
    }
    send(p, out)?;
    if let Some(quests) = battle {
        p.story_battle.load(&quests);
        if let Some((1, _, raw, _)) = scene.pose(p) {
            p.story_battle.moved(p, pb::Vector3::decode(raw)?)?;
        }
    }
    Ok(())
}
