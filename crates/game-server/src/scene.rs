//! Room membership and ordered native fanout. Registry locks only locate room/session
//! objects. Each room serializes membership snapshots and nonblocking output offers.
pub(crate) mod actions;
mod beacons;
pub(crate) use beacons::beacon_view;
mod chairs;
mod chat;
mod emotes;
mod fanout;
pub(crate) mod federation;
pub(crate) mod partners;
mod furniture_view;
mod garden;
pub(crate) use garden::stats as garden_stats;
pub(crate) mod gomoku;
mod instance;
mod loading;
mod actor;
mod membership;
mod online;
mod pose;
pub(crate) use pose::Pose;
mod presence;
mod round;
mod snapshot;
use membership::spawn;
use presence::{presence, presence_data, publish_actor, publish_departure, send_presence};
use snapshot::{projected_actor, send_snapshot};
mod messages;
mod mod_view;
pub(crate) use mod_view::{ModAuthority, ModFeed, ModKey, ModScope};
mod movement;
pub(crate) use movement::observation::enabled as movement_observation;
mod passengers;
mod rooms;
mod public_roster;
use public_roster::PublicRoster;
mod starter;
mod store;
mod weather;
pub use store::ChatStore;
#[cfg(test)]
mod tests;

use crate::{network::Peer, proto as pb, wire::Packet};
use prost::{bytes::Bytes, Message};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    io,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

type Key = (u32, u32);
pub(crate) fn public_channel(channel: u32) -> bool {
    let r = crate::management::rules::active();
    (r.public_min..=r.public_max).contains(&channel)
}
fn world_channel(channel: u32) -> bool {
    let r = crate::management::rules::active();
    (r.world_min..=r.world_max).contains(&channel)
}
pub struct IntroSource(Option<i32>, Option<Vec<u8>>, Vec<Vec<u8>>);
impl From<(Option<i32>, Option<Vec<u8>>, Vec<Vec<u8>>)> for IntroSource {
    fn from(v: (Option<i32>, Option<Vec<u8>>, Vec<Vec<u8>>)) -> Self {
        Self(v.0, v.1, v.2)
    }
}
impl From<(Option<i32>, Option<Vec<u8>>)> for IntroSource {
    fn from(value: (Option<i32>, Option<Vec<u8>>)) -> Self {
        Self(value.0, value.1, vec![])
    }
}
impl From<Option<i32>> for IntroSource {
    fn from(value: Option<i32>) -> Self {
        Self(value, None, vec![])
    }
}
type RoomRef = Arc<Mutex<Room>>;
// A public channel can be recreated after its last native player leaves.
// Keep only an identity, never a reservation or a live room.
#[derive(Clone)]
pub(crate) struct DeckPlaza(std::sync::Weak<Mutex<Room>>);
impl PartialEq for DeckPlaza {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}
type Shards<K, V> = [Mutex<HashMap<K, V>>; 64];

