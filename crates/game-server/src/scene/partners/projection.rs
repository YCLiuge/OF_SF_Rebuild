//! Read only the selected public rooms. Visitor identities never become
//! Accounts, Peers, native room members, Mod sessions or gameplay targets.
use super::{mesh, throttle::Throttle, Chat, Status};
use crate::{
    profile::roster,
    proto as pb,
    scene::{self, Connection, Cursor, Scene},
};
use of_partner_link::{
    ipc::{Avatar, Fault, Item, Pose, Text, MAX_BATCH},
    policy::{self, Settings, MAX_IDS},
};
use prost::bytes::Bytes;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

const LOCAL_CAP: usize = 96;
const FANOUT_CAP: usize = 512;
const MAX_TICK_BYTES: usize = 768 * 1024;
type Group = BTreeMap<u32, Arc<Avatar>>;
#[derive(Clone, Copy, PartialEq, Eq)]
struct Visit {
    generation: u64,
    access: u64,
    room: u32,
    phase: u8,
}
struct Seen {
    visit: Visit,
    actors: Arc<Group>,
}
#[derive(Clone, Copy)]
struct Audience {
    uid: u32,
    generation: u64,
    room: u32,
    channel: u32,
    confirmed: bool,
}
impl Audience {
    // A busy room cannot tell us who moved away. Check the last subscriber's
    // current cursor without waiting. Contention alone is not a departure.
    fn still_here(&mut self, scene: &Scene) -> bool {
        self.confirmed = false;
        let Ok(shard) = scene.players[self.uid as usize % 64].try_lock() else {
            return true;
        };
        let Some(c) = shard.get(&self.uid).cloned() else {
            return false;
        };
        drop(shard);
        if c.generation != self.generation || c.peer.is_disconnected() || c.peer.room_team() != 0 {
            return false;
        }
        let Ok(cur) = c.cursor.try_lock() else {
            return true;
        };
        self.confirmed = public(&cur, self.room);
        self.confirmed
    }
}
struct Samples {
    viewers: Vec<Audience>,
    local: Vec<Avatar>,
    // Viewers use local room keys. IPC and busy snapshots use peer room keys.
    occupied: Vec<u32>,
    busy: HashSet<u32>,
}

