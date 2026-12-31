use super::*;
use std::collections::{BTreeMap, HashSet};

const FASHION_BASE: i64 = 100_000_000_000;
const PELVIS: i64 = 22;
pub(super) fn owner(handle: i64) -> Option<u32> {
    let n = handle.checked_sub(FASHION_BASE)?;
    (n > 0 && n % 1000 == PELVIS)
        .then(|| u32::try_from(n / 1000).ok())
        .flatten()
        .filter(|v| *v != 0)
}
fn handle(uid: u32) -> i64 {
    FASHION_BASE + i64::from(uid) * 1000 + PELVIS
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Support {
    Fashion,
    Vehicle,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Mount {
    kind: Support,
    pub(super) owner: u32,
    seat: i32,
    slot: u32,
    item: u32,
}
impl Mount {
    fn event(self, rider: u32, sitting: bool) -> (u32, Bytes) {
        match self.kind {
            Support::Fashion => (
                1802,
                wire(pb::SceneSitChairRsp {
                    status: 1,
                    player_id: rider,
                    chair_id: handle(self.owner),
                    seat_id: self.seat,
                    is_sit: sitting,
                }),
            ),
            Support::Vehicle => (
                2766,
                wire(pb::SceneSitVehicleRsp {
                    status: 1,
                    player_id: rider,
                    chair_id: self.owner,
                    seat_id: self.seat,
                    is_sit: sitting,
                }),
            ),
        }
    }
    fn announce(self, room: &Room, rider: u32, sitting: bool, echo: bool) {
        let (id, body) = self.event(rider, sitting);
        let event =
            crate::network::Broadcast::new(id, body).expect("server-encoded passenger event");
        room.offer_team(0, (!echo).then_some(rider), &event);
    }
}
fn equipment(member: &Member, kind: Support) -> Option<u32> {
    let actor = member.view.team.as_ref()?.char1.as_ref()?;
    match kind {
        Support::Fashion => Some(actor.outfit_preset.as_ref()?.pend_pelvis),
        Support::Vehicle => Some(actor.character_appearance.as_ref()?.vehicle_instance_id),
    }
    .filter(|n| *n != 0)
}
fn release(room: &mut Room, deletions: Vec<u32>) {
    for rider in deletions {
        if let Some(m) = room.members.get_mut(&rider).and_then(|m| m.mount.take()) {
            room.passengers -= 1;
            m.announce(room, rider, false, true)
        }
    }
}
pub(super) fn depart(room: &mut Room, uid: u32) {
    if room.passengers == 0 {
        return;
    }
    let deletions = room
        .members
        .iter()
        .filter(|(&id, m)| m.mount.is_some_and(|m| id == uid || m.owner == uid))
        .map(|(&id, _)| id)
        .collect();
    release(room, deletions)
}
pub(super) fn refresh(room: &mut Room, uid: u32) {
    if room.passengers == 0 {
        return;
    }
    let Some(owner) = room.members.get(&uid) else {
        return;
    };
    let deletions = room
        .members
        .iter()
        .filter(|(_, p)| {
            p.mount
                .is_some_and(|m| m.owner == uid && equipment(owner, m.kind) != Some(m.slot))
        })
        .map(|(&id, _)| id)
        .collect();
    release(room, deletions)
}
fn public_riders(room: &Room) -> impl Iterator<Item = (u32, Mount)> + '_ {
    room.audience(0, None).filter_map(|member| {
        let seat = member.mount?;
        let owner = room.members.get(&seat.owner)?;
        (owner.peer.room_team() == 0).then_some((member.peer.player.uid, seat))
    })
}
pub(super) fn vehicle_items(room: &Room) -> HashMap<u32, u32> {
    if room.passengers == 0 {
        return HashMap::new();
    }
    public_riders(room)
        .filter(|(_, seat)| seat.kind == Support::Vehicle)
        .map(|(_, seat)| (seat.owner, seat.item))
        .collect()
}
pub(super) fn snapshot(room: &Room, team: u32, data: &mut pb::SceneData) -> HashMap<u32, u32> {
    // Chairs, outfit supports and vehicles belong to the public scene only.
    if team != 0 {
        return HashMap::new();
    }
    data.chair_info_list
        .extend(room.audience(0, None).filter_map(|m| {
            m.seat.map(|(chair_id, seat_id)| pb::ChairInfo {
                chair_id,
                seat_id,
                player_id: m.peer.player.uid,
            })
        }));
    if room.passengers == 0 {
        return HashMap::new();
    }
    let mut fashion = BTreeMap::new();
    let mut mounted = HashMap::new();
    let mut vehicles = BTreeMap::<u32, pb::VehicleInfo>::new();
    for (uid, seat) in public_riders(room) {
        match seat.kind {
            Support::Vehicle => {
                mounted.insert(seat.owner, seat.item);
                vehicles
                    .entry(seat.owner)
                    .or_insert_with(|| pb::VehicleInfo {
                        chair_id: seat.owner,
                        ..Default::default()
                    })
                    .seat_info
                    .insert(seat.seat, uid);
            }
            Support::Fashion => {
                fashion.insert(seat.owner, uid);
            }
        }
    }
    if !fashion.is_empty() {
        let riders: HashSet<_> = fashion.values().copied().collect();
        for (&root, _) in fashion.iter().filter(|(id, _)| !riders.contains(id)) {
            let mut support = root;
            while let Some(&rider) = fashion.get(&support) {
                data.chair_info_list.push(pb::ChairInfo {
                    chair_id: handle(support),
                    seat_id: 0,
                    player_id: rider,
                });
                support = rider;
            }
        }
    }
    data.vehicle_info_list.extend(vehicles.into_values());
    mounted
}
impl Scene {
    pub fn fashion_owner(handle: i64) -> Option<u32> {
        owner(handle)
    }
    pub fn support_slot(&self, key: Key, uid: u32, vehicle: bool) -> Option<u32> {
        let room = self.existing_room(key)?;
        let r = room.lock().unwrap();
        equipment(
            r.members.get(&uid).filter(|m| m.peer.room_team() == 0)?,
            if vehicle {
                Support::Vehicle
            } else {
                Support::Fashion
            },
        )
    }
    #[cfg(test)]
    pub fn on_support(&self, key: Key, uid: u32) -> bool {
        self.existing_room(key).is_some_and(|r| {
            r.lock()
                .unwrap()
                .members
                .get(&uid)
                .is_some_and(|m| m.mount.is_some())
        })
    }
    pub fn passenger(
        &self,
        key: Key,
        p: &Peer,
        owner: u32,
        seat: i32,
        sitting: bool,
        vehicle: bool,
        equipped: Option<(u32, u32)>,
    ) -> (i32, i32) {
        let kind = if vehicle {
            Support::Vehicle
        } else {
            Support::Fashion
        };
        let uid = p.player.uid;
        let Some(room) = self.existing_room(key) else {
            return (583, seat);
        };
        let mut r = room.lock().unwrap();
        let Some(rider) = r
            .members
            .get(&uid)
            .filter(|m| m.peer.generation == p.generation)
        else {
            return (583, seat);
        };
        if p.room_team() != 0
            || r.members
                .get(&owner)
                .is_some_and(|m| m.peer.room_team() != 0)
        {
            return (583, seat);
        }
        if !sitting {
            let Some(previous) = rider.mount.filter(|m| m.kind == kind && m.owner == owner) else {
                return (583, seat);
            };
            r.members.get_mut(&uid).unwrap().mount = None;
            r.passengers -= 1;
            previous.announce(&r, uid, false, false);
            return (1, previous.seat);
        }
        if !vehicle && seat != 0 {
            return (3, seat);
        }
        if rider.seat.is_some()
            || rider
                .mount
                .is_some_and(|m| m.kind != kind || m.owner != owner || m.seat != seat)
        {
            return (582, seat);
        }
        let Some((slot, item)) = equipped else {
            return (583, seat);
        };
        if r.members.get(&owner).and_then(|m| equipment(m, kind)) != Some(slot) {
            return (583, seat);
        }
        if vehicle && !(0..2).contains(&seat) {
            return (3, seat);
        }
        if rider.mount.is_some() {
            return (1, seat);
        }
        if r.members.values().any(|m| {
            m.mount
                .is_some_and(|m| m.kind == kind && m.owner == owner && m.seat == seat)
        }) {
            return (581, seat);
        }
        if !vehicle || owner != uid {
            let mut node = owner;
            loop {
                if node == uid {
                    return (1726, seat);
                }
                match r.members.get(&node).and_then(|m| m.mount) {
                    Some(s) if s.owner != node => node = s.owner,
                    _ => break,
                }
            }
        }
        let m = Mount {
            kind,
            owner,
            seat,
            slot,
            item,
        };
        r.members.get_mut(&uid).unwrap().mount = Some(m);
        r.passengers += 1;
        m.announce(&r, uid, true, false);
        (1, seat)
    }
}
