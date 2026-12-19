//! A captain creates a local carry prop keyed by their player ID. Other
//! players join and report readiness using the team ID of the placed beacon.
//! Keep the canonical team ID internally and project the local prop only at
//! the scene boundary. The actor and everyone else each see one object.
use super::{pb, wire, Arc, Peer, Scene};
use crate::network::Broadcast;

pub(super) struct Beacon {
    captain: u32,
    state: Arc<pb::MpBeacon>,
}

pub(crate) fn beacon_view(mut state: pb::MpBeacon, captain: u32, viewer: u32) -> pb::MpBeacon {
    if captain == viewer {
        state.owner_id = crate::identities::wire_id(viewer);
    }
    state
}

impl Beacon {
    pub(super) fn view(&self, viewer: u32) -> pb::MpBeacon {
        beacon_view((*self.state).clone(), self.captain, viewer)
    }

    fn notice(&self, viewer: u32) -> std::io::Result<Broadcast> {
        let state = self.view(viewer);
        let id = state.owner_id;
        let item = if state.status == 0 {
            pb::MpBeacon::default()
        } else {
            state
        };
        Broadcast::new(
            2424,
            wire(pb::SceneMpBeaconNotice {
                status: 1,
                beacons: [(id, item)].into(),
            }),
        )
    }
}

impl Scene {
    pub(crate) fn publish_beacon(&self, captain: u32, state: Arc<pb::MpBeacon>) {
        let key = (state.scene_id, state.channel_label);
        let team = state.owner_id;
        let Some(handle) = self.existing_room(key) else {
            return;
        };
        let beacon = Beacon { captain, state };
        // Encoding and player-ID projection do not hold the room lock.
        let (Ok(shared), Ok(own)) = (beacon.notice(0), beacon.notice(captain)) else {
            return;
        };
        let mut room = handle.lock().unwrap();
        if beacon.state.status == 0 {
            room.beacons.remove(&team);
        } else {
            room.beacons.insert(team, beacon);
        }
        for (&uid, member) in &room.members {
            let frame = if uid == captain { &own } else { &shared };
            frame.offer(&member.peer);
        }
        crate::telemetry::room_fanout(key.1, 2424, room.members.len());
    }

    /// Check room, incarnation and coordinates in one read. Do not clone a
    /// player's character, equipment and profile to calculate one distance.
    pub(crate) fn beacon_pose(
        &self,
        p: &Peer,
        b: &pb::MpBeacon,
    ) -> Option<(pb::Vector3, Option<pb::Vector3>)> {
        let e = self.entry(p).ok()?;
        let cursor = e.cursor.lock().unwrap();
        let (key, room) = cursor.location.as_ref()?;
        if *key != (b.scene_id, b.channel_label) || cursor.instance.is_some() {
            return None;
        }
        let room = room.lock().unwrap();
        let actor = room.members.get(&p.player.uid)?;
        if actor.peer.generation != p.generation {
            return None;
        }
        let lead = actor.view.team.as_ref()?.char1.as_ref()?;
        Some((lead.pos?, lead.rot))
    }
}
