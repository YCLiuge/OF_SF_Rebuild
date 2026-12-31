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
pub(crate) mod gomoku;
mod instance;
mod loading;
mod messages;
mod mod_view;
pub(crate) use mod_view::{ModAuthority, ModFeed, ModKey, ModScope};
mod movement;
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
enum RoundChange<'a> {
    Native,
    EnterDeck { channel: u32, consent: u64, plaza: &'a DeckPlaza },
    LeaveDeck { room: u32 },
}
#[derive(Default)]
struct Room {
    history: loading::History,
    remote: Option<Arc<federation::RemoteView>>,
    round_sessions: std::sync::Weak<Vec<(u32, u64)>>,
    mod_journal: Option<mod_view::Journal<of_mod_protocol::extension::MemberChanged>>,
    actions: actions::RoomActions,
    passengers: usize,
    occupied_seats: BTreeMap<(i64, i32), u32>,
    boards: HashMap<i64, gomoku::Board>,
    members: BTreeMap<u32, Member>,
    garden: Option<Box<pb::SceneData>>,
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
fn presence_data(uid: u32, kind: i32, actor: Option<pb::ScenePlayer>) -> pb::ServerSceneSyncData {
    pb::ServerSceneSyncData {
        player_id: uid,
        server_data: vec![pb::SceneServerData {
            action_type: kind,
            player: actor,
            tod_time: if kind == 20 { tod() } else { 0 },
            ..Default::default()
        }],
    }
}
fn presence(uid: u32, kind: i32, actor: Option<pb::ScenePlayer>) -> Bytes {
    wire(pb::ServerSceneSyncDataNotice {
        status: 1,
        data: vec![presence_data(uid, kind, actor)],
    })
}

fn publish_actor(room: &Room, source: &Peer, kind: i32, exclude_owner: bool) -> io::Result<()> {
    let uid = source.player.uid;
    let actor = &room.members.get(&uid).ok_or_else(gone)?.view;
    room.publish_view(source, kind, exclude_owner, actor)
}

fn publish_departure(room: &Room, source: &Peer) {
    let departure = crate::network::Broadcast::new(1208, presence(source.player.uid, 2, None))
        .expect("server-encoded departure");
    room.offer_team(source.room_team(), Some(source.player.uid), &departure);
}

// First authored Born entry from 1.1.12 ScenesConfigAsset, scaled in native units.
fn spawn(scene: u32) -> Option<(pb::Vector3, pb::Vector3)> {
    let (x, y, z, rot) = match scene {
        100 => (-22, 916, 982, 18630),
        9999 => (2415, -1, 959, 4435),
        1 => (638, 98, 4821, 27000),
        2 => (-1275, 16708, 6381, 14842),
        3 => (-676, 5815, -64, 9190),
        4 => (5846, 42729, 628, 32762),
        5 => (-3110, 20844, 700, 11489),
        1000 => (605, 1387, 2765, 18000),
        1001 => (-3929, 1435, -2518, 1675),
        1002 => (709, 2620, 502, 4036),
        1003 => (2942, 140, -4363, 27000),
        _ => return None,
    };
    Some((
        pb::Vector3 {
            x,
            y,
            z,
            ..Default::default()
        },
        pb::Vector3 {
            y: rot,
            ..Default::default()
        },
    ))
}
fn projected_actor(m: &Member, mounted: &HashMap<u32, u32>, restored: bool, explorer: bool) -> pb::ScenePlayer {
    let mut actor = m.view.clone();
    if let Some(template) = mounted.get(&m.peer.player.uid) {
        actor.vehicle_item_id = *template;
    }
    if !explorer {
        crate::profile::roster::project_player(&mut actor, restored);
    }
    actor
}
fn snapshot(room: &Room, key: Key, peer: &Peer, cursor: &Cursor) -> pb::SceneDataNotice {
    // The native client expects its own character at the head of its scene snapshot.
    let own = room.members.get(&peer.player.uid).into_iter();
    let team = peer.room_team();
    let others = room.audience(team, Some(peer.player.uid));
    let time = game_time();
    let mut base = starter::scenery(key.0);
    if key.0 == 1 {
        let pos = own.clone().next()
            .filter(|_| cursor.instance.is_none())
            .and_then(|m| m.view.team.as_ref()?.char1.as_ref()?.pos);
        peer.story_battle.snapshot(&mut base.flag_ids, pos);
    }
    if cursor.instance.is_none() && team == 0 {
        base.moon_spots = crate::management::moonspots::snapshot(key);
        base.camp_fires = actions::snapshot(key);
    }
    base.dungeons = cursor.dungeons.values().cloned().collect();
    if cursor.instance.is_none() {
        crate::dungeon::field::fill(peer, key, &mut base);
    }
    if let Some(scores) = peer.field_bests.lock().unwrap().get(&key.0) {
        let mut merged: BTreeMap<u32, pb::ChallengeData> = base
            .challenges
            .drain(..)
            .map(|v| (v.challenge_id, v))
            .collect();
        merged.extend(scores.iter().map(|(&id, v)| (id, *v)));
        base.challenges = merged.into_values().collect();
    }
    base.m_p_beacons = room.beacons.values().map(|b| b.view(peer.player.uid)).collect();
    if let Some(g) = &room.garden {
        base.scene_garden_data.clone_from(&g.scene_garden_data);
        if let Some(g) = &mut base.scene_garden_data {
            g.left_like_num = cursor.like_budget;
        }
        base.room_decor_list.clone_from(&g.room_decor_list);
        base.placed_characters.clone_from(&g.placed_characters);
    } else if cursor.instance.is_none() && crate::housing::furniture_scene(key.0) {
        // The retail furniture picker also consumes the garden section in an empty room.
        base.scene_garden_data.get_or_insert_with(Default::default);
    }
    let mounted = passengers::snapshot(room, team, &mut base);
    let restored = crate::profile::roster::restored(&peer.resource_version);
    let explorer = crate::profile::roster::explorer_enabled(&peer.resource_version);
    if !explorer {
        // A recalled optional resident must never remove another seated actor.
        base.placed_characters.retain(|a| a.character_id != crate::profile::roster::EXPLORER);
        for dungeon in &mut base.dungeons {
            let ids = [dungeon.char1, dungeon.char2, dungeon.char3];
            if ids.contains(&crate::profile::roster::EXPLORER) {
                [dungeon.char1, dungeon.char2, dungeon.char3] =
                    crate::profile::roster::owner_team(ids, restored);
            }
        }
    }
    if !restored {
        crate::profile::roster::residents(&mut base.placed_characters);
    }
    if key.0 == 100 {
        base.treasure_boxes
            .clone_from(&cursor.intro_overlay.treasure_boxes);
        for group in &cursor.intro_overlay.collections {
            if let Some(pristine) = base
                .collections
                .iter_mut()
                .find(|g| g.r#type == group.r#type)
            {
                pristine.clone_from(group)
            }
        }
    }
    crate::economy::life::field::snapshot(
        peer,
        key,
        cursor.instance.as_ref().map(|i| i.did),
        &mut base,
    );
    let (fireworks_info, scene_time) = crate::management::fireworks::snapshot(
        peer,
        key,
        cursor.instance.is_some(),
        (time % 86400) as u32,
    );
    pb::SceneDataNotice {
        status: 1,
        data: Some(pb::SceneData {
            scene_id: key.0,
            channel_id: key.1,
            channel_label: key.1,
            tod_time: scene_time,
            fireworks_info,
            weather_type: weather::at(time / 3600),
            areas: cursor
                .intro_device
                .filter(|_| key.0 == 100)
                .into_iter()
                .map(|state| pb::AreaData {
                    area_id: 101,
                    level: 1,
                    area_state: state,
                    ..Default::default()
                })
                .chain(
                    peer.region_devices
                        .lock()
                        .unwrap()
                        .range((key.0, 0)..=(key.0, u32::MAX))
                        .map(|(_, a)| a.clone()),
                )
                .collect(),
            players: own
                .chain(others)
                .map(|m| projected_actor(m, &mounted, restored, explorer))
                .collect(),
            ..base
        }),
    }
}
fn send_snapshot(room: &Room, key: Key, peer: &Peer, cursor: &Cursor) -> io::Result<()> {
    let started = std::time::Instant::now();
    let snapshot = snapshot(room, key, peer, cursor);
    let body = snapshot.encode_to_vec();
    let size = body.len();
    peer.send(1016, 0, body.into())?;
    crate::network::scene_snapshot(size, started.elapsed());
    cursor.snapshot_tod.set(snapshot.data.as_ref().unwrap().tod_time);
    crate::management::fireworks::snapshot_sent(
        peer,
        key.1,
        snapshot.data.as_ref().and_then(|s| s.fireworks_info),
    );
    cursor.paused_public.set(None);
    cursor.loading.set((peer.room_team() == 0 && cursor.instance.is_none())
        .then(|| loading::Loading::begin(room)));
    // Deliver the same ENTER events as a live join, using the recipient's projected players.
    let occupants = snapshot
        .data
        .into_iter()
        .flat_map(|scene| scene.players)
        .filter(|actor| actor.player_id != peer.player.uid)
        .map(|actor| {
            presence_data(
                actor.player_id,
                pb::SceneActionType::Enter as i32,
                Some(actor),
            )
        });
    send_presence(peer, occupants)?;
    if peer.room_team() == 0 {
        if let Some(view) = &room.remote {
            view.enter(peer);
        }
    }
    Ok(())
}
fn send_presence(
    peer: &Peer,
    mut changes: impl Iterator<Item = pb::ServerSceneSyncData>,
) -> io::Result<()> {
    loop {
        let data: Vec<_> = changes.by_ref().take(128).collect();
        if data.is_empty() {
            break;
        }
        peer.send(
            1208,
            0,
            wire(pb::ServerSceneSyncDataNotice { status: 1, data }),
        )?;
    }
    Ok(())
}
fn place(
    peer: &Peer,
    mut actor: pb::ScenePlayer,
    scene: u32,
    pose: Option<(Bytes, Bytes)>,
) -> io::Result<pb::ScenePlayer> {
    let (mut pos, mut rot) = spawn(scene).ok_or_else(gone)?;
    if let Some((p, r)) = pose {
        pos = pb::Vector3::decode(p).map_err(bad)?;
        rot = pb::Vector3::decode(r).map_err(bad)?;
    }
    actor.player_id = peer.player.uid;
    if actor.player_name.is_empty() {
        actor.player_name.clone_from(&peer.player.name)
    }
    let team = actor.team.as_mut().ok_or_else(gone)?;
    for member in [&mut team.char1, &mut team.char2, &mut team.char3]
        .into_iter()
        .flatten()
    {
        member.pos = Some(pos);
        member.rot = Some(rot);
    }
    Ok(actor)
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
    fn detach(
        &self,
        room: &RoomRef,
        peer: &Peer,
        same_scene: bool,
    ) -> Option<pb::ScenePlayer> {
        let mut members = room.lock().unwrap();
        let own = members.members.get(&peer.player.uid)?;
        if own.peer.generation != peer.generation {
            return None;
        }
        if same_scene {
            furniture_view::clear(&members, peer);
        }
        crate::economy::life::fishing::cancel_on_departure(peer);
        gomoku::depart(&mut members, peer.player.uid);
        actions::depart(&mut members, peer.player.uid);
        chairs::depart(&mut members, peer.player.uid);
        passengers::depart(&mut members, peer.player.uid);
        let old = members.members.remove(&peer.player.uid).unwrap();
        if peer.room_team() == 0 {
            members.history.record(peer.player.uid, false);
            self.mod_member_changed(&mut members, peer.player.uid, old.mod_generation, false);
        }
        publish_departure(&members, peer);
        Some(old.view)
    }
    fn attach(
        &self,
        peer: &Peer,
        cursor: &mut Cursor,
        key: Key,
        view: pb::ScenePlayer,
        reply: Option<(u32, Bytes)>,
    ) -> io::Result<()> {
        let (room, left) = self.rooms.enter(key, peer);
        if let Some(left) = left {
            cursor.like_budget = left;
        } else if cursor.location.as_ref().is_none_or(|(old, _)| *old != key) {
            cursor.like_budget = 0;
        }
        cursor.boss_return = None;
        cursor.room_access = self.mod_revision();
        cursor.location = Some((key, room.clone()));
        let mut members = room.lock().unwrap();
        let public_visit = if peer.room_team() == 0 {
            members.history.record(peer.player.uid, true)
        } else {
            0
        };
        members.members.insert(
            peer.player.uid,
            Member {
                peer: peer.clone(),
                public_visit,
                mod_generation: cursor.room_access,
                restored: crate::profile::roster::restored(&peer.resource_version),
                view,
                seat: None,
                mount: None,
                last_record: None,
            },
        );
        if peer.room_team() == 0 {
            self.mod_member_changed(&mut members, peer.player.uid, cursor.room_access, true);
        }
        if cursor.mod_consent.is_some() {
            self.mod_access_changed();
        }
        if let Some((packet, body)) = reply {
            peer.send(1202, packet, body)?;
        }
        send_snapshot(&members, key, peer, cursor)?;
        if peer.room_team() == 0
            && cursor.instance.is_none()
            && crate::economy::permanent::moon_scene_has_collectibles(key.0)
        {
            // Retail applies SceneData before dispatching queued notices during a scene load.
            cursor.refresh_moons(peer, crate::economy::game_day::today())?;
        }
        actions::enter_pairs(&members, peer)?;
        publish_actor(&members, peer, pb::SceneActionType::Enter as i32, true)
    }
    pub fn join_actor_with_device(
        &self,
        peer: &Peer,
        actor: pb::ScenePlayer,
        pose: Option<(Bytes, Bytes)>,
        packet_id: u32,
        world: u32,
        saved: impl Into<IntroSource>,
    ) -> io::Result<()> {
        let saved = saved.into();
        let mut dungeons = BTreeMap::new();
        for raw in saved.2 {
            let d = pb::DungeonData::decode(raw.as_slice()).map_err(bad)?;
            dungeons.insert(d.dungeon_id, d);
        }
        let overlay = pb::SceneData::decode(saved.1.as_deref().unwrap_or_default()).map_err(bad)?;
        let key = (peer.player.scene, peer.player.channel);
        let view = place(peer, actor, key.0, pose)?;
        let entry = self.players[peer.player.uid as usize % 64]
            .lock()
            .unwrap()
            .entry(peer.player.uid)
            .or_insert_with(|| {
                Arc::new(Connection {
                    generation: peer.generation,
                    peer: peer.clone(),
                    cursor: Mutex::new(Cursor {
                        loading: Default::default(),
                        snapshot_tod: Default::default(),
                        paused_public: Default::default(),
                        like_budget: 0,
                        hud: Hud::default(),
                        instance: None,
                        boss_return: None,
                        dungeons,
                        deposit_after_transfer: false,
                        location: None,
                        intro_device: saved.0,
                        intro_overlay: overlay,
                        moon_notice_day: None,
                        room_access: 0,
                        world_access: self.mod_revision(),
                        mod_consent: None,
                        world: if world_channel(world) {
                            world
                        } else {
                            crate::management::rules::active().world_min
                        },
                    }),
                })
            })
            .clone();
        if entry.generation != peer.generation {
            return Err(gone());
        }
        let mut cursor = entry.cursor.lock().unwrap();
        if let Some((current, room)) = &cursor.location {
            send_snapshot(&room.lock().unwrap(), *current, peer, &cursor)?;
        } else {
            self.attach(peer, &mut cursor, key, view, None)?;
        }
        self.chat_join(peer, &cursor, packet_id)
    }
    pub fn finish_login(&self, peer: &Peer) -> io::Result<()> {
        let entry = self.entry(peer)?;
        let cursor = entry.cursor.lock().unwrap();
        let (_, room) = cursor.location.as_ref().ok_or_else(gone)?;
        let room = room.lock().unwrap();
        let member = room.members.get(&peer.player.uid).ok_or_else(gone)?;
        let mut actor = member.view.clone();
        if !crate::profile::roster::explorer_enabled(&peer.resource_version) {
            crate::profile::roster::project_player(&mut actor, member.restored);
        }
        peer.send(1208, 0, presence(peer.player.uid, 1, Some(actor)))?;
        // An in-progress show supplies its own clock in 1016. Sending the
        // ordinary world clock here would undo it until the show ends.
        let mut clock = presence_data(0, 20, None);
        clock.server_data[0].tod_time = cursor.snapshot_tod.get();
        peer.send(1208, 0, wire(pb::ServerSceneSyncDataNotice {
            status: 1,
            data: vec![clock],
        }))
    }
    pub fn location(&self, peer: &Peer) -> Option<Key> {
        let e = self.entry(peer).ok()?;
        let cursor = e.cursor.lock().unwrap();
        cursor.location.as_ref().map(|(key, _)| *key)
    }
    // A transfer must not interleave its snapshot with notices for the old scene.
    pub(crate) fn with_location(
        &self,
        peer: &Peer,
        publish: impl FnOnce(Key, bool) -> io::Result<()>,
    ) -> io::Result<()> {
        let Ok(entry) = self.entry(peer) else { return Ok(()) };
        let cursor = entry.cursor.lock().unwrap();
        if let Some((key, _)) = cursor.location.as_ref() {
            publish(*key, cursor.instance.is_some())?;
        }
        Ok(())
    }
    pub fn remember_challenge(&self, p: &Peer, scene: u32, v: pb::ChallengeData) {
        p.field_bests
            .lock()
            .unwrap()
            .entry(scene)
            .or_default()
            .insert(v.challenge_id, v);
    }
    pub fn actor_snapshot(&self, p: &Peer) -> Option<pb::ScenePlayer> {
        let e = self.entry(p).ok()?;
        let c = e.cursor.lock().unwrap();
        let (_, room) = c.location.as_ref()?;
        let r = room.lock().unwrap();
        Some(r.members.get(&p.player.uid)?.view.clone())
    }
    fn deck_busy(room: &Room, member: &Member) -> bool {
        let uid = member.peer.player.uid;
        member.seat.is_some() || member.mount.is_some()
            || (room.passengers > 0 && room.members.values()
                .any(|m| m.mount.is_some_and(|seat| seat.owner == uid)))
            || room.boards.values().any(|b| b.seats.contains_key(&uid))
            || actions::paired(room, uid)
    }
    pub(crate) fn deck_spot(&self, p: &Peer) -> Option<crate::deck::Spot> {
        let e = self.entry(p).ok()?;
        let c = e.cursor.lock().unwrap();
        let (key, room) = c.location.as_ref()?;
        if key.0 != 9999 || c.instance.is_some() || !public_channel(key.1)
            || (p.room_team() != 0 && !p.deck_active.load(std::sync::atomic::Ordering::Acquire))
        {
            return None;
        }
        let (pos, busy, team) = {
            let room = room.lock().ok()?;
            let uid = p.player.uid;
            let member = room.members.get(&uid)?;
            if member.peer.generation != p.generation {return None}
            let lead = member.view.team.as_ref()?.char1.as_ref()?;
            (lead.pos?, lead.is_dead || Self::deck_busy(&room, member),
                crate::profile::roster::LegacyTeam::ids(member.view.team.as_ref()))
        };
        let channel=key.1;
        let plaza=DeckPlaza(Arc::downgrade(room));
        drop(c);
        let busy = busy || p.field_challenge.lock().ok()?.is_some()
            || p.fishing_cast.lock().ok()?.is_some();
        Some(crate::deck::Spot { channel, team, plaza,
            xyz:[pos.x as f32/100.,pos.y as f32/100.,pos.z as f32/100.],busy })
    }
    pub(crate) fn enter_deck(&self, p: &Peer, room: u32, channel: u32, consent: u64, plaza: &DeckPlaza) -> bool {
        self.change_round_room(p, room, RoundChange::EnterDeck { channel, consent, plaza });
        p.deck_active.load(std::sync::atomic::Ordering::Acquire) && p.room_team() == room
    }
    pub(crate) fn leave_deck(&self, p: &Peer, room: u32) {
        self.change_round_room(p, 0, RoundChange::LeaveDeck { room });
    }
    pub fn set_round_room(&self, p: &Peer, next: u32) {
        self.change_round_room(p, next, RoundChange::Native);
    }
    fn change_round_room(&self, p: &Peer, next: u32, change: RoundChange<'_>) {
        // Closing a pending round can run during disconnect, before leave().
        // Detach must retire this session from its old audience only.
        if p.is_disconnected() || (matches!(change, RoundChange::LeaveDeck { .. }) && !p.mod_session_active()) {
            return;
        }
        let ordering = std::sync::atomic::Ordering::Release;
        if let Ok(entry) = self.entry(p) {
            let mut cursor = entry.cursor.lock().unwrap();
            if let Some((key, room)) = cursor.location.clone() {
                if let RoundChange::EnterDeck { plaza, .. } = change {
                    if plaza.0.as_ptr() != Arc::as_ptr(&room) { return; }
                }
                let mut room = room.lock().unwrap();
                let previous = p.room_team();
                if previous != next
                    && room
                        .members
                        .get(&p.player.uid)
                        .is_some_and(|member| member.peer.generation == p.generation)
                {
                    let uid = p.player.uid;
                    // Another player can invite or mount this actor between a
                    // proximity check and admission. Recheck under the same room
                    // lock as the public departure and consent transition.
                    let held = p.deck_active.load(std::sync::atomic::Ordering::Acquire);
                    match change {
                        RoundChange::EnterDeck { channel, consent, .. } => {
                            if held || previous != 0 || key != (9999, channel)
                                || cursor.instance.is_some() || !public_channel(channel)
                                || !p.mod_session_active()
                                || !cursor.mod_consent.is_some_and(|c| c.binds(consent))
                                || Self::deck_busy(&room, &room.members[&uid])
                            {
                                return;
                            }
                            p.deck_active.store(true, ordering);
                        }
                        RoundChange::LeaveDeck { room } if held && previous == room => {}
                        RoundChange::Native if !held => {}
                        _ => return,
                    }
                    actions::depart(&mut room, uid);
                    chairs::depart(&mut room, uid);
                    passengers::depart(&mut room, uid);
                    gomoku::depart(&mut room, uid);
                    // The round's own protocol manages its players. Update
                    // the public room when a role stops or resumes being public.
                    if previous == 0 {
                        crate::economy::life::fishing::cancel_on_departure(p);
                        cursor.loading.set(None);
                        room.history.record(uid, false);
                        if cursor.instance.is_none() {
                            cursor
                                .paused_public
                                .set(Some(PublicRoster::capture(&mut room, uid)));
                        }
                        publish_departure(&room, p);
                    }
                    let member = room.members.get_mut(&uid).unwrap();
                    let previous_generation = member.mod_generation;
                    let new_generation = self.mod_revision();
                    cursor.boss_return = None;
                    cursor.room_access = new_generation;
                    member.mod_generation = new_generation;
                    member.last_record = None;
                    p.mp_room.store(next, ordering);
                    if previous == 0 {
                        self.mod_member_changed(&mut room, uid, previous_generation, false);
                    }
                    if next == 0 {
                        let visit = room.history.record(uid, true);
                        room.members.get_mut(&uid).unwrap().public_visit = visit;
                        self.mod_member_changed(&mut room, uid, new_generation, true);
                        let _ = publish_actor(&room, p, pb::SceneActionType::Enter as i32, true);
                        let before = cursor.paused_public.take();
                        if cursor.instance.is_none() {
                            let _ = before.unwrap_or_default().resume(&room, p);
                        }
                        if held {
                            p.deck_active.store(false, ordering);
                        }
                    }
                    if cursor.mod_consent.is_some() {
                        self.mod_access_changed();
                    }
                }
                return;
            }
        }
        if matches!(change, RoundChange::Native) {
            p.mp_room.store(next, ordering);
        }
    }
    pub(crate) fn consumable_change(
        &self,
        p: &Peer,
        kind: i32,
        ids: &[u32],
        added: bool,
    ) -> io::Result<()> {
        let entry = self.entry(p)?;
        let mut cursor = entry.cursor.lock().unwrap();
        if let Some(v) = &mut cursor.instance {
            let home = if kind == 2 {
                &mut v.home.food_buff_ids
            } else {
                &mut v.home.global_buff_ids
            };
            if added {
                for id in ids {
                    if !home.contains(id) {
                        home.push(*id)
                    }
                }
            } else {
                home.retain(|id| !ids.contains(id))
            }
        }
        let Some((_, room)) = &cursor.location else {
            return Ok(());
        };
        let mut room = room.lock().unwrap();
        let uid = p.player.uid;
        let own = room.members.get_mut(&uid).ok_or_else(gone)?;
        let state = if kind == 2 {
            &mut own.view.food_buff_ids
        } else {
            &mut own.view.global_buff_ids
        };
        if added {
            for id in ids {
                if !state.contains(id) {
                    state.push(*id)
                }
            }
        } else {
            state.retain(|id| !ids.contains(id))
        }
        let mut actor = pb::ScenePlayer::default();
        if kind == 2 {
            actor.food_buff_ids = ids.to_vec()
        } else {
            actor.global_buff_ids = ids.to_vec()
        }
        let action = match (kind, added) {
            (2, true) => 14,
            (2, false) => 15,
            (_, true) => 18,
            (_, false) => 19,
        };
        let notice = crate::network::Broadcast::new(1208, presence(uid, action, Some(actor)))?;
        if cursor.instance.is_some() {
            notice.offer(p);
        } else {
            room.offer_team(p.room_team(), None, &notice);
        }
        Ok(())
    }
    pub fn publish_dyes(
        &self,
        p: &Peer,
        updated: &[(u32, pb::SceneCharacterOutfitPreset)],
    ) -> io::Result<()> {
        if updated.is_empty() {
            return Ok(());
        }
        let apply = |view: &mut pb::ScenePlayer| {
            let Some(t) = view.team.as_mut() else {
                return false;
            };
            let mut changed = false;
            for member in [&mut t.char1, &mut t.char2, &mut t.char3]
                .into_iter()
                .flatten()
            {
                if let Some((_, look)) = updated.iter().find(|(id, _)| *id == member.char_id) {
                    member.outfit_preset = Some(look.clone());
                    changed = true;
                }
            }
            changed
        };
        {
            let connection = self.entry(p)?;
            let mut cursor = connection.cursor.lock().unwrap();
            if let Some(visit) = &mut cursor.instance {
                apply(&mut visit.home);
            }
        }
        self.update_actor_if(p, 4, apply)
    }
    pub fn rename(&self, peer: &Peer, name: &str, birthday: bool) {
        if let Ok(e) = self.entry(peer) {
            let cursor = e.cursor.lock().unwrap();
            if let Some((_, room)) = &cursor.location {
                if let Some(member) = room.lock().unwrap().members.get_mut(&peer.player.uid) {
                    member.view.player_name = name.to_owned();
                    member.view.is_birthday = birthday;
                }
            }
        }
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
    pub fn active_peers(&self) -> Vec<Peer> {
        let mut peers = Vec::new();
        for shard in &self.players {
            peers.extend(shard.lock().unwrap().values().map(|p| p.peer.clone()));
        }
        peers
    }
    pub fn online_peer(&self, uid: u32) -> Option<Peer> {
        self.players[uid as usize % 64]
            .lock()
            .unwrap()
            .get(&uid)
            .map(|p| p.peer.clone())
    }
    pub fn update_training(&self, p: &Peer, id: u32, level: u32, max_level: u32) {
        let Ok(e) = self.entry(p) else { return };
        let cursor = e.cursor.lock().unwrap();
        let Some((_, room)) = &cursor.location else {
            return;
        };
        let mut room = room.lock().unwrap();
        if let Some(team) = room
            .members
            .get_mut(&p.player.uid)
            .and_then(|m| m.view.team.as_mut())
        {
            for c in [&mut team.char1, &mut team.char2, &mut team.char3]
                .into_iter()
                .flatten()
                .filter(|c| c.char_id == id)
            {
                c.char_lv = level;
                c.char_break_lv = max_level;
            }
        }
    }
    pub fn pose(&self, peer: &Peer) -> Option<(u32, u32, Bytes, Bytes)> {
        let e = self.entry(peer).ok()?;
        let cursor = e.cursor.lock().unwrap();
        let (key, room) = cursor.location.as_ref()?;
        if let Some(v) = &cursor.instance {
            let l = v.home.team.as_ref()?.char1.as_ref()?;
            return Some((
                key.0,
                key.1,
                wire(l.pos.unwrap_or_default()),
                wire(l.rot.unwrap_or_default()),
            ));
        }
        let room = room.lock().unwrap();
        let lead = room
            .members
            .get(&peer.player.uid)?
            .view
            .team
            .as_ref()?
            .char1
            .as_ref()?;
        Some((
            key.0,
            key.1,
            wire(lead.pos.unwrap_or_default()),
            wire(lead.rot.unwrap_or_default()),
        ))
    }
    pub fn update_actor(
        &self,
        peer: &Peer,
        kind: i32,
        update: impl FnOnce(&mut pb::ScenePlayer),
    ) -> io::Result<()> {
        self.update_actor_if(peer, kind, |actor| {
            update(actor);
            true
        })
    }
    pub fn update_actor_if(
        &self,
        peer: &Peer,
        kind: i32,
        update: impl FnOnce(&mut pb::ScenePlayer) -> bool,
    ) -> io::Result<()> {
        self.update_equipment_view(peer, kind, false, update)
    }
    pub fn update_equipment_view(
        &self,
        peer: &Peer,
        kind: i32,
        exclude_owner: bool,
        update: impl FnOnce(&mut pb::ScenePlayer) -> bool,
    ) -> io::Result<()> {
        let connection = self.entry(peer)?;
        let cursor = connection.cursor.lock().unwrap();
        let (_, room) = cursor.location.as_ref().ok_or_else(gone)?;
        let mut room = room.lock().unwrap();
        let uid = peer.player.uid;
        let own = room.members.get_mut(&uid).ok_or_else(gone)?;
        let team_change = kind == pb::SceneActionType::UpdateTeam as i32;
        let previous = (team_change && cursor.instance.is_none() && peer.room_team() == 0)
            .then(|| crate::profile::roster::LegacyTeam::ids(own.view.team.as_ref()));
        if !update(&mut own.view) {
            return Ok(());
        }
        // Changing a teammate can change the projected leader on an older
        // client. Keep transport retry detection but send the next pose.
        if team_change {
            if let Some(record) = &mut own.last_record {
                record.reset_audience();
            }
            if let Some(before) = previous {
                use crate::profile::roster::{LegacyTeam, EXPLORER};
                let after = LegacyTeam::ids(own.view.team.as_ref());
                if before != after {
                    let visit = if before.contains(&EXPLORER) || after.contains(&EXPLORER) {
                        room.history.replace_actor(uid)
                    } else {
                        room.history.renew_visit()
                    };
                    room.members.get_mut(&uid).unwrap().public_visit = visit;
                }
            }
        }
        passengers::refresh(&mut room, peer.player.uid);
        publish_actor(&room, peer, kind, exclude_owner)
    }
    pub fn leave(&self, peer: &Peer) {
        self.rooms.cancel_stage(peer);
        let mut players = self.players[peer.player.uid as usize % 64].lock().unwrap();
        if !players
            .get(&peer.player.uid)
            .is_some_and(|p| p.generation == peer.generation)
        {
            return;
        }
        let e = players.remove(&peer.player.uid).unwrap();
        drop(players);
        let mut cursor = e.cursor.lock().unwrap();
        if cursor.mod_consent.take().is_some() {
            self.mod_access_changed();
        }
        if let Some((key, room)) = cursor.location.take() {
            self.detach(&room, peer, false);
            // A disconnected deck actor departs only from the private
            // audience. Retire the marker after detach, never before it.
            if peer.deck_active.swap(false, std::sync::atomic::Ordering::AcqRel) {
                peer.mp_room.store(0, std::sync::atomic::Ordering::Release);
            }
            self.rooms.release(key, peer);
            self.unsubscribe_nearby(peer, key);
        }
        self.unsubscribe_world(peer, cursor.world);
    }
    fn transfer(&self, peer: &Peer, packet: &Packet) -> io::Result<()> {
        let req = pb::ChangeSceneChannelReq::decode(packet.body.clone()).map_err(bad)?;
        let e = self.entry(peer)?;
        let cursor = e.cursor.lock().unwrap();
        let (oldkey, _) = cursor.location.as_ref().ok_or_else(gone)?;
        let oldkey = *oldkey;
        let channel = if req.channel_label != 0 {
            req.channel_label
        } else if public_channel(oldkey.1) {
            oldkey.1
        } else {
            crate::management::rules::active().public_min
        };
        let channel = if req.scene_id == 9999
            && req.target_player_label != 0
            && (req.channel_label == 0 || req.channel_label == req.target_player_label)
        {
            req.target_player_label
        } else if req.channel_label == 0 && req.scene_id == oldkey.0 {
            oldkey.1
        } else {
            channel
        };
        let key = (req.scene_id, channel);
        let mut status = if spawn(key.0).is_none() { 3 } else { 1 };
        // Private rooms default to owner-only until their PG permission model opens them.
        if !public_channel(key.1) && (key.0 != 9999 || key.1 != peer.player.uid) {
            status = 236;
        }
        if req.target_player_label != 0 && req.target_player_label != peer.player.uid {
            status = 236;
        }
        drop(cursor);
        self.transfer_selected(peer, packet.packet_id, key, status, req.target_player_label)
    }
    pub fn take_plaza_deposit(&self, p: &Peer) -> bool {
        self.entry(p)
            .is_ok_and(|e| std::mem::take(&mut e.cursor.lock().unwrap().deposit_after_transfer))
    }
    pub fn publish_room(&self, key: Key, id: u32, body: Bytes, except: Option<u32>) {
        let Some(room) = self.existing_room(key) else { return };
        let Ok(notice) = crate::network::Broadcast::new(id, body) else { return };
        let room = room.lock().unwrap();
        let recipients = room.offer_team(0, except, &notice);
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
    pub fn transfer_selected(
        &self,
        peer: &Peer,
        packet_id: u32,
        key: Key,
        status: i32,
        target: u32,
    ) -> io::Result<()> {
        let e = self.entry(peer)?;
        let mut cursor = e.cursor.lock().unwrap();
        let (oldkey, _) = cursor.location.as_ref().ok_or_else(gone)?;
        let oldkey = *oldkey;
        let reply = wire(pb::ChangeSceneChannelRsp {
            status,
            scene_id: if status == 1 { key.0 } else { 0 },
            channel_id: if status == 1 { key.1 } else { 0 },
            channel_label: if status == 1 { key.1 } else { 0 },
            target_player_id: if status == 1 { target } else { 0 },
            ..Default::default()
        });
        if status != 1 {
            return peer.send(1202, packet_id, reply);
        }
        cursor.deposit_after_transfer = key.0 == 9999;
        let old = &cursor.location.as_ref().ok_or_else(gone)?.1;
        if key == oldkey {
            let r = old.lock().unwrap();
            peer.send(1202, packet_id, reply)?;
            send_snapshot(&r, key, peer, &cursor)?;
            drop(r);
            return self.near_history(peer, &cursor);
        }
        let view = self
            .detach(old, peer, oldkey.0 == key.0)
            .ok_or_else(gone)?;
        self.rooms.release(oldkey, peer);
        *peer.active_flag.lock().unwrap() = None;
        self.unsubscribe_nearby(peer, oldkey);
        let view = place(peer, view, key.0, None)?;
        self.attach(peer, &mut cursor, key, view, Some((packet_id, reply)))?;
        self.near_history(peer, &cursor)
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