pub(super) struct Projection {
    settings: Settings,
    guests: HashMap<u32, Avatar>,
    outbound: BTreeMap<u32, Avatar>,
    local_ids: Aliases,
    remote_ids: Aliases,
    screens: HashMap<u32, Seen>,
    audience: HashMap<u32, Audience>,
    received: Throttle,
    sent: Throttle,
    refresh: bool,
    budget: usize,
    transit: Option<Vec<Text>>,
    standby: bool,
    relay: mesh::Relay,
}
pub(super) struct Aliases {
    known: HashMap<u32, u32>,
    // A random start in a disjoint interval per generation. No real UIDs
    // leave the process even for messages without a visible scene actor.
    next: u32,
    end: u32,
}
impl Aliases {
    pub(super) fn new(next: u32, end: u32) -> Self {
        Self {
            next,
            end,
            known: Default::default(),
        }
    }
    /// Keep active actors and recent senders. Reclaim only the lookup entries,
    /// never the assigned numbers: a stale client may still display the old ID.
    pub(super) fn get(&mut self, uid: u32, active: impl Fn(u32) -> bool) -> Result<u32, Fault> {
        if let Some(&id) = self.known.get(&uid) {
            return Ok(id);
        }
        if self.known.len() >= MAX_IDS {
            let recent = self.next.saturating_sub((MAX_IDS / 2) as u32);
            self.known.retain(|&key, id| *id >= recent || active(key));
        }
        // A local display slot is deliberately finite. Rotate the worker and
        // withdraw its projections before its range can reach a neighbouring one.
        if self.next >= self.end || self.known.len() >= MAX_IDS {
            return Err(Fault::AliasRotation);
        }
        let id = self.next;
        self.next += 1;
        self.known.insert(uid, id);
        Ok(id)
    }
}
fn native_hero(id: u32) -> u32 {
    let id = roster::retail_id(id);
    if id != roster::EXPLORER && roster::issued_outfit(id).clothes != 0 {
        id
    } else {
        roster::EXPLORER_FALLBACK
    }
}
fn v3(a: [i32; 4]) -> Option<pb::Vector3> {
    Some(pb::Vector3 {
        x: a[0],
        y: a[1],
        z: a[2],
        decimal_places: a[3] as u32,
    })
}
fn coords(v: pb::Vector3) -> [i32; 4] {
    [v.x, v.y, v.z, v.decimal_places as i32]
}
fn native_room(room: u32) -> Option<scene::Key> {
    policy::split_room(room).filter(|&(_, channel)| scene::public_channel(channel))
}
fn public(c: &Cursor, room: u32) -> bool {
    let Some(key) = native_room(room) else {
        return false;
    };
    c.instance.is_none() && c.location.as_ref().is_some_and(|(here, _)| *here == key)
}
/// Presence is independent of the direction selected for nearby text.
pub(super) fn room_pairs(settings: &Settings) -> impl Iterator<Item = (u32, u32)> + '_ {
    settings.rooms.iter().filter_map(move |p| {
        let (local, peer) = (p.local_key(), p.peer_key());
        (settings.presence && local != 0 && peer != 0 && scene::public_channel(p.local))
            .then_some((local, peer))
    })
}
fn connection(scene: &Scene, uid: u32) -> Option<Arc<Connection>> {
    scene.players[uid as usize % 64]
        .try_lock()
        .ok()?
        .get(&uid)
        .cloned()
}
fn display(settings: &Settings, name: &str) -> String {
    format!("【{}】{}", settings.label, policy::nickname(name))
}
fn visitor(a: &Avatar) -> pb::ScenePlayer {
    let id = native_hero(a.hero);
    pb::ScenePlayer {
        player_id: a.id,
        player_name: a.name.clone(),
        team: Some(pb::SceneTeam {
            char1: Some(pb::SceneCharacter {
                char_id: id,
                char_lv: 1,
                outfit_preset: Some(roster::issued_outfit(id)),
                character_appearance: Some(Default::default()),
                pos: v3(a.pose.pos),
                rot: v3(a.pose.rot),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    }
}

// Builds one ordered presence batch and at most one movement batch per
// distinct screen baseline. Native IDs and optional Mod data are absent.
fn delta(prior: &Group, group: &Group, reset: bool) -> Vec<(u32, Bytes)> {
    let mut events = vec![];
    let mut moves = vec![];
    for &id in prior.keys() {
        if reset || !group.contains_key(&id) {
            events.push(scene::presence_data(id, 2, None))
        }
    }
    for (&id, a) in group {
        let old = (!reset).then(|| prior.get(&id)).flatten();
        match old {
            Some(b) if a == b => {}
            Some(b) if b.hero == a.hero && b.name == a.name => moves.push(pb::SceneSyncData {
                player_id: id,
                data: vec![pb::PlayerRecorderData {
                    char_recorder_data_lst: vec![pb::CharacterRecorderData {
                        char_id: native_hero(a.hero),
                        pos: v3(a.pose.pos),
                        rot: v3(a.pose.rot),
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
            }),
            _ => {
                if old.is_some() {
                    events.push(scene::presence_data(id, 2, None))
                }
                events.push(scene::presence_data(id, 1, Some(visitor(a))))
            }
        }
    }
    let mut out = vec![];
    if !events.is_empty() {
        out.push((
            1208,
            scene::wire(pb::ServerSceneSyncDataNotice {
                status: 1,
                data: events,
            }),
        ))
    }
    if !moves.is_empty() {
        out.push((
            1206,
            scene::wire(pb::PlayerSceneSyncDataNotice {
                status: 1,
                data: moves,
            }),
        ))
    }
    out
}

impl Projection {
    pub fn new(settings: Settings, index: usize) -> Self {
        Self {
            settings,
            guests: Default::default(),
            outbound: Default::default(),
            screens: Default::default(),
            audience: Default::default(),
            local_ids: Aliases::new(
                100_000_000 + rand::random::<u32>() % 780_000_000,
                of_partner_link::ipc::TRANSIT_BASE,
            ),
            remote_ids: Aliases::new(
                800_000 + index as u32 * 25_000 + rand::random::<u32>() % 2048,
                825_000 + index as u32 * 25_000,
            ),
            received: Default::default(),
            sent: Default::default(),
            refresh: false,
            budget: MAX_TICK_BYTES,
            transit: None,
            standby: false,
            relay: Default::default(),
        }
    }
    pub fn refresh(&mut self) {
        self.refresh = true
    }
    pub fn ingest(
        &mut self,
        scene: &Scene,
        items: Vec<Item>,
        now: u64,
        status: &mut Status,
    ) -> Result<(), Fault> {
        if items.len() > MAX_BATCH {
            return Err(Fault::Capacity);
        }
        for item in items {
            let allowed = match item {
                Item::Enter(mut a) => {
                    if a.id == 0 || !a.pose.valid() || self.settings.local_room(a.channel).is_none()
                    {
                        return Err(Fault::WorkerFrame);
                    }
                    if !self.guests.contains_key(&a.id) && self.guests.len() >= policy::MAX_VISITORS
                    {
                        false
                    } else {
                        let id = a.id;
                        a.id = self
                            .remote_ids
                            .get(id, |key| self.guests.contains_key(&key))?;
                        a.name = display(&self.settings, &a.name);
                        a.issued = [0; 3];
                        self.guests.insert(id, a);
                        true
                    }
                }
                Item::Leave(id) => self.guests.remove(&id).is_some(),
                Item::Move {
                    id,
                    channel,
                    hero,
                    pose,
                } => {
                    if let Some(a) = self
                        .guests
                        .get_mut(&id)
                        .filter(|a| a.channel == channel && a.hero == hero && pose.valid())
                    {
                        a.pose = pose;
                        true
                    } else {
                        false
                    }
                }
                Item::Say(_) if self.standby => false,
                Item::Say(t) => self.deliver(scene, t, now, status)?,
            };
            if allowed {
                status.received += 1
            } else {
                status.filtered += 1
            }
        }
        Ok(())
    }
    fn deliver(
        &mut self,
        scene: &Scene,
        t: Text,
        now: u64,
        st: &mut Status,
    ) -> Result<bool, Fault> {
        let Some(channel) = self.settings.route(t.world, t.channel, false) else {
            return Ok(false);
        };
        if t.id == 0
            || !policy::plain_text(&t.body)
            || !self.received.admit(&self.settings.limits, &t, now)
        {
            return Ok(false);
        }
        if t.world {
            if !scene::world_channel(channel) {
                return Ok(false);
            }
        } else if native_room(channel).is_none()
            || !self
                .guests
                .get(&t.id)
                .is_some_and(|a| a.channel == t.channel)
        {
            return Ok(false);
        }
        let id = self
            .remote_ids
            .get(t.id, |key| self.guests.contains_key(&key))?;
        let mut shared = false;
        if let Some(pending) = &mut self.transit {
            if pending.len() < 64 && t.id & of_partner_link::ipc::TRANSIT_BIT == 0 {
                let mut next = t.clone();
                next.id = id;
                next.name = policy::nickname(&format!("{}·{}", self.settings.label, t.name));
                next.channel = channel;
                pending.push(next);
                shared = true;
            }
        }
        let recipients: Vec<_> = if t.world {
            let Some(group) = scene.world[channel as usize % 64]
                .try_lock()
                .ok()
                .and_then(|s| s.get(&channel).cloned())
            else {
                return Ok(shared);
            };
            let Ok(g) = group.try_lock() else {
                return Ok(shared);
            };
            g.members
                .iter()
                .take(FANOUT_CAP)
                .map(|(&uid, p)| (uid, p.generation))
                .collect()
        } else {
            self.screens
                .iter()
                .filter(|(_, s)| s.visit.room == channel && s.actors.contains_key(&id))
                .map(|(&uid, s)| (uid, s.visit.generation))
                .collect()
        };
        let body = scene::wire(pb::ChatMsgNotice {
            status: 1,
            r#type: i32::from(t.world),
            msg: Some(pb::ChatMsgData {
                player_id: id,
                head: 41101,
                name: display(&self.settings, &t.name),
                text: t.body.trim().to_owned(),
                send_time: scene::millis(),
                ..Default::default()
            }),
        });
        let mut any = false;
        for (uid, generation) in recipients {
            if self.budget < body.len() {
                st.pressure += 1;
                break;
            }
            let Some(c) = connection(scene, uid).filter(|c| c.generation == generation) else {
                continue;
            };
            let Ok(cur) = c.cursor.try_lock() else {
                continue;
            };
            let allowed = if t.world {
                cur.world == channel
            } else {
                c.peer.room_team() == 0
                    && public(&cur, channel)
                    && cur.partner_phase() > 0
                    && self
                        .screens
                        .get(&uid)
                        .is_some_and(|s| s.visit.access == cur.room_access)
            };
            if allowed {
                self.budget -= body.len();
                if c.peer.partner_frame(1936, body.clone()) {
                    any = true
                } else {
                    st.pressure += 1
                }
            }
        }
        Ok(any || shared)
    }

    fn sample(&self, scene: &Scene) -> Samples {
        let mut s = Samples {
            viewers: vec![],
            local: vec![],
            occupied: vec![],
            busy: HashSet::new(),
        };
        if !self.settings.presence {
            return s;
        }
        for (local, peer) in room_pairs(&self.settings) {
            let Some(key) = policy::split_room(local) else {
                continue;
            };
            let Some(r) = scene.existing_room(key) else {
                continue;
            };
            let Ok(room) = r.try_lock() else {
                s.busy.insert(peer);
                continue;
            };
            let before = s.viewers.len();
            for (&uid, m) in &room.members {
                if s.viewers.len() >= FANOUT_CAP {
                    break;
                }
                if m.peer.room_team() != 0 || m.peer.is_disconnected() {
                    continue;
                }
                // A private instance never occupies this public RoomRef.
                s.viewers.push(Audience {
                    uid,
                    generation: m.peer.generation,
                    room: local,
                    channel: peer,
                    confirmed: true,
                });
                if s.local.len() >= LOCAL_CAP {
                    continue;
                }
                let Some(lead) = m.view.team.as_ref().and_then(|team| team.char1.as_ref()) else {
                    continue;
                };
                let Some(pos) = lead.pos else { continue };
                let pose = Pose {
                    pos: coords(pos),
                    rot: coords(lead.rot.unwrap_or_default()),
                };
                if !pose.valid() {
                    continue;
                }
                let hero = native_hero(lead.char_id);
                let preset = roster::issued_outfit(hero);
                s.local.push(Avatar {
                    id: uid,
                    name: policy::nickname(&m.view.player_name),
                    channel: peer,
                    hero,
                    pose,
                    issued: [preset.hat, preset.hair, preset.clothes],
                })
            }
            if s.viewers.len() > before {
                s.occupied.push(peer)
            }
        }
        s
    }

    fn remember_audience(&mut self, scene: &Scene, samples: &mut Samples) {
        // A subscription can exist before any guest arrives or the local
        // actor is ready to export. Neither screens nor outbound covers it.
        let mut spare = FANOUT_CAP - samples.viewers.len();
        self.audience.retain(|_, v| {
            if spare == 0 || !samples.busy.contains(&v.channel) || !v.still_here(scene) {
                return false;
            }
            spare -= 1;
            true
        });
        for v in &samples.viewers {
            // A fresh observation wins over a busy source room on transfer.
            self.audience.insert(v.uid, *v);
        }
        if !samples.busy.is_empty() {
            samples.occupied.clear();
            for (_, channel) in room_pairs(&self.settings) {
                if self.audience.values().any(|v| v.channel == channel) {
                    samples.occupied.push(channel);
                }
            }
        }
    }

    pub fn enable_transit(&mut self) {
        self.transit = Some(Vec::new());
        self.standby = true;
    }
    pub fn offer(&mut self) -> (Vec<Avatar>, Vec<Text>) {
        let mut pool = self
            .guests
            .iter()
            .filter(|(id, _)| **id & of_partner_link::ipc::TRANSIT_BIT == 0)
            .map(|(_, a)| a)
            .collect::<Vec<_>>();
        pool.sort_unstable_by_key(|a| a.id);
        let mut actors = Vec::new();
        let mut per_room = BTreeMap::new();
        for a in pool {
            if actors.len() >= mesh::RELAY_CAP {
                break;
            }
            let Some(ch) = self.settings.local_room(a.channel) else {
                continue;
            };
            let count = per_room.entry(ch).or_insert(0u32);
            if *count >= self.settings.limits.visitors || native_room(ch).is_none() {
                continue;
            }
            *count += 1;
            let hero = native_hero(a.hero);
            let preset = roster::issued_outfit(hero);
            actors.push(Avatar {
                id: a.id,
                name: policy::nickname(&a.name),
                channel: ch,
                hero,
                pose: a.pose,
                issued: [preset.hat, preset.hair, preset.clothes],
            });
        }
        (actors, self.transit.take().unwrap_or_default())
    }
    pub fn routed_tick(
        &mut self,
        scene: &Scene,
        st: &mut Status,
        batch: &mesh::Batch,
    ) -> Result<(Vec<u32>, Vec<Item>), Fault> {
        let refresh = self.refresh || self.standby != batch.standby;
        self.standby = batch.standby;
        self.transit = Some(Vec::new());
        st.standby = self.standby;
        st.pressure += batch.skipped as u64;
        let (mut occupied, mut items) = if self.standby {
            self.clear(scene);
            st.local = 0;
            st.visitors = 0;
            let old = std::mem::take(&mut self.outbound);
            (vec![], old.values().map(|a| Item::Leave(a.id)).collect())
        } else {
            self.tick(scene, st)?
        };
        if !batch.visitors.is_empty() && self.settings.presence && !self.standby {
            // Subscribe only when the corresponding room has viewers elsewhere.
            for (local, peer) in room_pairs(&self.settings) {
                if !occupied.contains(&peer)
                    && batch
                        .visitors
                        .iter()
                        .any(|src| src.iter().any(|a| a.channel == local))
                {
                    occupied.push(peer);
                }
            }
        }
        self.relay
            .presence(&self.settings, batch, refresh, &mut items, st);
        Ok((occupied, items))
    }
    pub fn transit_chat(
        &mut self,
        messages: Vec<Text>,
        items: &mut Vec<Item>,
        now: u64,
        st: &mut Status,
    ) {
        self.relay
            .messages(&self.settings, messages, items, &mut self.sent, now, st);
    }

    pub fn tick(&mut self, scene: &Scene, st: &mut Status) -> Result<(Vec<u32>, Vec<Item>), Fault> {
        self.budget = MAX_TICK_BYTES;
        let mut samples = self.sample(scene);
        self.remember_audience(scene, &mut samples);
        let mut groups: HashMap<u32, Group> = HashMap::new();
        let mut guests = self.guests.values().collect::<Vec<_>>();
        guests.sort_unstable_by_key(|a| a.id);
        for a in guests {
            let Some(local) = self.settings.local_room(a.channel) else {
                continue;
            };
            let group = groups.entry(local).or_default();
            if group.len() < self.settings.limits.visitors as usize {
                group.insert(a.id, Arc::new(a.clone()));
            }
        }
        st.visitors = groups.values().map(Group::len).sum();
        self.project(scene, samples.viewers, groups, st);
        let mut next = BTreeMap::new();
        for mut a in samples.local {
            let uid = a.id;
            a.id = self.local_ids.get(uid, |key| {
                self.outbound.contains_key(&key) || next.contains_key(&key)
            })?;
            next.insert(uid, a);
        }
        for (&id, a) in &self.outbound {
            // An uncertain viewer can hold a subscription and an unchanged
            // baseline, but a full refresh must not re-export an old pose.
            if samples.busy.contains(&a.channel)
                && self.audience.get(&id).is_some_and(|v| {
                    v.channel == a.channel && (!self.refresh || v.confirmed)
                })
                && !next.contains_key(&id)
                && next.len() < LOCAL_CAP
            {
                next.insert(id, a.clone());
            }
        }
        let mut out = Vec::new();
        mesh::delta(&self.outbound, &next, self.refresh, &mut out);
        st.local = next.len();
        self.outbound = next;
        self.refresh = false;
        Ok((samples.occupied, out))
    }
    pub fn forward(&mut self, scene: &Scene, event: Chat, now: u64) -> Result<Option<Item>, Fault> {
        if self.standby
            || event.at.elapsed() > Duration::from_secs(2)
            || !policy::plain_text(&event.body)
        {
            return Ok(None);
        }
        let local = if event.world {
            if event.scene != 0 {
                return Ok(None);
            }
            event.channel
        } else {
            let Some(room) = policy::room_key(event.scene, event.channel) else {
                return Ok(None);
            };
            room
        };
        let Some(ch) = self.settings.route(event.world, local, true) else {
            return Ok(None);
        };
        let Some(c) = connection(scene, event.uid).filter(|c| c.generation == event.generation)
        else {
            return Ok(None);
        };
        let Ok(cur) = c.cursor.try_lock() else {
            return Ok(None);
        };
        if event.world {
            if cur.world != event.channel
                || cur.world_access != event.visit
                || !scene::world_channel(cur.world)
            {
                return Ok(None);
            }
        } else if !public(&cur, local)
            || cur.room_access != event.visit
            || c.peer.room_team() != 0
            || !self
                .outbound
                .get(&event.uid)
                .is_some_and(|a| a.channel == ch)
        {
            return Ok(None);
        }
        let t = Text {
            id: self
                .local_ids
                .get(event.uid, |key| self.outbound.contains_key(&key))?,
            name: event.name,
            body: event.body,
            channel: ch,
            world: event.world,
        };
        Ok(self
            .sent
            .admit(&self.settings.limits, &t, now)
            .then_some(Item::Say(t)))
    }

    fn project(
        &mut self,
        scene: &Scene,
        viewers: Vec<Audience>,
        groups: HashMap<u32, Group>,
        st: &mut Status,
    ) {
        let empty = Arc::new(Group::new());
        let groups: HashMap<_, _> = groups.into_iter().map(|(k, g)| (k, Arc::new(g))).collect();
        let mut cache = HashMap::new();
        // Keep prior Arcs alive for this whole comparison, including under
        // pressure. Cache keys are pointers only within this tick.
        let mut previous = std::mem::take(&mut self.screens);
        for v in viewers {
            let Some(c) = connection(scene, v.uid).filter(|c| c.generation == v.generation) else {
                continue;
            };
            let Ok(cur) = c.cursor.try_lock() else {
                continue;
            };
            if !public(&cur, v.room) || c.peer.room_team() != 0 {
                continue;
            }
            let phase = cur.partner_phase();
            if phase == 0 {
                continue;
            }
            let visit = Visit {
                generation: v.generation,
                access: cur.room_access,
                room: v.room,
                phase,
            };
            let old = previous
                .get(&v.uid)
                .filter(|p| p.visit.generation == v.generation && p.visit.room == v.room);
            let prior = old.map(|s| &s.actors).unwrap_or(&empty);
            let new = groups.get(&v.room).unwrap_or(&empty);
            let reset = old.is_some_and(|s| s.visit != visit);
            let frames = cache
                .entry((Arc::as_ptr(prior), v.room, reset))
                .or_insert_with(|| delta(prior, new, reset));
            let bytes = frames.iter().map(|(_, b)| b.len()).sum::<usize>();
            if self.budget < bytes || !c.peer.partner_frames(frames) {
                st.pressure += 1;
                continue;
            }
            self.budget -= bytes;
            if !new.is_empty() {
                self.screens.insert(
                    v.uid,
                    Seen {
                        visit,
                        actors: new.clone(),
                    },
                );
            } else {
                previous.remove(&v.uid);
            }
        }
        for (uid, seen) in previous {
            if self.screens.contains_key(&uid) {
                continue;
            }
            if self.audience.get(&uid).is_some_and(|v| {
                v.generation == seen.visit.generation && v.room == seen.visit.room
            }) || !clear_viewer(scene, uid, &seen) {
                // Team-only rounds hide visitors while retaining the same native room.
                self.screens.insert(uid, seen);
            }
        }
    }
    /// Drop every visitor on an administrative close, link fault or timeout.
    /// Never issue a leave to a new connection or unrelated scene.
    pub fn clear(&mut self, scene: &Scene) -> bool {
        self.audience.clear();
        self.screens.retain(|&uid, s| !clear_viewer(scene, uid, s));
        self.screens.is_empty()
    }
}
fn clear_viewer(scene: &Scene, uid: u32, s: &Seen) -> bool {
    let Ok(shard) = scene.players[uid as usize % 64].try_lock() else {
        return false;
    };
    let Some(c) = shard
        .get(&uid)
        .cloned()
        .filter(|c| c.generation == s.visit.generation)
    else {
        return true;
    };
    drop(shard);
    let Ok(cur) = c.cursor.try_lock() else {
        return false;
    };
    if !public(&cur, s.visit.room) {
        return true;
    }
    c.peer.partner_frames(&delta(&s.actors, &Group::new(), false))
}

#[cfg(test)]
pub(super) fn same_numbered_rooms() -> Settings {
    use policy::{Address, Flow, Limits, Pair, Protocol};
    let plaza = Pair {
        local: 1,
        peer: 8,
        scene: None,
        dir: Flow::Both,
    };
    Settings {
        id: "maps".into(),
        label: "地图".into(),
        address: Address {
            ip: "192.0.2.4".parse().unwrap(),
            port: 11000,
        },
        protocol: Protocol::LinkV2,
        enabled: true,
        presence: true,
        nearby: true,
        world: true,
        rooms: vec![
            plaza,
            Pair {
                scene: Some(1000),
                ..plaza
            },
        ],
        channels: vec![plaza],
        limits: Limits {
            visitors: 1,
            ..Default::default()
        },
    }
}

#[test]
fn a_busy_map_holds_only_its_own_viewers_and_outbound_snapshot() {
    use crate::scene::tests::{drain, peer};
    let scene = Scene::new();
    let (plaza, mut plaza_rx) = peer(1_000_001, 1, 1);
    let (mut other, mut other_rx) = peer(1_000_002, 2, 1);
    Arc::get_mut(&mut other.player).unwrap().scene = 1000;
    for p in [&plaza, &other] {
        scene.join(p).unwrap();
        scene
            .entry(p)
            .unwrap()
            .cursor
            .lock()
            .unwrap()
            .loading
            .set(None);
    }
    drain(&mut plaza_rx);
    drain(&mut other_rx);
    let local = policy::room_key(1000, 1).unwrap();
    let remote = policy::room_key(1000, 8).unwrap();
    let mut projection = Projection::new(same_numbered_rooms(), 0);
    let mut status = Status::default();
    let guest = |id, channel| {
        Item::Enter(Avatar {
            id,
            channel,
            name: "小林".into(),
            hero: 101001,
            pose: Pose::default(),
            issued: [0; 3],
        })
    };
    projection
        .ingest(
            &scene,
            vec![guest(41, 8), guest(42, remote)],
            0,
            &mut status,
        )
        .unwrap();
    let (occupied, sent) = projection.tick(&scene, &mut status).unwrap();
    assert_eq!(occupied, [8, remote]);
    assert_eq!(sent.len(), 2);
    assert_eq!(projection.outbound[&plaza.player.uid].channel, 8);
    assert_eq!(projection.outbound[&other.player.uid].channel, remote);
    assert_eq!(projection.screens[&plaza.player.uid].visit.room, 1);
    assert_eq!(projection.screens[&other.player.uid].visit.room, local);
    assert_eq!(drain(&mut plaza_rx).len(), 1);
    assert_eq!(drain(&mut other_rx).len(), 1);
    let (offered, _) = projection.offer();
    assert_eq!(
        offered.iter().map(|a| a.channel).collect::<Vec<_>>(),
        [1, local]
    );

    let room = scene.existing_room((1000, 1)).unwrap();
    let held = room.lock().unwrap();
    projection
        .ingest(
            &scene,
            vec![Item::Leave(41), Item::Leave(42)],
            1,
            &mut status,
        )
        .unwrap();
    let (occupied, sent) = projection.tick(&scene, &mut status).unwrap();
    assert_eq!(occupied, [8, remote]);
    assert!(sent.is_empty());
    assert_eq!(projection.outbound.len(), 2);
    assert_eq!(projection.screens.len(), 1);
    assert!(projection.screens.contains_key(&other.player.uid));
    assert_eq!(drain(&mut plaza_rx).len(), 1);
    assert!(drain(&mut other_rx).is_empty());
    drop(held);
    projection.tick(&scene, &mut status).unwrap();
    assert!(projection.screens.is_empty());
    assert!(drain(&mut plaza_rx).is_empty());
    assert_eq!(drain(&mut other_rx).len(), 1);
}

#[test]
fn mixed_delta_waits_for_both_slots_without_repeating_departures() {
    use crate::scene::tests::{drain, peer};
    let scene = Scene::new();
    let (p, mut rx) = peer(1_000_001, 1, 1);
    scene.join(&p).unwrap();
    scene.entry(&p).unwrap().cursor.lock().unwrap().loading.set(None);
    drain(&mut rx);
    let mut settings = same_numbered_rooms();
    settings.limits.visitors = 2;
    let mut projection = Projection::new(settings, 0);
    let mut status = Status::default();
    let guest = |id| Item::Enter(Avatar {
        id,
        channel: 8,
        name: "林".into(),
        hero: 101001,
        pose: Pose::default(),
        issued: [0; 3],
    });
    projection.ingest(&scene, vec![guest(41), guest(42)], 0, &mut status).unwrap();
    projection.tick(&scene, &mut status).unwrap();
    assert_eq!(drain(&mut rx).len(), 1);
    let before = projection.screens[&p.player.uid].actors.clone();
    let movement = Item::Move {
        id: 41,
        channel: 8,
        hero: 101001,
        pose: Pose { pos: [17, 0, 0, 1], rot: [0; 4] },
    };
    projection.ingest(&scene, vec![Item::Leave(42), movement], 1, &mut status).unwrap();
    let mut fill = 0;
    while p.partner_frame(1936, Bytes::new()) {
        fill += 1;
    }
    assert_eq!(fill, 256);
    // One optional slot is available. A partial admission would replay the
    // leave on every tick and never advance the previous screen.
    rx.try_recv().unwrap();
    for _ in 0..5 {
        projection.tick(&scene, &mut status).unwrap();
        assert!(Arc::ptr_eq(&before, &projection.screens[&p.player.uid].actors));
        assert_eq!(projection.budget, MAX_TICK_BYTES);
    }
    assert_eq!(status.pressure, 5);
    // Exactly two optional slots are now available.
    rx.try_recv().unwrap();
    projection.tick(&scene, &mut status).unwrap();
    let packets = drain(&mut rx);
    assert_eq!(packets.len(), fill);
    assert!(packets[..fill - 2].iter().all(|p| p.msg_id == 1936));
    let delta = &packets[fill - 2..];
    assert_eq!([delta[0].msg_id, delta[1].msg_id], [1208, 1206]);
    assert_eq!(projection.budget, MAX_TICK_BYTES - delta[0].body.len() - delta[1].body.len());
    assert_eq!(projection.screens[&p.player.uid].actors.len(), 1);
    projection.tick(&scene, &mut status).unwrap();
    assert!(drain(&mut rx).is_empty());
    assert_eq!(status.pressure, 5);
    assert!(!p.is_disconnected());
}

#[test]
fn busy_room_keeps_an_empty_subscription_but_not_a_transferred_viewer() {
    use crate::scene::tests::{drain, peer};
    let scene = Scene::new();
    let (p, mut rx) = peer(1_000_001, 1, 1);
    let (anchor, _rx) = peer(1_000_002, 2, 1);
    scene.join(&p).unwrap();
    scene.join(&anchor).unwrap();
    // Keep the original room indexed after the only public viewer moves.
    scene.set_round_room(&anchor, 77);
    let old = scene.existing_room((9999, 1)).unwrap();
    let mut projection = Projection::new(same_numbered_rooms(), 0);
    let mut status = Status::default();
    let (occupied, sent) = projection.tick(&scene, &mut status).unwrap();
    assert_eq!(occupied, [8]);
    let [Item::Enter(actor)] = sent.as_slice() else { panic!("missing local actor") };
    let alias = actor.id;
    assert!(projection.screens.is_empty());
    {
        let _held = old.lock().unwrap();
        for _ in 0..3 {
            let (occupied, sent) = projection.tick(&scene, &mut status).unwrap();
            assert_eq!(occupied, [8]);
            assert!(sent.is_empty());
        }
    }
    scene.transfer_selected(&p, 70, (1000, 1), 1, 0).unwrap();
    drain(&mut rx);
    let _held = old.lock().unwrap();
    let (occupied, sent) = projection.tick(&scene, &mut status).unwrap();
    let remote = policy::room_key(1000, 8).unwrap();
    assert_eq!(occupied, [remote]);
    assert!(matches!(sent.as_slice(), [Item::Leave(id), Item::Enter(a)]
        if *id == alias && a.channel == remote));
    assert!(drain(&mut rx).is_empty());
    let (occupied, sent) = projection.tick(&scene, &mut status).unwrap();
    assert_eq!(occupied, [remote]);
    assert!(sent.is_empty());
}

#[test]
fn busy_source_withdraws_departed_actor_even_when_destination_is_not_shared() {
    use crate::scene::tests::{drain, peer};
    let scene = Scene::new();
    let (p, mut rx) = peer(1_000_001, 1, 1);
    let (anchor, _rx) = peer(1_000_002, 2, 1);
    scene.join(&p).unwrap();
    scene.join(&anchor).unwrap();
    scene.set_round_room(&anchor, 77);
    scene.entry(&p).unwrap().cursor.lock().unwrap().loading.set(None);
    let old = scene.existing_room((9999, 1)).unwrap();
    let mut projection = Projection::new(same_numbered_rooms(), 0);
    let mut status = Status::default();
    let guest = Item::Enter(Avatar {
        id: 41, channel: 8, name: "林".into(), hero: 101001,
        pose: Pose::default(), issued: [0; 3],
    });
    projection.ingest(&scene, vec![guest], 0, &mut status).unwrap();
    projection.tick(&scene, &mut status).unwrap();
    assert_eq!(projection.screens.len(), 1);
    scene.transfer_selected(&p, 70, (9999, 2), 1, 0).unwrap();
    drain(&mut rx);
    let _held = old.lock().unwrap();
    let (occupied, sent) = projection.tick(&scene, &mut status).unwrap();
    assert!(occupied.is_empty());
    assert!(matches!(sent.as_slice(), [Item::Leave(_)]));
    assert!(projection.screens.is_empty());
    assert!(projection.outbound.is_empty());
    assert!(projection.audience.is_empty());
    assert!(drain(&mut rx).is_empty());
}

#[test]
fn refresh_does_not_reexport_an_unverified_actor_from_a_busy_room() {
    use crate::scene::tests::peer;
    let scene = Scene::new();
    let (p, _rx) = peer(1_000_001, 1, 1);
    let (anchor, _other) = peer(1_000_002, 2, 1);
    scene.join(&p).unwrap();
    scene.join(&anchor).unwrap();
    scene.set_round_room(&anchor, 77);
    let mut projection = Projection::new(same_numbered_rooms(), 0);
    let mut status = Status::default();
    let (_, sent) = projection.tick(&scene, &mut status).unwrap();
    let [Item::Enter(actor)] = sent.as_slice() else { panic!("missing local actor") };
    let alias = actor.id;
    let source = scene.existing_room((9999, 1)).unwrap();
    scene.transfer_selected(&p, 70, (9999, 2), 1, 0).unwrap();
    let _busy_source = source.lock().unwrap();
    let entry = scene.entry(&p).unwrap();
    let busy_cursor = entry.cursor.lock().unwrap();
    let (occupied, sent) = projection.tick(&scene, &mut status).unwrap();
    assert_eq!(occupied, [8]);
    assert!(sent.is_empty());
    projection.refresh();
    let (occupied, sent) = projection.tick(&scene, &mut status).unwrap();
    assert_eq!(occupied, [8]);
    assert!(matches!(sent.as_slice(), [Item::Leave(id)] if *id == alias));
    drop(busy_cursor);
    let (occupied, sent) = projection.tick(&scene, &mut status).unwrap();
    assert!(occupied.is_empty() && sent.is_empty());
}
