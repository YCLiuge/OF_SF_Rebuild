use super::{actor::Actor, owner::MAX_ACTORS, Key};
use crate::proto as pb;
use std::{
    collections::{btree_map::Entry, BTreeMap, BTreeSet},
    sync::Arc,
};

/// One scheduler owns this table. Scanning a stationary avatar only updates its
/// visit stamp, without constructing an actor, copying its name or serializing a row.
#[derive(Default)]
pub(super) struct Roster {
    rows: BTreeMap<u32, (u64, Actor)>,
    scan: u64,
    seen: usize,
    changed: bool,
    membership_changed: bool,
    pub version: u64,
    pub rooms: Arc<BTreeSet<Key>>,
}
impl Roster {
    pub fn start_scan(&mut self) {
        self.scan += 1;
        self.seen = 0;
        self.changed = false;
        self.membership_changed = false;
    }
    pub fn over_limit(&self) -> bool {
        self.seen > MAX_ACTORS
    }
    pub fn actors(&self) -> impl ExactSizeIterator<Item = &Actor> {
        self.rows.values().map(|(_, a)| a)
    }

    pub fn observe(&mut self, room: Key, player: &pb::ScenePlayer) {
        let Some(lead) = player
            .team
            .as_ref()
            .and_then(|t| t.char1.as_ref())
            .filter(|c| c.char_id != 0)
        else {
            return;
        };
        let uid = crate::identities::wire_id(player.player_id);
        match self.rows.entry(uid) {
            Entry::Occupied(mut entry) => {
                let (stamp, actor) = entry.get_mut();
                // A player can switch rooms during capture. Publish the last observation only.
                if *stamp != self.scan {
                    self.seen += 1;
                    *stamp = self.scan;
                }
                self.membership_changed |= actor.room != room;
                self.changed |= actor.refresh(room, &player.player_name, lead);
            }
            Entry::Vacant(entry) => {
                self.seen += 1;
                entry.insert((
                    self.scan,
                    Actor::capture(uid, room, &player.player_name, lead),
                ));
                self.changed = true;
                self.membership_changed = true;
            }
        }
    }

    pub fn finish_scan(&mut self) {
        if self.rows.len() != self.seen {
            self.rows.retain(|_, (stamp, _)| *stamp == self.scan);
            self.changed = true;
            self.membership_changed = true;
        }
        if self.changed {
            self.version += 1;
        }
        if self.membership_changed {
            let rooms = self.actors().map(|a| a.room).collect();
            if self.rooms.as_ref() != &rooms {
                self.rooms = Arc::new(rooms);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stationary_poll_keeps_version_and_projection_overload_recovers_at_512() {
        let mut roster = Roster::default();
        let mut player = pb::ScenePlayer {
            player_name: "native".into(),
            team: Some(pb::SceneTeam {
                char1: Some(pb::SceneCharacter {
                    char_id: 101001,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        fn scan(roster: &mut Roster, player: &mut pb::ScenePlayer, count: u32) {
            roster.start_scan();
            for i in 0..count {
                if roster.over_limit() {
                    break;
                }
                player.player_id = 35000000 + i;
                roster.observe((9999, 1), player);
            }
            roster.finish_scan();
        }
        scan(&mut roster, &mut player, 10000);
        assert_eq!(roster.actors().len(), 513);
        assert!(roster.over_limit());
        scan(&mut roster, &mut player, 512);
        assert!(!roster.over_limit());
        assert_eq!(roster.actors().len(), 512);
        let version = roster.version;
        let rooms = roster.rooms.clone();
        scan(&mut roster, &mut player, 512);
        assert_eq!(roster.version, version);
        assert!(Arc::ptr_eq(&rooms, &roster.rooms));
        roster.start_scan();
        roster.observe((9999, 1), &player);
        roster.observe((9999, 2), &player);
        roster.finish_scan();
        assert_eq!(roster.actors().len(), 1);
        assert_eq!(roster.actors().next().unwrap().room, (9999, 2));
    }
}
