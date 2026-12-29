//! Read only the selected public rooms. Visitor identities never become
//! Accounts, Peers, native room members, Mod sessions or gameplay targets.
use super::{throttle::Throttle, Chat, Status};
use crate::{
    profile::roster,
    proto as pb,
    scene::{self, Connection, Cursor, Scene},
};
use of_partner_link::{
    ipc::{Avatar, Fault, Item, Pose, Text, MAX_BATCH},
    policy::{self, Settings, MAX_IDS, PLAZA},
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
struct Audience {
    uid: u32,
    generation: u64,
    room: u32,
}
struct Samples {
    viewers: Vec<Audience>,
    local: Vec<Avatar>,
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
    received: Throttle,
    sent: Throttle,
    refresh: bool,
    budget: usize,
}
struct Aliases {
    known: HashMap<u32, u32>,
    // A random start in a disjoint interval per generation. No real UIDs
    // leave the process even for messages without a visible scene actor.
    base: u32,
}
impl Aliases {
    fn new(base: u32) -> Self {
        Self {
            base,
            known: Default::default(),
        }
    }
    fn get(&mut self, uid: u32) -> Result<u32, Fault> {
        let n = self.known.len();
        if n >= MAX_IDS && !self.known.contains_key(&uid) {
            return Err(Fault::Capacity);
        }
        Ok(*self.known.entry(uid).or_insert(self.base + n as u32))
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
fn public(c: &Cursor, ch: u32) -> bool {
    c.instance.is_none()
        && c.location
            .as_ref()
            .is_some_and(|(key, _)| *key == (PLAZA, ch))
        && scene::public_channel(ch)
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
            local_ids: Aliases::new(100_000_000 + rand::random::<u32>() % 800_000_000),
            remote_ids: Aliases::new(
                800_000 + index as u32 * 25_000 + rand::random::<u32>() % 23_000,
            ),
            received: Default::default(),
            sent: Default::default(),
            refresh: false,
            budget: MAX_TICK_BYTES,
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
                        return Err(Fault::Protocol);
                    }
                    if !self.guests.contains_key(&a.id) && self.guests.len() >= policy::MAX_VISITORS
                    {
                        false
                    } else {
                        let id = a.id;
                        a.id = self.remote_ids.get(id)?;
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
        let id = self.remote_ids.get(t.id)?;
        let recipients: Vec<_> = if t.world {
            if !scene::world_channel(channel) {
                return Ok(false);
            }
            let Some(group) = scene.world[channel as usize % 64]
                .try_lock()
                .ok()
                .and_then(|s| s.get(&channel).cloned())
            else {
                return Ok(false);
            };
            let Ok(g) = group.try_lock() else {
                return Ok(false);
            };
            g.members
                .iter()
                .take(FANOUT_CAP)
                .map(|(&uid, p)| (uid, p.generation))
                .collect()
        } else {
            if !self
                .guests
                .get(&t.id)
                .is_some_and(|a| a.channel == t.channel)
            {
                return Ok(false);
            }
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
        Ok(any)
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
        for pair in &self.settings.rooms {
            if !scene::public_channel(pair.local) {
                continue;
            }
            let Some(r) = scene.existing_room((PLAZA, pair.local)) else {
                continue;
            };
            let Ok(room) = r.try_lock() else {
                s.busy.insert(pair.peer);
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
                    room: pair.local,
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
                    channel: pair.peer,
                    hero,
                    pose,
                    issued: [preset.hat, preset.hair, preset.clothes],
                })
            }
            if s.viewers.len() > before {
                s.occupied.push(pair.peer)
            }
        }
        s
    }

    pub fn tick(&mut self, scene: &Scene, st: &mut Status) -> Result<(Vec<u32>, Vec<Item>), Fault> {
        self.budget = MAX_TICK_BYTES;
        let samples = self.sample(scene);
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
        self.project(scene, samples.viewers, groups, &samples.busy, st);
        let mut next = BTreeMap::new();
        for mut a in samples.local {
            let uid = a.id;
            a.id = self.local_ids.get(uid)?;
            next.insert(uid, a);
        }
        for (&id, a) in &self.outbound {
            if samples.busy.contains(&a.channel)
                && !next.contains_key(&id)
                && next.len() < LOCAL_CAP
            {
                next.insert(id, a.clone());
            }
        }
        let mut out = vec![];
        for (uid, a) in &self.outbound {
            if next
                .get(uid)
                .is_none_or(|b| a.hero != b.hero || a.name != b.name || a.channel != b.channel)
            {
                out.push(Item::Leave(a.id))
            }
        }
        for (uid, a) in &next {
            match self.outbound.get(uid) {
                Some(old) if !self.refresh && old == a => {}
                Some(old)
                    if !self.refresh
                        && old.channel == a.channel
                        && old.name == a.name
                        && old.hero == a.hero =>
                {
                    out.push(Item::Move {
                        id: a.id,
                        channel: a.channel,
                        hero: a.hero,
                        pose: a.pose,
                    })
                }
                _ => out.push(Item::Enter(a.clone())),
            }
        }
        st.local = next.len();
        self.outbound = next;
        self.refresh = false;
        Ok((samples.occupied, out))
    }
    pub fn forward(&mut self, scene: &Scene, event: Chat, now: u64) -> Result<Option<Item>, Fault> {
        if event.at.elapsed() > Duration::from_secs(2) || !policy::plain_text(&event.body) {
            return Ok(None);
        }
        let Some(ch) = self.settings.route(event.world, event.channel, true) else {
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
        } else if !public(&cur, event.channel)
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
            id: self.local_ids.get(event.uid)?,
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
        busy: &HashSet<u32>,
        st: &mut Status,
    ) {
        let empty = Arc::new(Group::new());
        let groups: HashMap<_, _> = groups.into_iter().map(|(k, g)| (k, Arc::new(g))).collect();
        let mut cache = HashMap::new();
        let mut retained = HashSet::new();
        // Keep prior Arcs alive for this whole comparison, including under
        // pressure. Cache keys are pointers only within this tick.
        let mut previous = std::mem::take(&mut self.screens);
        for v in viewers {
            retained.insert(v.uid);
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
                .filter(|p| p.visit.generation == v.generation);
            let prior = old.map(|s| &s.actors).unwrap_or(&empty);
            let new = groups.get(&v.room).unwrap_or(&empty);
            let reset = old.is_some_and(|s| s.visit != visit);
            let frames = cache
                .entry((Arc::as_ptr(prior), v.room, reset))
                .or_insert_with(|| delta(prior, new, reset));
            let bytes = frames.iter().map(|(_, b)| b.len()).sum::<usize>();
            if self.budget < bytes
                || !frames
                    .iter()
                    .all(|(id, b)| c.peer.partner_frame(*id, b.clone()))
            {
                st.pressure += 1;
                continue;
            }
            self.budget -= bytes;
            retained.remove(&v.uid);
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
            if retained.contains(&uid)
                || self
                    .settings
                    .rooms
                    .iter()
                    .any(|r| r.local == seen.visit.room && busy.contains(&r.peer))
            {
                self.screens.entry(uid).or_insert(seen);
            } else if !self.screens.contains_key(&uid) && !clear_viewer(scene, uid, &seen) {
                // Team-only rounds hide visitors while retaining the same native room.
                self.screens.insert(uid, seen);
            }
        }
    }
    /// Drop every visitor on an administrative close, link fault or timeout.
    /// Never issue a leave to a new connection or unrelated scene.
    pub fn clear(&mut self, scene: &Scene) -> bool {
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
    delta(&s.actors, &Group::new(), false)
        .into_iter()
        .all(|(id, b)| c.peer.partner_frame(id, b))
}
