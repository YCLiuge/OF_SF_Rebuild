//! Unity can discard live presence while loading SceneData. Keep one bounded
//! room journal, not a copy of every actor (or every UID) for each newcomer.
use super::*;
use std::time::{Duration, Instant};

const HISTORY: usize = 32_768;
const EARLY: Duration = Duration::from_secs(3);
const LATE: Duration = Duration::from_secs(18);
const LOAD_WINDOW: Duration = Duration::from_secs(120);

#[derive(Default)]
pub(super) struct History {
    revision: u64,
    audience: u64,
    visit: u64,
    events: VecDeque<(u32, bool)>,
}

impl History {
    pub(super) fn visit_revision(&self) -> u64 {
        self.visit
    }

    pub(super) fn audience_revision(&self) -> u64 {
        self.audience
    }

    // Called only for transitions into and out of the public audience, under
    // the same lock as the membership change and the immediate notification.
    pub(super) fn record(&mut self, uid: u32, entered: bool) -> u64 {
        // Only a new viewer needs the next copy of every stationary pose.
        // Keep departures in the journal for clients still loading the scene.
        if entered {
            self.audience += 1;
        }
        self.append(uid, entered)
    }

    // An actor with a changed model must be reconstructed by viewers who
    // missed the team notice. This does not invalidate any other idle pose.
    pub(super) fn replace_actor(&mut self, uid: u32) -> u64 {
        self.append(uid, false)
    }

    // A paused viewer can miss a team switch without a membership change.
    // Rotate only the roster key, leaving live fanout and the load log alone.
    pub(super) fn renew_visit(&mut self) -> u64 {
        self.visit += 1;
        self.visit
    }

    fn append(&mut self, uid: u32, entered: bool) -> u64 {
        if self.events.len() == HISTORY {
            self.events.pop_front();
        }
        self.revision += 1;
        self.events.push_back((uid, entered));
        self.renew_visit()
    }
}

pub(super) struct Loading {
    since: u64,
    started: Instant,
    retries: u8,
    early_lead: bool,
    remote: Option<Arc<federation::RemoteView>>,
}

impl Loading {
    pub(super) fn begin(room: &Room) -> Box<Self> {
        Box::new(Self {
            since: room.history.revision,
            started: Instant::now(),
            retries: 0,
            early_lead: false,
            remote: room.remote.clone(),
        })
    }

    fn replay(&self, room: &Room, peer: &Peer) -> io::Result<()> {
        let log = &room.history;
        let count = log.revision - self.since;
        let recover_all = peer.recover_initial_roster;
        if count != 0 || recover_all {
            let mut changed = BTreeMap::new();
            for &(uid, entered) in log.events.iter().rev().take(count as usize) {
                if uid != peer.player.uid {
                    // Any missed departure invalidates the old Unity entity,
                    // even when the same connection has returned to this room.
                    *changed.entry(uid).or_insert(false) |= !entered;
                }
            }
            let removed = changed
                .iter()
                .filter(|(_, left)| **left)
                .map(|(&uid, _)| presence_data(uid, pb::SceneActionType::Leave as i32, None));
            let mounted = passengers::vehicle_items(room);
            let restored = crate::profile::roster::restored(&peer.resource_version);
            let explorer = crate::profile::roster::explorer_enabled(&peer.resource_version);
            let enter = |m: &Member| {
                let actor = projected_actor(m, &mounted, restored, explorer);
                presence_data(
                    m.peer.player.uid,
                    pb::SceneActionType::Enter as i32,
                    Some(actor),
                )
            };
            if recover_all {
                // A stationary player already present at 1016 may have no
                // journal entry at all. Project the *current* audience and
                // send only to this loading socket, after any stale leaves.
                let added = room.audience(0, Some(peer.player.uid)).map(enter);
                send_presence(peer, removed.chain(added))?;
            } else {
                let added = changed
                    .keys()
                    .filter_map(|uid| room.members.get(uid))
                    .filter(|member| member.peer.room_team() == 0)
                    .map(enter);
                send_presence(peer, removed.chain(added))?;
            }
        }
        if recover_all {
            federation::RemoteView::restore(self.remote.as_deref(), room.remote.as_deref(), peer);
        } else {
            federation::RemoteView::resume(self.remote.as_deref(), room.remote.as_deref(), peer);
        }
        Ok(())
    }
}

impl Cursor {
    // Remote visitors have no native scene snapshot. Hold them until the
    // client has signalled readiness or the idle-roster retry has run.
    pub(super) fn partner_phase(&self) -> u8 {
        let Some(load) = self.loading.take() else { return 3 };
        let phase = load.retries;
        self.loading.set(Some(load));
        phase
    }

