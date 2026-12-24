use super::*;

fn announce(room: &Room, event: pb::SceneSitChairRsp, include_rider: bool) {
    let notice =
        crate::network::Broadcast::new(1802, wire(event)).expect("server-encoded chair notice");
    let recipients = room.offer_team(0, (!include_rider).then_some(event.player_id), &notice);
    crate::telemetry::room_fanout(event.player_id, 1802, recipients);
}

pub(super) fn depart(room: &mut Room, uid: u32) {
    if let Some((chair_id, seat_id)) = room.members.get_mut(&uid).and_then(|m| m.seat.take()) {
        room.occupied_seats.remove(&(chair_id, seat_id));
        announce(
            room,
            pb::SceneSitChairRsp {
                status: 1,
                chair_id,
                seat_id,
                player_id: uid,
                is_sit: false,
            },
            true,
        );
    }
}

// Member.seat and occupied_seats change together under the same room lock.
// Look up only the controllers retired by this commit, even for a large layout.
pub(super) fn vacate(room: &mut Room, handles: &[i64]) {
    for &id in handles {
        let seats = (id, i32::MIN)..=(id, i32::MAX);
        while let Some((&loc, &uid)) = room.occupied_seats.range(seats.clone()).next() {
            if room.members.get(&uid).and_then(|m| m.seat) == Some(loc) {
                depart(room, uid);
            } else {
                room.occupied_seats.remove(&loc);
            }
        }
    }
}

impl Scene {
    pub fn seat_used(&self, key: Key, handle: i64, seat: i32) -> bool {
        self.existing_room(key).is_some_and(|r| {
            r.lock()
                .unwrap()
                .occupied_seats
                .contains_key(&(handle, seat))
        })
    }
    pub fn sit(&self, key: Key, peer: &Peer, event: &mut pb::SceneSitChairRsp) {
        let Some(room) = self.existing_room(key) else {
            event.status = 3;
            return;
        };
        let mut r = room.lock().unwrap();
        let uid = peer.player.uid;
        let Some(actor) = r
            .members
            .get(&uid)
            .filter(|m| m.peer.generation == peer.generation && m.peer.room_team() == 0)
        else {
            event.status = 3;
            return;
        };
        if !event.is_sit {
            let Some((id, seat)) = actor.seat else {
                return; // An earlier forced stand already cleared the seat.
            };
            // A client may echo the unsigned furniture ID on release.
            if seat != event.seat_id
                || (id != event.chair_id && !(id < 0 && id.checked_neg() == Some(event.chair_id)))
            {
                event.status = 3;
                return;
            }
            event.chair_id = id;
            r.members.get_mut(&uid).unwrap().seat = None;
            r.occupied_seats.remove(&(id, seat));
        } else {
            let loc = (event.chair_id, event.seat_id);
            if actor.seat == Some(loc) {
                return;
            }
            if actor.seat.is_some() || actor.mount.is_some() {
                event.status = 582;
                return;
            }
            if r.occupied_seats.contains_key(&loc) {
                event.status = 581;
                return;
            }
            r.occupied_seats.insert(loc, uid);
            r.members.get_mut(&uid).unwrap().seat = Some(loc);
        }
        announce(&r, *event, false);
    }
}
