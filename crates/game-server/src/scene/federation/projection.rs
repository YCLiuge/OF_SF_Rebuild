//! Share unchanged per-source room slices between polls and local scene resets.
use super::{
    actor::{Actor, Frames, Updates, View},
    Key,
};
use crate::network::Peer;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, OnceLock},
};

type Slices = BTreeMap<Key, Arc<View>>;
pub(super) type Groups = BTreeMap<String, Group>;
pub(super) type Rooms = Arc<BTreeMap<Key, Arc<RemoteView>>>;

#[derive(Clone)]
pub(super) struct Group {
    pub revision: u64,
    pub rooms: Arc<Slices>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto as pb;

    fn source(node: u32, z: i32) -> Vec<Actor> {
        (0..500)
            .map(|i| {
                let lead = pb::SceneCharacter {
                    char_id: 101001,
                    pos: Some(pb::Vector3 {
                        z: if i == 19 { z } else { 0 },
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                Actor::capture(
                    35000000 + node * 1000 + i,
                    (9999, 1 + i % 50),
                    "player",
                    &lead,
                )
            })
            .collect()
    }

    #[test]
    fn restore_recreates_stationary_and_moving_guests_after_missed_initial_data() {
        use crate::scene::tests::{drain, peer};
        use prost::Message;

        let key = (9999, 20);
        let (viewer, mut out) = peer(1000001, 1, key.1);
        let build = |z, count| {
            let guests = source(1, z)
                .into_iter()
                .filter(|a| a.room == key)
                .take(count)
                .collect();
            Groups::from([("other".to_owned(), Group::new(1, guests, None))])
        };
        let first = build(10, 3);
        let old = update(&Groups::new(), &first, &Rooms::default());
        let mut after = build(20, 2);
        after.get_mut("other").unwrap().revision = 2;
        let latest = update(&first, &after, &old);
        let old = Some(old[&key].as_ref());
        let latest = Some(latest[&key].as_ref());
        let decode = |packet: crate::wire::Packet| {
            assert_eq!((packet.msg_id, packet.packet_id), (1208, 0));
            pb::ServerSceneSyncDataNotice::decode(packet.body).unwrap().data
        };
        RemoteView::restore(old, old, &viewer);
        let mut initial = drain(&mut out).into_iter().map(decode);
        assert_eq!(initial.next().unwrap().len(), 3);
        assert!(initial.next().is_none());
        RemoteView::restore(old, latest, &viewer);
        let mut repaired = drain(&mut out).into_iter().map(decode);
        let exits = repaired.next().unwrap();
        assert_eq!(exits.len(), 1);
        assert_eq!(exits[0].player_id, 35001119);
        assert_eq!(exits[0].server_data[0].action_type, pb::SceneActionType::Leave as i32);
        let enters = repaired.next().unwrap();
        assert_eq!(enters.len(), 2);
        for (row, (uid, z)) in enters.into_iter().zip([(35001019, 20), (35001069, 0)]) {
            assert_eq!(row.player_id, uid);
            let data = row.server_data.into_iter().next().unwrap();
            assert_eq!(data.action_type, pb::SceneActionType::Enter as i32);
            let lead = data.player.unwrap().team.unwrap().char1.unwrap();
            assert_eq!(lead.pos.unwrap().z, z);
        }
        assert!(repaired.next().is_none());
    }

    #[test]
    fn one_move_shares_other_49_rooms_and_19_sources_across_a_10000_actor_projection() {
        let before: Groups = (0..20)
            .map(|n| (n.to_string(), Group::new(1, source(n, 0), None)))
            .collect();
        let old = update(&Groups::new(), &before, &Rooms::default());
        let mut after = before.clone();
        after.insert("3".into(), Group::new(2, source(3, 70), before.get("3")));
        let new = update(&before, &after, &old);
        let dirty = (9999, 20);
        assert_eq!(new.len(), 50);
        for key in new.keys() {
            assert_eq!(Arc::ptr_eq(&new[key], &old[key]), *key != dirty);
        }
        for (name, view) in &new[&dirty].sources {
            assert_eq!(Arc::ptr_eq(view, &old[&dirty].sources[name]), name != "3");
        }
        assert_eq!(frames(Some(&old[&dirty]), Some(&new[&dirty])).len(), 1);
        assert!(Arc::ptr_eq(&new, &update(&after, &after, &new)));
    }
}
impl Group {
    pub fn new(revision: u64, actors: Vec<Actor>, previous: Option<&Group>) -> Self {
        let mut slices: BTreeMap<Key, Vec<Actor>> = BTreeMap::new();
        for actor in actors {
            slices.entry(actor.room).or_default().push(actor);
        }
        let rooms = slices
            .into_iter()
            .map(|(key, view)| {
                let same = previous.and_then(|old| old.rooms.get(&key)).filter(|old| {
                    old.len() == view.len() && view.iter().all(|a| old.get(&a.uid) == Some(a))
                });
                (
                    key,
                    same.cloned().unwrap_or_else(|| {
                        Arc::new(view.into_iter().map(|a| (a.uid, a)).collect())
                    }),
                )
            })
            .collect();
        Self {
            revision,
            rooms: Arc::new(rooms),
        }
    }
}

pub(in crate::scene) struct RemoteView {
    sources: BTreeMap<String, Arc<View>>,
    enters: OnceLock<Frames>,
}

impl RemoteView {
    pub(in crate::scene) fn enter(&self, peer: &Peer) {
        self.enters.get_or_init(|| frames(None, Some(self)))
            .offer(peer, crate::profile::roster::restored(&peer.resource_version));
    }

    pub(in crate::scene) fn resume(previous: Option<&Self>, current: Option<&Self>, peer: &Peer) {
        match (previous, current) {
            (None, None) => {}
            (None, Some(view)) => view.enter(peer),
            (Some(a), Some(b)) if std::ptr::eq(a, b) => {}
            _ => frames(previous, current).offer(
                peer,
                crate::profile::roster::restored(&peer.resource_version),
            ),
        }
    }

    pub(in crate::scene) fn restore(previous: Option<&Self>, current: Option<&Self>, peer: &Peer) {
        // Retire old visits before reusing the cached current ENTER batches.
        // A movement delta alone cannot create an absent remote character.
        if let Some(old) = previous.filter(|a| current.is_none_or(|b| !std::ptr::eq(*a, b))) {
            let empty = View::new();
            let mut removed = Updates::default();
            for (name, actors) in &old.sources {
                let now = current.and_then(|v| v.sources.get(name));
                if now.is_none_or(|after| !Arc::ptr_eq(actors, after)) {
                    removed.before_restore(actors, now.map_or(&empty, Arc::as_ref));
                }
            }
            removed.frames().offer(peer, crate::profile::roster::restored(&peer.resource_version));
        }
        if let Some(view) = current {
            view.enter(peer);
        }
    }
}

pub(super) fn frames(before: Option<&RemoteView>, after: Option<&RemoteView>) -> Frames {
    let mut changes = Updates::default();
    let empty = View::new();
    if let Some(before) = before {
        for (source, view) in &before.sources {
            if after.is_none_or(|after| !after.sources.contains_key(source)) {
                changes.compare(view, &empty);
            }
        }
    }
    if let Some(after) = after {
        for (source, view) in &after.sources {
            let previous = before.and_then(|b| b.sources.get(source));
            if previous.is_none_or(|old| !Arc::ptr_eq(old, view)) {
                changes.compare(previous.map_or(&empty, |old| old.as_ref()), view);
            }
        }
    }
    changes.frames()
}

pub(super) fn update(before: &Groups, after: &Groups, last: &Rooms) -> Rooms {
    let mut dirty = BTreeSet::new();
    for (source, group) in before {
        if !after.contains_key(source) {
            dirty.extend(group.rooms.keys().copied());
        }
    }
    for (source, group) in after {
        let previous = before.get(source);
        if previous.is_some_and(|g| Arc::ptr_eq(&g.rooms, &group.rooms)) {
            continue;
        }
        if let Some(previous) = previous {
            dirty.extend(
                previous
                    .rooms
                    .keys()
                    .filter(|k| !group.rooms.contains_key(k))
                    .copied(),
            );
        }
        dirty.extend(
            group
                .rooms
                .iter()
                .filter(|(key, view)| {
                    previous
                        .and_then(|g| g.rooms.get(key))
                        .is_none_or(|v| !Arc::ptr_eq(v, view))
                })
                .map(|(k, _)| *k),
        );
    }
    if dirty.is_empty() {
        return last.clone();
    }
    let mut rooms = last.as_ref().clone();
    for key in dirty {
        let sources: BTreeMap<_, _> = after
            .iter()
            .filter_map(|(name, group)| Some((name.clone(), group.rooms.get(&key)?.clone())))
            .collect();
        if sources.is_empty() {
            rooms.remove(&key);
        } else {
            rooms.insert(
                key,
                Arc::new(RemoteView {
                    sources,
                    enters: OnceLock::new(),
                }),
            );
        }
    }
    Arc::new(rooms)
}