    fn reconcile(
        &self,
        load: Box<Loading>,
        room: &Room,
        key: Key,
        peer: &Peer,
        keep: bool,
    ) -> io::Result<()> {
        // A very slow client may outlive the journal. Only a fresh snapshot
        // can then clear every departed player. It installs its own marker.
        let log = &room.history;
        if log.revision - load.since > log.events.len() as u64 {
            return send_snapshot(room, key, peer, self);
        }
        load.replay(room, peer)?;
        if keep {
            self.loading.set(Some(load));
        }
        Ok(())
    }

    pub(super) fn ready(&self, room: &Room, key: Key, peer: &Peer) -> io::Result<()> {
        let Some(mut load) = self.loading.take() else {
            return Ok(());
        };
        // On Android the recorder can start before the scene handler has
        // attached. Never replay on every frame. Keep one delayed chance
        // for an early lead, even when the player stops moving afterwards.
        let early = peer.recover_initial_roster && load.started.elapsed() < EARLY;
        if early && load.early_lead {
            self.loading.set(Some(load));
            return Ok(());
        }
        load.early_lead = early;
        self.reconcile(load, room, key, peer, early)
    }

    // Stationary clients may never send a recorder. Neither ping is proof
    // that Unity has finished loading, so keep the original snapshot watermark.
    pub(super) fn retry_loading(&self, peer: &Peer, now: Instant) -> io::Result<()> {
        let Some(mut load) = self.loading.take() else {
            return Ok(());
        };
        let elapsed = now.saturating_duration_since(load.started);
        // Do not pin a federation snapshot or replay hours of membership
        // churn when a player who has been idle finally starts to move.
        if elapsed >= LOAD_WINDOW && load.retries == 2 {
            return Ok(());
        }
        let due = if elapsed >= LATE {
            2
        } else if elapsed >= EARLY {
            1
        } else {
            0
        };
        if load.retries < due {
            let (key, room) = self.location.as_ref().ok_or_else(gone)?;
            let room = room.lock().unwrap();
            load.retries = due;
            let keep = !load.early_lead;
            return self.reconcile(load, &room, *key, peer, keep);
        }
        self.loading.set(Some(load));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::tests::{drain, peer};

    #[test]
    fn loading_replays_a_missed_departure_without_a_new_viewer() {
        let scene = Scene::new();
        let (other, _other_out) = peer(1000001, 1, 1);
        let (viewer, mut out) = peer(1000002, 2, 1);
        scene.join(&other).unwrap();
        scene.join(&viewer).unwrap();
        scene.leave(&other);
        drain(&mut out); // Unity discarded the live departure during loading.

        let entry = scene.entry(&viewer).unwrap();
        let cursor = entry.cursor.lock().unwrap();
        let (key, room) = cursor.location.as_ref().unwrap();
        cursor.ready(&room.lock().unwrap(), *key, &viewer).unwrap();
        let replay = drain(&mut out);
        assert_eq!(replay.len(), 1);
        assert_eq!(replay[0].msg_id, 1208);
        let notice = pb::ServerSceneSyncDataNotice::decode(replay[0].body.clone()).unwrap();
        let leave = pb::SceneActionType::Leave as i32;
        assert_eq!(notice.data, [presence_data(other.player.uid, leave, None)]);
    }

    #[test]
    fn idle_clients_release_their_watermark_after_the_loading_window() {
        let scene = Scene::new();
        let (viewer, mut out) = peer(1000001, 1, 1);
        let (other, _other_out) = peer(1000002, 2, 1);
        scene.join(&viewer).unwrap();
        let entry = scene.entry(&viewer).unwrap();
        let now = Instant::now();
        {
            let cursor = entry.cursor.lock().unwrap();
            cursor.retry_loading(&viewer, now + LATE).unwrap();
            cursor.retry_loading(&viewer, now + LOAD_WINDOW).unwrap();
        }
        scene.join(&other).unwrap();
        drain(&mut out);
        let cursor = entry.cursor.lock().unwrap();
        let (key, room) = cursor.location.as_ref().unwrap();
        cursor.ready(&room.lock().unwrap(), *key, &viewer).unwrap();
        assert!(drain(&mut out).is_empty());
    }

    #[test]
    fn overflow_refreshes_once_and_installs_a_new_watermark() {
        let scene = Scene::new();
        let (viewer, mut out) = peer(1000001, 1, 1);
        scene.join(&viewer).unwrap();
        drain(&mut out);
        let entry = scene.entry(&viewer).unwrap();
        let cursor = entry.cursor.lock().unwrap();
        let (key, room) = cursor.location.as_ref().unwrap();
        let mut room = room.lock().unwrap();
        for i in 0..=HISTORY {
            room.history.record(1000002, i % 2 != 0);
        }
        assert_eq!(room.history.events.len(), HISTORY);
        cursor.ready(&room, *key, &viewer).unwrap();
        assert_eq!(
            drain(&mut out).iter().map(|p| p.msg_id).collect::<Vec<_>>(),
            [1016]
        );
        cursor.ready(&room, *key, &viewer).unwrap();
        assert!(drain(&mut out).is_empty());
    }
}
