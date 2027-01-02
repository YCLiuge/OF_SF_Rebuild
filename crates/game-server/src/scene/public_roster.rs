use super::*;

// A round suspends public presence without loading a new public scene. Keep
// just a visibility bit per session; simultaneous entrants share the sorted
// session keys and immutable federation view, never copies of player data.
#[derive(Default)]
pub(super) struct PublicRoster {
    sessions: Arc<Vec<(u32, u64)>>,
    visible: Vec<u64>,
    remote: Option<Arc<federation::RemoteView>>,
    furniture_revision: Option<Arc<()>>,
    // Captured on public departure only. A full snapshot during the round
    // already contains any edits still waiting for their observer notices.
    furniture_notices: Option<u64>,
}
impl PublicRoster {
    pub(super) fn capture(room: &mut Room, uid: u32) -> Box<Self> {
        let keys = room.members.iter().map(|(&id, m)| (id, m.public_visit));
        let sessions = match room.round_sessions.upgrade() {
            Some(old)
                if old.len() == room.members.len() && old.iter().copied().eq(keys.clone()) =>
            {
                old
            }
            _ => {
                let sessions = Arc::new(keys.collect());
                room.round_sessions = Arc::downgrade(&sessions);
                sessions
            }
        };
        let mut visible = vec![0; sessions.len().div_ceil(64)];
        for (i, m) in room.members.values().enumerate() {
            if m.peer.player.uid != uid && m.peer.room_team() == 0 {
                visible[i / 64] |= 1 << (i % 64);
            }
        }
        Box::new(Self {
            sessions,
            visible,
            remote: room.remote.clone(),
            furniture_revision: Some(room.furniture_revision.clone()),
            furniture_notices: Some(room.furniture_notices),
        })
    }

    // A 1016 received inside a round replaces the old channel's layout and
    // clears its public roster. Only changes after this snapshot need repair.
    pub(super) fn after_snapshot(room: &Room) -> Box<Self> {
        Box::new(Self {
            furniture_revision: Some(room.furniture_revision.clone()),
            ..Self::default()
        })
    }

    pub(super) fn missed_furniture(&self, room: &Room) -> bool {
        self.furniture_revision
            .as_ref()
            .is_some_and(|old| !Arc::ptr_eq(old, &room.furniture_revision))
            || self
                .furniture_notices
                .is_some_and(|n| n != room.furniture_notices)
    }

    fn seen(&self, index: usize) -> bool {
        self.visible[index / 64] & (1 << (index % 64)) != 0
    }

    pub(super) fn resume(&self, room: &Room, peer: &Peer) -> io::Result<()> {
        let removed = self
            .sessions
            .iter()
            .enumerate()
            .filter_map(|(i, &(id, visit))| {
                (self.seen(i)
                    && !room.members.get(&id).is_some_and(|m| {
                        m.public_visit == visit && m.peer.room_team() == 0
                    }))
                .then(|| presence_data(id, pb::SceneActionType::Leave as i32, None))
            });
        let restored = crate::profile::roster::restored(&peer.resource_version);
        let explorer = crate::profile::roster::explorer_enabled(&peer.resource_version);
        let mounted = passengers::vehicle_items(room);
        let added = room.audience(0, Some(peer.player.uid)).filter_map(|m| {
            let id = m.peer.player.uid;
            let key = (id, m.public_visit);
            if self
                .sessions
                .binary_search(&key)
                .is_ok_and(|i| self.seen(i))
            {
                return None;
            }
            let actor = projected_actor(m, &mounted, restored, explorer);
            Some(presence_data(
                id,
                pb::SceneActionType::Enter as i32,
                Some(actor),
            ))
        });
        // A channel round trip can reuse a connection. Remove its old visit before ENTER.
        send_presence(peer, removed.chain(added))?;
        federation::RemoteView::resume(self.remote.as_deref(), room.remote.as_deref(), peer);
        Ok(())
    }
}
