//! "Danger is work too" has one objective with two alternative routes.
//! The battle flag is private to the player and only exists during that step.
use super::*;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

const STEP: u32 = 100053;
const RETREAT: u32 = 100054;
pub(super) const GATHER: u32 = 1000532;
pub(crate) const BATTLE: u32 = 110210;
const FLAG: u32 = 11021;

/// Older journals could persist a completed route but never start the retreat.
/// Never infer a win from accepting the quest or from entering the plaza.
pub(super) fn stranded(detail: &pb::QuestDetail) -> Option<&pb::Quest> {
    if detail
        .chapters
        .iter()
        .any(|c| c.rewarded_story_ids.contains(&1000005))
        || detail
            .quests
            .iter()
            .any(|q| matches!(q.quest_id, RETREAT | 100055))
        || !detail
            .quests
            .iter()
            .any(|q| q.quest_id == 100052 && q.status == 3)
    {
        return None;
    }
    detail.quests.iter().find(|q| {
        q.quest_id == STEP
            && matches!(q.status, 1..=3)
            && q.conditions.iter().any(|c| {
                matches!(c.condition_id, 11000531 | 11000532)
                    && matches!(c.status, 2 | 3)
                    && c.progress >= 1
            })
    })
}

pub(super) async fn repair(
    tx: &mut Tx<'_>,
    p: &Peer,
    old: &pb::Quest,
    frames: &mut Frames,
) -> Result<()> {
    let uid = i64::from(p.player.uid);
    let saved = store::quests(tx, uid, &[STEP, RETREAT, 100055]).await?;
    if saved.len() != 1 || saved.get(&STEP) != Some(old) {
        return Ok(());
    }
    let mut done = old.clone();
    done.status = 3;
    done.complete_count = done.complete_count.max(1);
    for c in &mut done.conditions {
        c.status = 3;
    }
    let changed = vec![done, fresh(RETREAT).context("missing retreat objective")?];
    store::save_quests(tx, uid, &changed).await?;
    // No step reward. An already finished step must not count as a second event.
    if old.status == 1 && old.complete_count == 0 {
        frames.extend(
            economy::regular_record(
                tx,
                uid,
                136,
                1,
                Some(STEP),
                economy::steam(&p.resource_version, &p.client_version),
            )
            .await?,
        );
    }
    frames.push(notice(changed));
    Ok(())
}

const INACTIVE: u8 = 0;
const TRACKING: u8 = 1;
const VISIBLE: u8 = 2;

/// A peer's ordered session owns the transitions. Movement never queries SQL.
#[derive(Default)]
pub(crate) struct Battle(
    AtomicU8,
    // Only active event markers, keyed by map and battle ID. The player
    // session updates this projection after the journal transaction commits.
    std::sync::Mutex<Map<u32, Map<u32, u32>>>,
);

// SceneBattle001 / 常规战_11021 / DisplayRoot / 触发碰撞, in centimetres.
// Quest resource 1000531 hands off between the long-range tracker and the
// nearby scene marker at 3 m (approach) and 4 m (departure).
const APPROACH: f64 = 300. * 300.;
const DEPART: f64 = 400. * 400.;

fn distance_squared(pos: pb::Vector3) -> f64 {
    let dx = f64::from(pos.x) + 4025.384;
    let dy = f64::from(pos.y) + 39.010;
    let dz = f64::from(pos.z) + 4958.279;
    dx * dx + dy * dy + dz * dz
}

impl Battle {
    pub(super) fn add_events(&self, ids: impl Iterator<Item = u32>) {
        let mut events = self.1.lock().unwrap();
        for id in ids {
            if let Some(e) = cfg().map_events.get(&id) {
                events.entry(e.scene).or_default().insert(e.point, e.flag);
            }
        }
    }

    pub(crate) fn event_flags(&self, scene: u32, flags: &mut Vec<u32>) {
        if let Some(active) = self.1.lock().unwrap().get(&scene) {
            flags.extend(active.values().copied());
        }
    }

    pub(crate) fn event_won(&self, scene: u32, point: u32) {
        if let Some(active) = self.1.lock().unwrap().get_mut(&scene) {
            active.remove(&point);
        }
    }

    pub(crate) fn clear_events(&self) {
        self.1.lock().unwrap().clear();
    }

    pub(super) fn load(&self, quests: &[pb::Quest]) {
        let pending = quests.iter().any(|q| q.quest_id == STEP && q.status == 1)
            && !quests
                .iter()
                .any(|q| matches!(q.quest_id, RETREAT | 100055));
        self.0
            .store(if pending { TRACKING } else { INACTIVE }, Relaxed);
    }

