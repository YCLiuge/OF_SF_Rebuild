//! Dry run only. A candidate has finished decoding before a previous offer
//! began. The writer separately checks actual FIFO adjacency per recipient.
//! No list of packet bodies, deferred publication, or change to the wire.
use super::*;
use std::{
    num::NonZeroU64,
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        LazyLock,
    },
    time::Instant,
};

const MAX_ROWS: usize = 4;
const MAX_BYTES: usize = 512;
static ENABLED: LazyLock<bool> =
    LazyLock::new(|| std::env::var_os("OFSF_MOVEMENT_PROBE").as_deref() == Some("1".as_ref()));
static NEXT: AtomicU64 = AtomicU64::new(1);

pub(crate) fn enabled() -> bool {
    *ENABLED
}

fn plain(bytes: &Bytes, lead: u32) -> bool {
    if bytes.len() > MAX_BYTES {
        return false;
    }
    let Ok(req) = pb::PlayerSceneRecordReq::decode(bytes.clone()) else {
        return false;
    };
    let Some(data) = &req.data else { return false };
    let [actor] = data.char_recorder_data_lst.as_slice() else {
        return false;
    };
    if actor.char_id != lead
        || !data.frame_data.is_empty()
        || !data.network_event.is_empty()
        || !data.pet_record_data_lst.is_empty()
    {
        return false;
    }
    let [frame] = actor.data_lst.as_slice() else {
        return false;
    };
    // Conservative whitelist. Refuse commands, mixed samples, stationary
    // refreshes, unknown tags and all non-canonical encodings.
    let movement = pb::SyncRecorderProperty {
        sync_type: 1,
        framestamp: frame.framestamp,
        pos: frame.pos,
        rot: frame.rot,
        anime_is_grounded: frame.anime_is_grounded,
        ..Default::default()
    };
    (actor.pos.is_some() || frame.pos.is_some() || actor.rot.is_some() || frame.rot.is_some())
        && *frame == movement
        && req.encode_to_vec().as_slice() == bytes.as_ref()
}

pub(super) fn ready(packet: &Packet, lead: u32, eligible: bool) -> Option<Instant> {
    (eligible && plain(&packet.body, lead)).then(Instant::now)
}

pub(in crate::scene) struct Window {
    token: NonZeroU64,
    visit: u64,
    cutoff: Instant,
    senders: [u32; MAX_ROWS],
    count: usize,
}

impl Window {
    fn begin(visit: u64, cutoff: Instant) -> Self {
        let token = NEXT.fetch_add(1, Relaxed);
        Self {
            token: NonZeroU64::new(token).unwrap_or(NonZeroU64::MAX),
            visit,
            cutoff,
            senders: [0; MAX_ROWS],
            count: 0,
        }
    }

    fn fits(&self, visit: u64, uid: u32, ready: Instant) -> bool {
        self.visit == visit
            && ready < self.cutoff
            && self.count < MAX_ROWS
            && !self.senders[..self.count].contains(&uid)
    }

    fn insert(&mut self, uid: u32) {
        self.senders[self.count] = uid;
        self.count += 1;
    }
}

pub(super) fn observe(room: &mut Room, uid: u32, ready: Option<Instant>) -> Option<NonZeroU64> {
    let Some(ready) = ready else {
        room.movement_window = None;
        return None;
    };
    // Use visit (including departures and actor replacements), not the
    // join-only revision used by stationary suppression.
    let visit = room.history.visit_revision();
    let window = room
        .movement_window
        .get_or_insert_with(|| Box::new(Window::begin(visit, Instant::now())));
    if window.count != 0 && !window.fits(visit, uid, ready) {
        **window = Window::begin(visit, Instant::now());
    }
    crate::network::movement_ready(window.count > 0);
    window.insert(uid);
    Some(window.token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn window_never_waits_or_crosses_visits_or_duplicate_senders() {
        let now = Instant::now();
        let before = now - Duration::from_millis(1);
        let mut window = Window::begin(71, now);
        window.insert(1);
        assert!(window.fits(71, 2, before));
        assert!(!window.fits(71, 1, before));
        assert!(!window.fits(72, 2, before));
        assert!(!window.fits(71, 2, now));
        for uid in 2..=4 {
            window.insert(uid);
        }
        assert!(!window.fits(71, 5, before));
        let mut room = Room::default();
        let t = observe(&mut room, 1, Some(before)).unwrap();
        assert_eq!(Some(t), observe(&mut room, 2, Some(before)));
        room.history.record(2, false);
        assert_ne!(Some(t), observe(&mut room, 3, Some(before)));
        observe(&mut room, 4, None);
        assert!(room.movement_window.is_none());
    }

    #[test]
    fn opaque_actions_pets_and_stationary_rows_are_barriers() {
        let mut data = pb::PlayerRecorderData {
            char_recorder_data_lst: vec![pb::CharacterRecorderData {
                char_id: 101001,
                pos: Some(Default::default()),
                data_lst: vec![pb::SyncRecorderProperty {
                    sync_type: 1,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let encode = |data: &pb::PlayerRecorderData| {
            wire(pb::PlayerSceneRecordReq {
                data: Some(data.clone()),
            })
        };
        assert!(plain(&encode(&data), 101001));
        assert!(!plain(&encode(&data), 101002));
        let mut unknown = encode(&data).to_vec();
        unknown.extend([0xf8, 0x01, 0x01]);
        assert!(!plain(&unknown.into(), 101001));
        data.pet_record_data_lst.push(Default::default());
        assert!(!plain(&encode(&data), 101001));
        data.pet_record_data_lst.clear();
        data.char_recorder_data_lst[0].data_lst[0].is_static = true;
        assert!(!plain(&encode(&data), 101001));
        data.char_recorder_data_lst[0].data_lst[0].is_static = false;
        data.char_recorder_data_lst[0].data_lst[0].force_move = true;
        assert!(!plain(&encode(&data), 101001));
        data.char_recorder_data_lst[0].data_lst[0].sync_type = 2;
        assert!(!plain(&encode(&data), 101001));
    }
}