struct Member {
    peer: Peer,
    mod_generation: u64,
    public_visit: u64,
    restored: bool,
    seat: Option<(i64, i32)>,
    mount: Option<passengers::Mount>,
    last_record: Option<movement::LastRecord>,
    view: pb::ScenePlayer,
}
#[derive(Default)]
struct Room {
    history: loading::History,
    movement_window: Option<Box<movement::observation::Window>>,
    remote: Option<Arc<federation::RemoteView>>,
    round_sessions: std::sync::Weak<Vec<(u32, u64)>>,
    mod_journal: Option<mod_view::Journal<of_mod_protocol::extension::MemberChanged>>,
    actions: actions::RoomActions,
    passengers: usize,
    occupied_seats: BTreeMap<(i64, i32), u32>,
    boards: HashMap<i64, gomoku::Board>,
    members: BTreeMap<u32, Member>,
    garden: Option<Box<garden::Garden>>,
    furniture_revision: Arc<()>,
    furniture_notices: u64,
    beacons: BTreeMap<u32, beacons::Beacon>,
}
struct Cursor {
    // Replaced whenever the client receives a fresh SceneData snapshot.
    loading: std::cell::Cell<Option<Box<loading::Loading>>>,
    snapshot_tod: std::cell::Cell<u32>,
    paused_public: std::cell::Cell<Option<Box<PublicRoster>>>,
    // This allowance belongs to the visitor, including while temporarily
    // detached from this garden for a private dungeon.
    like_budget: u32,
    deposit_after_transfer: bool,
    hud: Hud,
    instance: Option<instance::Visit>,
    boss_return: Option<Box<instance::BossReturn>>,
    dungeons: BTreeMap<u32, pb::DungeonData>,
    location: Option<(Key, RoomRef)>,
    world: u32,
    room_access: u64,
    world_access: u64,
    mod_consent: Option<mod_view::Consent>,
    intro_device: Option<i32>,
    intro_overlay: pb::SceneData,
    moon_notice_day: Option<i64>,
}
impl Cursor {
    fn refresh_moons(&mut self, peer: &Peer, day: i64) -> io::Result<()> {
        let (id, packet, body) = crate::economy::permanent::moon_refresh_notice();
        peer.send(id, packet, body.into())?;
        self.moon_notice_day = Some(day);
        Ok(())
    }
}
#[derive(Default)]
struct Hud {
    tutorial: bool,
    awaiting_collection: bool,
    furniture: bool,
    replay_on_ping: bool,
    sent_posters: crate::profile::SentPosters,
}
impl Hud {
    fn collection(&mut self) -> (bool, Option<crate::profile::SentPosters>) {
        let ready = std::mem::take(&mut self.awaiting_collection);
        self.replay_on_ping |= ready && self.furniture;
        let sent = (ready && !self.furniture).then(|| std::mem::take(&mut self.sent_posters));
        (self.tutorial, sent)
    }
    fn ping(&mut self) -> (bool, Option<crate::profile::SentPosters>) {
        let unlock = std::mem::take(&mut self.furniture);
        let sent = std::mem::take(&mut self.replay_on_ping)
            .then(|| std::mem::take(&mut self.sent_posters));
        (unlock, sent)
    }
}
struct Connection {
    generation: u64,
    // A transfer writes directly to SQL, independently of the periodic scan.
    checkpoint_dirty: std::sync::atomic::AtomicBool,
    peer: Peer,
    cursor: Mutex<Cursor>,
}
#[derive(Default)]
struct ChatChannel {
    members: HashMap<u32, Peer>,
    history: VecDeque<pb::ChatMsgData>,
    restored: bool,
    mod_journal: Option<mod_view::Journal<of_mod_protocol::extension::PublicChatCommitted>>,
}

pub struct Scene {
    pub(crate) partners: partners::Hub,
    federation_range: std::sync::OnceLock<(u32, u32)>,
    players: Shards<u32, Arc<Connection>>,
    rooms: rooms::Index,
    world: Shards<u32, Arc<Mutex<ChatChannel>>>,
    nearby: Shards<Key, Arc<Mutex<ChatChannel>>>,
    mod_state: std::sync::OnceLock<Arc<ModAuthority>>,
}