    pub(crate) fn snapshot(&self, flags: &mut Vec<u32>, pos: Option<pb::Vector3>) {
        let mut state = self.0.load(Relaxed);
        if state != INACTIVE {
            state = if pos.is_some_and(|v| distance_squared(v) <= APPROACH) {
                VISIBLE
            } else {
                TRACKING
            };
            self.0.store(state, Relaxed);
        }
        if state != VISIBLE {
            flags.retain(|&id| id != FLAG);
        }
    }

    pub(crate) fn moved(&self, p: &Peer, pos: pb::Vector3) -> std::io::Result<()> {
        match self.0.load(Relaxed) {
            TRACKING if distance_squared(pos) <= APPROACH => {
                self.0.store(VISIBLE, Relaxed);
                send(
                    p,
                    vec![native(
                        1580,
                        0,
                        pb::FlagUnlockAddNotice {
                            status: 1,
                            flag_ids: vec![FLAG],
                        },
                    )],
                )
            }
            VISIBLE
                if distance_squared(pos) > DEPART
                    && !p
                        .active_flag
                        .lock()
                        .unwrap()
                        .is_some_and(|(_, _, id)| id == BATTLE) =>
            {
                self.hide(p, TRACKING)
            }
            _ => Ok(()),
        }
    }

    pub(crate) fn finish(&self, p: &Peer) -> std::io::Result<()> {
        self.hide(p, INACTIVE)
    }

    fn hide(&self, p: &Peer, next: u8) -> std::io::Result<()> {
        if self.0.swap(next, Relaxed) == VISIBLE {
            send(
                p,
                vec![native(
                    1582,
                    0,
                    pb::FlagUnLockRemoveNotice {
                        status: 1,
                        flag_ids: vec![FLAG],
                    },
                )],
            )?;
        }
        Ok(())
    }

    pub(crate) fn can_start(&self, scene: &Scene, p: &Peer) -> bool {
        // The 1.8 m client interaction sphere may be entered before the next
        // movement batch. Allow the last sample anywhere in the visible band.
        self.0.load(Relaxed) == VISIBLE
            && scene.pose(p).is_some_and(|(map, _, raw, _)| {
                map == 1
                    && pb::Vector3::decode(raw).is_ok_and(|pos| distance_squared(pos) <= DEPART)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quest(quest_id: u32, status: i32) -> pb::Quest {
        pb::Quest {
            quest_id,
            status,
            ..Default::default()
        }
    }

    #[test]
    fn stranded_requires_evidence_and_never_reopens_a_later_step_or_claim() {
        let mut d = pb::QuestDetail::default();
        d.quests.push(quest(100052, 3));
        let mut branch = quest(STEP, 1);
        branch.conditions.push(pb::Condition {
            condition_id: 11000532,
            progress: 0,
            status: 1,
        });
        d.quests.push(branch);
        assert!(stranded(&d).is_none());
        d.quests[1].conditions[0].status = 3;
        assert!(stranded(&d).is_none());
        d.quests[1].conditions[0].progress = 1;
        assert!(stranded(&d).is_some());
        d.quests.push(quest(RETREAT, 1));
        assert!(stranded(&d).is_none());
        d.quests.pop();
        d.chapters.push(pb::Chapter {
            chapter_id: 10000,
            rewarded_story_ids: vec![1000005],
            ..Default::default()
        });
        assert!(stranded(&d).is_none());
    }

    #[test]
    fn scene_snapshot_uses_the_current_player_and_position() {
        let battle = Battle::default();
        let flags = |pos| {
            let mut flags = vec![11020, FLAG, 11022];
            battle.snapshot(&mut flags, pos);
            flags
        };
        let center = pb::Vector3 {
            x: -4025,
            y: -39,
            z: -4958,
            ..Default::default()
        };
        assert_eq!(flags(Some(center)), [11020, 11022]);
        battle.load(&[quest(STEP, 1)]);
        assert_eq!(flags(None), [11020, 11022]);
        assert_eq!(flags(Some(center)), [11020, FLAG, 11022]);
        assert_eq!(
            flags(Some(pb::Vector3 { y: 500, ..center })),
            [11020, 11022]
        );
        battle.load(&[quest(STEP, 3), quest(RETREAT, 1)]);
        assert_eq!(flags(Some(center)), [11020, 11022]);
    }
}
