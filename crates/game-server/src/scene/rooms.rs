//! A room lives while a session has reserved it, independently of temporary
//! handles held by broadcasts, timers or the federation scanner.
use super::*;
use std::collections::HashSet;

type Session = (u32, u64);

fn session(peer: &Peer) -> Session {
    (peer.player.uid, peer.generation)
}

#[derive(Default)]
struct Entry {
    room: RoomRef,
    sessions: HashSet<Session>,
}

pub(super) struct Index {
    entries: Shards<Key, Entry>,
    // Housing can prepare a room before the login cursor even exists.
    staged: Shards<Session, (Key, u32)>,
}

impl Index {
    pub(super) fn new() -> Self {
        Self {
            entries: std::array::from_fn(|_| Mutex::default()),
            staged: std::array::from_fn(|_| Mutex::default()),
        }
    }

    pub(super) fn keys_matching<'a>(
        &'a self,
        matches: impl Fn(Key) -> bool + 'a,
    ) -> impl Iterator<Item = Key> + 'a {
        // Release the registry lock before any membership lock is acquired.
        self.entries.iter().flat_map(move |shard| {
            shard
                .lock()
                .unwrap()
                .keys()
                .copied()
                .filter(|&key| matches(key))
                .collect::<Vec<_>>()
        })
    }

    fn reserve(&self, key: Key, peer: &Peer) -> RoomRef {
        let mut entries = self.entries[shard(key)].lock().unwrap();
        let entry = entries.entry(key).or_default();
        entry.sessions.insert(session(peer));
        entry.room.clone()
    }

    pub(super) fn release(&self, key: Key, peer: &Peer) {
        let mut entries = self.entries[shard(key)].lock().unwrap();
        if let Some(entry) = entries.get_mut(&key) {
            if entry.sessions.remove(&session(peer)) && entry.sessions.is_empty() {
                let removed = entries.remove(&key);
                drop(entries);
                drop(removed);
            }
        }
    }

    fn pending(&self, peer: &Peer) -> &Mutex<HashMap<Session, (Key, u32)>> {
        &self.staged[peer.player.uid as usize % self.staged.len()]
    }

    pub(super) fn cancel_stage(&self, peer: &Peer) {
        let pending = self.pending(peer).lock().unwrap().remove(&session(peer));
        if let Some((key, _)) = pending {
            self.release(key, peer);
        }
    }

    pub(super) fn enter(&self, key: Key, peer: &Peer) -> (RoomRef, Option<u32>) {
        let room = self.reserve(key, peer);
        let pending = self.pending(peer).lock().unwrap().remove(&session(peer));
        if let Some((previous, left)) = pending {
            if previous == key {
                return (room, Some(left));
            }
            self.release(previous, peer);
        }
        (room, None)
    }
}

impl Scene {
    pub(super) fn existing_room(&self, key: Key) -> Option<RoomRef> {
        self.rooms.entries[shard(key)]
            .lock()
            .unwrap()
            .get(&key)
            .map(|entry| entry.room.clone())
    }

    pub fn stage_house(&self, key: Key, peer: &Peer, data: pb::SceneData, left: u32) {
        let room = self.rooms.reserve(key, peer);
        // The housing gate serializes committed edits. Build before acquiring
        // the membership lock and retire the old maps after releasing it.
        let began = std::time::Instant::now();
        let next = Box::new(garden::Garden::stage(data));
        crate::network::perf::LAYOUT_PREPARE.record(began.elapsed());
        let previous = furniture_view::replace(&mut room.lock().unwrap(), key, next);
        drop(previous);
        if self.update_garden_likes(key, peer, left, None) {
            return;
        }
        let replaced = self
            .rooms
            .pending(peer)
            .lock()
            .unwrap()
            .insert(session(peer), (key, left));
        if let Some((previous, _)) = replaced.filter(|(old, _)| *old != key) {
            self.rooms.release(previous, peer);
        }
    }

    pub(crate) fn update_garden_likes(
        &self,
        key: Key,
        peer: &Peer,
        left: u32,
        total: Option<i64>,
    ) -> bool {
        let Ok(entry) = self.entry(peer) else {
            return false;
        };
        let mut cursor = entry.cursor.lock().unwrap();
        let Some((current, room)) = &cursor.location else {
            return false;
        };
        if *current != key {
            return false;
        }
        if let Some(total) = total {
            let mut room = room.lock().unwrap();
            if let Some(garden) = room.garden.as_mut() {
                garden.set_likes(total);
            }
        }
        cursor.like_budget = left;
        true
    }
}