fn wire(msg: impl Message) -> Bytes {
    msg.encode_to_vec().into()
}
fn bad(e: prost::DecodeError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e)
}
fn gone() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotConnected,
        "role has not entered this realm",
    )
}
fn millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
fn game_time() -> i64 {
    21600 + millis() / 20
}
pub(crate) fn tod() -> u32 {
    (game_time() % 86400) as u32
}
fn shard(key: Key) -> usize {
    (key.0.wrapping_mul(31) ^ key.1) as usize % 64
}
fn offer(peer: &Peer, msg: u32, body: &Bytes) {
    // The peer's queue handles its own pressure. One invalid scene publication
    // must not end the sessions of the players who were meant to receive it.
    let _ = peer.send(msg, 0, body.clone());
}
impl Scene {
    pub fn new() -> Self {
        Self {
            partners: partners::Hub::default(),
            federation_range: std::sync::OnceLock::new(),
            players: std::array::from_fn(|_| Mutex::default()),
            rooms: rooms::Index::new(),
            world: std::array::from_fn(|_| Mutex::default()),
            nearby: std::array::from_fn(|_| Mutex::default()),
            mod_state: std::sync::OnceLock::new(),
        }
    }
    fn entry(&self, peer: &Peer) -> io::Result<Arc<Connection>> {
        self.players[peer.player.uid as usize % 64]
            .lock()
            .unwrap()
            .get(&peer.player.uid)
            .filter(|c| c.generation == peer.generation)
            .cloned()
            .ok_or_else(gone)
    }
    pub fn start_hud(&self, peer: &Peer, tutorial: bool, sent_posters: crate::profile::SentPosters) -> io::Result<()> {
        self.entry(peer)?.cursor.lock().unwrap().hud = Hud {
            tutorial,
            awaiting_collection: true,
            furniture: !tutorial,
            replay_on_ping: false,
            sent_posters,
        };
        Ok(())
    }
    pub fn plaza_hud(&self, peer: &Peer) {
        if let Ok(e) = self.entry(peer) {
            let mut cursor = e.cursor.lock().unwrap();
            if cursor.hud.tutorial {
                cursor.hud.tutorial = false;
                cursor.hud.furniture = true;
            }
        }
    }
    pub fn collection_view(&self, peer: &Peer) -> (bool, Option<crate::profile::SentPosters>) {
        let Ok(e) = self.entry(peer) else {
            return (false, None);
        };
        let mut cursor = e.cursor.lock().unwrap();
        cursor.hud.collection()
    }
    pub fn ping_hud(&self, peer: &Peer) -> io::Result<(bool, Option<crate::profile::SentPosters>)> {
        let Ok(e) = self.entry(peer) else {
            return Ok((false, None));
        };
        let mut cursor = e.cursor.lock().unwrap();
        cursor.retry_loading(peer, std::time::Instant::now())?;
        if peer.room_team() == 0
            && cursor.instance.is_none()
            && cursor.location.as_ref().is_some_and(|(key, _)| {
                crate::economy::permanent::moon_scene_has_collectibles(key.0)
            })
        {
            let day = crate::economy::game_day::today();
            if cursor.moon_notice_day != Some(day) {
                cursor.refresh_moons(peer, day)?;
            }
        }
        Ok(cursor.hud.ping())
    }
    pub fn remember_intro_device(&self, peer: &Peer, state: i32) -> io::Result<()> {
        self.entry(peer)?.cursor.lock().unwrap().intro_device = Some(state);
        Ok(())
    }
    pub fn remember_intro_overlay(&self, peer: &Peer, overlay: pb::SceneData) -> io::Result<()> {
        self.entry(peer)?.cursor.lock().unwrap().intro_overlay = overlay;
        Ok(())
    }
    pub fn take_plaza_deposit(&self, p: &Peer) -> bool {
        self.entry(p)
            .is_ok_and(|e| std::mem::take(&mut e.cursor.lock().unwrap().deposit_after_transfer))
    }
    pub fn publish_room(&self, key: Key, id: u32, body: Bytes, except: Option<u32>) {
        let Some(room) = self.existing_room(key) else { return };
        let Ok(notice) = crate::network::Broadcast::new(id, body) else { return };
        let mut room = room.lock().unwrap();
        let recipients = room.offer_team(0, except, &notice);
        // A viewer can enter a round after the edit, before this offer.
        // Count the broadcast even if every public recipient is away.
        if matches!(id, 1696 | 1698 | 2614 | 2628 | 2750) {
            room.furniture_notices = room.furniture_notices.wrapping_add(1);
        }
        crate::telemetry::room_fanout(key.1, id, recipients);
    }
    pub(crate) fn publish_wish_beacon(&self, key: Key, notice: pb::PlaceMoonSpotNotice) {
        let Some(room) = self.existing_room(key) else {
            return;
        };
        let Ok(frame) = crate::network::Broadcast::new(2746, wire(notice)) else {
            return;
        };
        let mut recipients = 0;
        // A private dungeon detaches its player from the indexed scene room.
        // The membership lock orders publication against scene and team moves.
        for member in room.lock().unwrap().members.values() {
            if member.peer.room_team() == 0 {
                frame.offer(&member.peer);
                recipients += 1;
            }
        }
        crate::telemetry::room_fanout(key.1, 2746, recipients);
    }
    pub fn handle(&self, peer: &Peer, packet: &Packet) -> io::Result<bool> {
        match packet.msg_id {
            1007 => {
                crate::network::pong(peer, packet)?;
            }
            1201 => self.transfer(peer, packet)?,
            1203 => self.record(peer, packet)?,
            2307 => weather::forecast(peer, packet)?,
            _ => return Ok(false),
        }
        Ok(true)
    }
}
