//! Pinned UDP neighbour, with optional name-based v2 multi-hop delivery.
//! All items passed to the game are reconstructed from the public fields.
use crate::{
    graph::Graph,
    ipc::{Avatar, Fault, Item, Node, Pose, Start, Text, Up, MAX_BATCH, TRANSIT_BASE, TRANSIT_BIT},
    policy::{
        nickname, plain_text, room_key, server_name, split_room, valid_origin, MAX_IDS,
        MAX_VISITORS,
    },
    wire::*,
};
use prost::Message;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    time::{SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, Fault>;
#[cfg(test)]
mod tests;

const CAP: usize = 64 * 1024;
const LINK_VERSION: u32 = 2;
const PROPOSE: u32 = 0;
const ACCEPT: u32 = 1;
const CONFLICT: u32 = 2;
const REJECT_VERSION: u32 = 3;
const CHALLENGE: u32 = 4;
const HEARTBEAT: u32 = 0;
const SERVERS: u32 = 1;
const PLAYER: u32 = 2;
const DATA: u32 = 3;
const CHAT: u32 = 1936;
const MOVEMENT: u32 = 1206;

fn nonce() -> String {
    format!("{:032x}", rand::random::<u128>())
}
fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
}
fn uuid(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit())
}

// Only envelope IDs may use a dashed UUID. Keep negotiation nonces strict.
// Deduplicate all variants using the same 32 lower-case hex digits.
fn message_key(id: &str) -> Option<String> {
    if uuid(id) {
        return Some(id.to_ascii_lowercase());
    }
    if id.len() == 36
        && id.bytes().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
    {
        return Some(id.replace('-', "").to_ascii_lowercase());
    }
    None
}

pub(super) fn pack(m: &Link) -> Result<Vec<u8>> {
    if m.encoded_len() > CAP {
        return Err(Fault::Capacity);
    }
    snap::raw::Encoder::new()
        .compress_vec(&m.encode_to_vec())
        .map_err(|_| Fault::OutboundFrame)
}
fn unpack(buf: &[u8]) -> Result<Link> {
    if buf.len() > CAP || snap::raw::decompress_len(buf).map_err(|_| Fault::Compression)? > CAP {
        return Err(Fault::Capacity);
    }
    let b = snap::raw::Decoder::new()
        .decompress_vec(buf)
        .map_err(|_| Fault::Compression)?;
    Link::decode(&b[..]).map_err(|_| Fault::EnvelopeFormat)
}

#[derive(Default)]
struct Seen {
    order: VecDeque<String>,
    ids: HashSet<String>,
}
impl Seen {
    fn fresh(&mut self, id: String) -> bool {
        if !self.ids.insert(id.clone()) {
            return false;
        }
        self.order.push_back(id);
        if self.order.len() > 4096 {
            self.ids.remove(&self.order.pop_front().unwrap());
        }
        true
    }
}

#[derive(Default)]
struct Entry {
    version: u64,
    origin: String,
    raw: u32,
    // Use the live directory's display name. Chats cannot override that name.
    name: Option<String>,
    actor: Option<Avatar>,
}

// Offline and out-of-scope reports still order older arrivals, but must not
// occupy live directory slots. An alias can be restored only for its owner.
const RETIRED_LIMIT: usize = MAX_IDS * 4;
type Identity = (String, u32);
#[derive(Default, Clone, Copy)]
struct Retired {
    version: u64,
    alias: Option<u32>,
    sequence: u64,
}
#[derive(Default)]
struct History {
    latest: HashMap<Identity, Retired>,
    order: BTreeMap<u64, Identity>,
    serial: u64,
}
impl History {
    fn remove(&mut self, key: &Identity) -> Option<Retired> {
        let entry = self.latest.remove(key)?;
        self.order.remove(&entry.sequence);
        Some(entry)
    }
    fn record(&mut self, key: Identity, version: u64, alias: Option<u32>) {
        let prior = self.remove(&key);
        if self.latest.len() >= RETIRED_LIMIT {
            if let Some((_, oldest)) = self.order.pop_first() {
                self.latest.remove(&oldest);
            }
        }
        self.serial += 1;
        self.order.insert(self.serial, key.clone());
        self.latest.insert(
            key,
            Retired {
                version,
                alias: alias.or_else(|| prior.and_then(|v| v.alias)),
                sequence: self.serial,
            },
        );
    }
}

pub(super) struct Bridge {
    pub start: Start,
    pub conv: u32,
    pub me: String,
    pub instance: String,
    pub remote: String,
    pub accepted: bool,
    remote_instance: String,
    challenge: String,
    beat: u64,
    pub last_beat: Option<u64>,
    last_refresh: Option<u64>,
    // The reference peer sends SERVERS before its first heartbeat. Hold only
    // bounded public suggestions and publish them only after verifying the link.
    pending_suggestions: Vec<crate::policy::Address>,
    last_suggestions: Option<u64>,
    sent_version: u64,
    seen: Seen,
    directory: HashMap<u32, Entry>,
    graph: Graph,
    // Directory IDs are scoped to a server instance, not globally unique.
    aliases: HashMap<String, HashMap<u32, u32>>,
    retired: History,
    visible: HashSet<u32>,
    waiting: BTreeSet<u32>,
    missed: bool,
    next_id: u32,
    next_report: u64,
    next_sync: u64,
    needs_sync: bool,
    pub filtered: u32,
    pub id_drops: [u32; 2],
}
impl Bridge {
    pub fn new(start: Start) -> Self {
        let instance = nonce();
        let tag = if start.site.is_empty() {
            instance[..8].to_owned()
        } else {
            format!("{}-{}", start.site, &instance[..8])
        };
        Self {
            graph: Graph::new(&start.site, &start.ignored),
            aliases: HashMap::new(),
            retired: History::default(),
            visible: HashSet::new(),
            waiting: BTreeSet::new(),
            missed: false,
            next_id: 1,
            next_report: 0,
            next_sync: 0,
            pending_suggestions: Vec::new(),
            last_suggestions: None,
            needs_sync: false,
            start,
            // Use the same positive 31-bit conversation range as the reference peer.
            conv: (rand::random::<u32>() & 0x7fff_ffff).max(1),
            me: format!("Rota&{}&{}", tag, timestamp() / 1_000_000_000),
            instance,
            remote: String::new(),
            accepted: false,
            remote_instance: String::new(),
            challenge: String::new(),
            beat: 0,
            last_beat: None,
            last_refresh: None,
            sent_version: 0,
            seen: Seen::default(),
            directory: HashMap::new(),
            filtered: 0,
            id_drops: [0; 2],
        }
    }

    pub fn propose(&self) -> Vec<u8> {
        let mut bytes = vec![1];
        let msg = Hello {
            conv: self.conv,
            server_name: self.me.clone(),
            instance_id: self.instance.clone(),
            protocol_version: LINK_VERSION,
            challenge: self.challenge.clone(),
            ..Default::default()
        };
        msg.encode(&mut bytes).unwrap();
        bytes
    }

    /// Only an answer to our current outbound negotiation can advance it.
    /// The caller discards this entire worker (including KCP and the challenge)
    /// before retrying a collision. Never reuse a partially accepted session.
    pub fn negotiate(&mut self, data: &[u8]) -> Result<Option<Vec<u8>>> {
        let h = Hello::decode(data).map_err(|_| Fault::NegotiationFormat)?;
        if self.accepted || h.conv != self.conv {
            return Ok(None);
        }
        if h.kind == REJECT_VERSION {
            return Err(Fault::VersionRejected);
        }
        if h.protocol_version != LINK_VERSION {
            return Err(Fault::VersionMismatch);
        }
        if !matches!(h.kind, PROPOSE | ACCEPT | CONFLICT | CHALLENGE) {
            return Err(Fault::NegotiationType);
        }
        if !valid_origin(&h.server_name)
            || self.graph.local(&h.server_name)
            || h.server_name.len() > 144
            || h.server_name == self.me
            || h.server_name.chars().any(char::is_control)
            || !uuid(&h.instance_id)
            || self.instance == h.instance_id
            || (!self.start.expected_prefix.is_empty()
                && h.server_name.split('&').next() != Some(self.start.expected_prefix.as_str()))
            || (!self.remote.is_empty()
                && (h.server_name != self.remote || h.instance_id != self.remote_instance))
        {
            return Err(Fault::Identity);
        }
        // Simultaneous same-number proposals and explicit conflicts are part
        // of v2. An unsolicited proposal never gives the peer a session.
        if matches!(h.kind, PROPOSE | CONFLICT) {
            return Err(Fault::NegotiationConflict);
        }
        if h.kind == CHALLENGE {
            if h.challenge_for != self.instance || !uuid(&h.challenge) {
                return Err(Fault::Identity);
            }
            self.remote = h.server_name;
            self.remote_instance = h.instance_id;
            self.challenge = h.challenge;
            Ok(Some(self.propose()))
        } else {
            if self.challenge.is_empty() {
                return Err(Fault::Identity);
            }
            self.accepted = true;
            Ok(None)
        }
    }

    fn envelope(&mut self, kind: u32) -> Link {
        let mut msg = Link {
            origin: self.me.clone(),
            id: nonce(),
            kind,
            ..Default::default()
        };
        if matches!(kind, HEARTBEAT | PLAYER) {
            self.sent_version = timestamp().max(self.sent_version + 1);
            msg.state_version = self.sent_version;
        }
        if kind == DATA && !self.start.mesh {
            msg.relay_to.push(self.remote.clone())
        }
        msg
    }
    pub fn heartbeat(&mut self, occupied: &[u32]) -> Link {
        let mut m = self.envelope(HEARTBEAT);
        m.has_state = true;
        m.peer_names.push(self.remote.clone());
        for &key in occupied.iter().filter(|key| self.start.rooms.contains(key)) {
            if let Some((scene, channel)) = split_room(key) {
                m.subs.push((u64::from(scene) << 32) | u64::from(channel));
            }
        }
        m
    }
    fn selected_room(&self, scene: u32, channel: u32) -> Option<u32> {
        room_key(scene, channel).filter(|key| self.start.rooms.contains(key))
    }
    pub fn refresh(&mut self) -> Link {
        self.envelope(SERVERS)
    }

    fn withdraw(&mut self, out: &mut Vec<Item>) {
        if !self.graph.changed {
            return;
        }
        self.graph.changed = false;
        let gone: Vec<_> = self
            .directory
            .values()
            .filter(|e| !self.graph.permit(&e.origin))
            .map(|e| ((e.origin.clone(), e.raw), e.version))
            .collect();
        for (key, version) in gone {
            self.retire(key, version, out);
        }
        // Do not promote another actor from a path being withdrawn.
        self.promote(out);
        // Directory frames may precede the matching heartbeat. Request a
        // coalesced resync, not one request per discovery or per actor.
        self.needs_sync = true;
    }
    pub fn maintain(&mut self, now: u64, out: &mut Vec<Item>) -> (Option<Vec<Node>>, bool) {
        if !self.start.mesh || self.last_beat.is_none() {
            return (None, false);
        }
        self.graph.expire(&self.remote, now);
        self.withdraw(out);
        let sync = self.needs_sync && now >= self.next_sync;
        if sync {
            self.needs_sync = false;
            self.next_sync = now + 5000;
        }
        let nodes = if now >= self.next_report {
            self.next_report = now + 1000;
            let mut nodes = self.graph.status();
            let mut counts = HashMap::new();
            for entry in self.visible.iter().filter_map(|id| self.directory.get(id)) {
                *counts.entry(entry.origin.as_str()).or_insert(0u16) += 1;
            }
            for node in &mut nodes {
                node.visitors = counts
                    .get(node.origin.as_str())
                    .copied()
                    .unwrap_or_default();
            }
            Some(nodes)
        } else {
            None
        };
        (nodes, sync)
    }
    fn known_id(&self, origin: &str, raw: u32) -> Option<u32> {
        if !self.start.mesh {
            return Some(raw);
        }
        self.aliases.get(origin)?.get(&raw).copied()
    }
    fn assign(&mut self, key: &Identity) -> Option<u32> {
        let (origin, raw) = key;
        if let Some(id) = self.known_id(origin, *raw) {
            self.retired.remove(key);
            return Some(id);
        }
        // The limit applies to concurrent entries. A queued IPC frame may
        // still refer to a retired alias, so never give it to a different UID.
        let id = if let Some(id) = self.retired.remove(key).and_then(|r| r.alias) {
            id
        } else {
            if self.next_id >= TRANSIT_BIT {
                return None;
            }
            let id = self.next_id;
            self.next_id += 1;
            if origin.starts_with("Rota&") && *raw >= TRANSIT_BASE {
                id | TRANSIT_BIT
            } else {
                id
            }
        };
        self.aliases
            .entry(origin.clone())
            .or_default()
            .insert(*raw, id);
        Some(id)
    }

    fn hide(&mut self, id: u32, out: &mut Vec<Item>) {
        self.waiting.remove(&id);
        if self.visible.remove(&id) {
            out.push(Item::Leave(id));
        }
    }
    fn retire(&mut self, key: Identity, version: u64, out: &mut Vec<Item>) {
        let (origin, raw) = &key;
        let id = self.known_id(origin, *raw);
        if let Some(id) = id {
            if self.directory.remove(&id).is_some() {
                self.hide(id, out);
                if std::mem::take(&mut self.missed) {
                    self.needs_sync = true;
                }
            }
            if let Some(entries) = self.aliases.get_mut(origin) {
                entries.remove(raw);
                if entries.is_empty() {
                    self.aliases.remove(origin);
                }
            }
        }
        self.retired.record(key, version, id);
    }
    fn promote(&mut self, out: &mut Vec<Item>) {
        while self.visible.len() < MAX_VISITORS {
            let Some(id) = self.waiting.pop_first() else {
                break;
            };
            if let Some(actor) = self.directory.get(&id).and_then(|e| e.actor.as_ref()) {
                self.visible.insert(id);
                out.push(Item::Enter(actor.clone()));
            }
        }
    }

    fn suggestions(&mut self, m: &Link, now: u64, events: &mut Vec<Up>) {
        use crate::policy::{Address, MAX_SUGGESTIONS};
        if !self.start.mesh
            || m.origin != self.remote
            || m.addrs.is_empty()
            || self
                .last_suggestions
                .is_some_and(|t| now.saturating_sub(t) < 5000)
            || self
                .start
                .ignored
                .iter()
                .any(|n| n.to_lowercase() == server_name(&self.remote).to_lowercase())
        {
            return;
        }
        self.last_suggestions = Some(now);
        let mut list = Vec::new();
        for raw in m.addrs.iter().take(MAX_SUGGESTIONS * 4) {
            if raw.len() > 32 {
                continue;
            }
            let Ok(hint) = ServerAddr::decode(raw.as_slice()) else {
                continue;
            };
            let (Ok(ip), Ok(port)) = (hint.host.parse(), u16::try_from(hint.port)) else {
                continue;
            };
            let addr = Address { ip, port };
            if addr.public_partner() && addr != self.start.target && !list.contains(&addr) {
                list.push(addr);
                if list.len() == MAX_SUGGESTIONS {
                    break;
                }
            }
        }
        if self.last_beat.is_none() {
            self.pending_suggestions = list;
        } else if self.graph.permit(&m.origin) {
            events.push(Up::Suggestions(list));
        }
    }

    pub fn receive(
        &mut self,
        buf: &[u8],
        now: u64,
        events: &mut Vec<Up>,
        out: &mut Vec<Item>,
    ) -> Result<()> {
        let m = unpack(buf)?;
        if !self.accepted {
            return Err(Fault::WorkerFrame);
        }
        if self.start.mesh && (m.origin == self.me || self.graph.local(&m.origin)) {
            return Ok(());
        }
        if !self.start.mesh
            && (m.origin != self.remote
                || !m.addrs.is_empty()
                || m.peer_names
                    .iter()
                    .chain(&m.relay_to)
                    .any(|s| s != &self.me)
                || m.player_servers
                    .iter()
                    .any(|s| !s.is_empty() && s != &self.remote))
        {
            return Err(Fault::Topology);
        }
        let Some(key) = message_key(&m.id) else {
            // A neighbour may forward a malformed third-party envelope. Drop it
            // before dedup, route discovery, state changes, or heartbeat renewal.
            // A malformed first direct heartbeat still cannot establish trust.
            let direct = m.origin == self.remote;
            if direct && self.last_beat.is_none() && m.kind == HEARTBEAT {
                return Err(Fault::MessageId);
            }
            let count = &mut self.id_drops[usize::from(!direct)];
            *count = count.saturating_add(1);
            self.filtered = self.filtered.saturating_add(1);
            return Ok(());
        };
        if !self.seen.fresh(key) {
            return Ok(());
        }
        if m.kind == SERVERS {
            self.suggestions(&m, now, events);
        }
        let count = out.len();
        match m.kind {
            HEARTBEAT => {
                let direct = m.origin == self.remote;
                if (!direct && self.last_beat.is_none()) || !m.has_state {
                    return Ok(());
                }
                if !self.start.mesh && m.peer_names.len() != 1 {
                    return Err(Fault::Topology);
                }
                if !self.graph.state(&m, &self.remote, &self.me, now) {
                    return Ok(());
                }
                if self.start.mesh {
                    self.withdraw(out);
                }
                if direct && m.state_version > self.beat {
                    self.beat = m.state_version;
                    if self.last_beat.is_none() {
                        self.needs_sync = false; // Ready sends the initial directory request.
                        self.next_sync = now + 1000;
                        events.push(Up::Ready(nickname(server_name(&self.remote))));
                        if !self.pending_suggestions.is_empty() && self.graph.permit(&self.remote) {
                            events.push(Up::Suggestions(std::mem::take(
                                &mut self.pending_suggestions,
                            )));
                        }
                    }
                    self.last_beat = Some(now);
                }
                return Ok(());
            }
            _ if self.last_beat.is_none() || !self.graph.permit(&m.origin) => {
                self.graph.reject(&m.origin);
            }
            SERVERS => {
                if self.last_beat.is_some()
                    && self
                        .last_refresh
                        .is_none_or(|t| now.saturating_sub(t) >= 5000)
                {
                    self.last_refresh = Some(now);
                    events.push(Up::Refresh)
                }
                return Ok(());
            }
            4 if m.origin == self.remote => return Err(Fault::Identity),
            _ if !m.channel_owner_server.is_empty() || m.channel_owner_id != 0 => {}
            PLAYER => {
                if let Some(info) = m.player_info {
                    self.update(&m.origin, info, m.state_version, out)?
                }
            }
            DATA if m.player_servers.is_empty() => match (m.msg_id, &m.datas[..]) {
                (CHAT, [room, sid, cid]) => {
                    self.chat(&m.origin, *room, *sid, *cid, &m.payload, out)
                }
                (MOVEMENT, [scene, ch]) => {
                    if let Some(key) = self.selected_room(*scene, *ch) {
                        self.movement(&m.origin, key, &m.payload, out)
                    }
                }
                _ => {}
            },
            _ => {}
        }
        if out.len() == count {
            self.filtered = self.filtered.saturating_add(1)
        }
        if out.len() > MAX_BATCH + crate::policy::MAX_VISITORS {
            return Err(Fault::Capacity);
        }
        Ok(())
    }
    fn update(
        &mut self,
        origin: &str,
        mut info: Info,
        version: u64,
        out: &mut Vec<Item>,
    ) -> Result<()> {
        if info.player_id == 0 || version == 0 {
            return Ok(());
        }
        let raw = info.player_id;
        let key = (origin.to_owned(), raw);
        let active = self
            .known_id(origin, raw)
            .and_then(|id| self.directory.get(&id));
        if active.is_some_and(|e| version <= e.version)
            || self
                .retired
                .latest
                .get(&key)
                .is_some_and(|e| version <= e.version)
        {
            return Ok(());
        }
        if origin != self.remote {
            let tag: String = nickname(server_name(origin)).chars().take(6).collect();
            info.player_name = format!("{tag}·{}", nickname(&info.player_name));
        }
        let name =
            (!info.offline && !self.start.channels.is_empty()).then(|| nickname(&info.player_name));
        let next = if !info.offline
            && info.dungeon_id == 0
            && info.channel_owner_id == 0
            && info.channel_owner_server.is_empty()
        {
            self.selected_room(info.scene_id, info.channel_id)
                .and_then(|key| actor(info, key))
        } else {
            None
        };
        if name.is_none() && next.is_none() {
            self.retire(key, version, out);
            self.promote(out);
            return Ok(());
        }
        if active.is_none() && self.directory.len() >= MAX_IDS {
            if !self.start.mesh {
                return Err(Fault::Capacity);
            }
            // Ask for a new snapshot once there is space. Never evict a live
            // identity or let an older report take this one's place.
            self.missed = true;
            self.retired.record(key, version, None);
            self.graph.reject(origin);
            return Ok(());
        }
        let Some(id) = self.assign(&key) else {
            self.graph.reject(origin);
            return Ok(());
        };
        let next = next.map(|mut a| {
            a.id = id;
            a
        });
        let entry = self.directory.entry(id).or_default();
        entry.version = version;
        entry.origin = key.0;
        entry.raw = raw;
        entry.name = name;
        if entry.actor != next {
            entry.actor = next;
            if let Some(a) = &entry.actor {
                if self.visible.contains(&id) {
                    out.push(Item::Enter(a.clone()));
                } else {
                    self.waiting.insert(id);
                }
            } else {
                self.hide(id, out);
            }
            self.promote(out);
        }
        Ok(())
    }
    fn chat(&self, origin: &str, room: u32, sid: u32, cid: u32, b: &[u8], out: &mut Vec<Item>) {
        if b.len() > 2048 {
            return;
        }
        let Ok(Chat {
            status: 0 | 1,
            kind,
            msg: Some(m),
        }) = Chat::decode(b)
        else {
            return;
        };
        if m.expression != 0 || m.player_id == 0 || !plain_text(&m.text) {
            return;
        }
        let Some(id) = self.known_id(origin, m.player_id) else {
            return;
        };
        let (channel, name) = match kind {
            0 if self.visible.contains(&id) => {
                let Some(a) = self.directory.get(&id).and_then(|e| e.actor.as_ref()) else {
                    return;
                };
                if self.selected_room(sid, cid) != Some(a.channel) {
                    return;
                }
                (a.channel, a.name.clone())
            }
            // World chat subscribes to the chat room, never the sender's scene.
            1 if self.start.channels.contains(&room) => {
                let Some(name) = self.directory.get(&id).and_then(|e| e.name.as_ref()) else {
                    return;
                };
                (room, name.clone())
            }
            _ => return,
        };
        out.push(Item::Say(Text {
            id,
            name,
            world: kind == 1,
            channel,
            body: m.text.trim().to_owned(),
        }))
    }
    fn movement(&mut self, origin: &str, channel: u32, b: &[u8], out: &mut Vec<Item>) {
        let Ok(Movement {
            status: 0 | 1,
            data,
        }) = Movement::decode(b)
        else {
            return;
        };
        if data.len() > MAX_BATCH {
            return;
        }
        for d in data {
            let Some(id) = self.known_id(origin, d.player_id) else {
                continue;
            };
            let Some(a) = self.directory.get_mut(&id).and_then(|e| e.actor.as_mut()) else {
                continue;
            };
            if channel != a.channel {
                continue;
            }
            let newest = d
                .data
                .into_iter()
                .rev()
                .flat_map(|r| r.characters)
                .find(|c| c.char_id == a.hero);
            if let Some(c) = newest {
                let mut next = a.pose;
                let last = c.properties.into_iter().next_back().unwrap_or_default();
                if let Some(p) = c.pos.or(last.pos) {
                    next.pos = coords(p)
                }
                if let Some(r) = c.rot.or(last.rot) {
                    next.rot = coords(r)
                }
                if next.valid() && next != a.pose {
                    a.pose = next;
                    if !self.visible.contains(&id) {
                        continue;
                    }
                    out.push(Item::Move {
                        id: a.id,
                        channel,
                        hero: a.hero,
                        pose: next,
                    })
                }
            }
        }
    }

    pub fn transmit(&mut self, items: Vec<Item>) -> Result<Vec<Link>> {
        if self.last_beat.is_none() || items.len() > MAX_BATCH {
            return Err(Fault::OutboundFrame);
        }
        let mut links = vec![];
        let mut moves: BTreeMap<u32, Movement> = BTreeMap::new();
        for item in items {
            match item {
                Item::Enter(a)
                    if a.id != 0 && self.start.rooms.contains(&a.channel) && a.pose.valid() =>
                {
                    let mut m = self.envelope(PLAYER);
                    m.player_info = Some(profile(a)?);
                    links.push(m)
                }
                Item::Leave(id) if id != 0 => {
                    let mut m = self.envelope(PLAYER);
                    m.player_info = Some(Info {
                        player_id: id,
                        offline: true,
                        ..Default::default()
                    });
                    links.push(m)
                }
                Item::Move {
                    id,
                    channel,
                    hero,
                    pose,
                } if id != 0 && self.start.rooms.contains(&channel) && pose.valid() => {
                    let flow = moves.entry(channel).or_default();
                    flow.status = 1;
                    flow.data.push(Sync {
                        player_id: id,
                        data: vec![Record {
                            characters: vec![Character {
                                char_id: hero,
                                pos: vector(pose.pos),
                                rot: vector(pose.rot),
                                properties: vec![],
                            }],
                        }],
                    })
                }
                Item::Say(t)
                    if t.id != 0
                        && plain_text(&t.body)
                        && (if t.world {
                            &self.start.channels
                        } else {
                            &self.start.rooms
                        })
                        .contains(&t.channel) =>
                {
                    let mut m = self.envelope(DATA);
                    if self.start.mesh {
                        m.relay_to = self.graph.destinations(&self.remote, None);
                    }
                    m.msg_id = CHAT;
                    m.datas = if t.world {
                        vec![t.channel, 0, 0]
                    } else {
                        let (scene, channel) = split_room(t.channel).ok_or(Fault::OutboundFrame)?;
                        vec![0, scene, channel]
                    };
                    m.payload = Chat {
                        status: 1,
                        kind: t.world as i32,
                        msg: Some(MessageBody {
                            player_id: t.id,
                            head: 41101,
                            name: nickname(&t.name),
                            text: t.body,
                            send_time: (timestamp() / 1_000_000) as i64,
                            ..Default::default()
                        }),
                    }
                    .encode_to_vec();
                    links.push(m)
                }
                _ => return Err(Fault::OutboundFrame),
            }
        }
        for (ch, flow) in moves {
            let (scene, channel) = split_room(ch).ok_or(Fault::OutboundFrame)?;
            let mut m = if self.start.mesh {
                // v2 handles the packet locally at every hop. An empty relay
                // list still delivers to the direct neighbour.
                let targets = self.graph.destinations(&self.remote, Some(ch));
                if targets.is_empty() && !self.graph.subscribed(&self.remote, ch) {
                    continue;
                }
                let mut m = self.envelope(DATA);
                m.relay_to = targets;
                m
            } else {
                self.envelope(DATA)
            };
            m.msg_id = MOVEMENT;
            m.datas = vec![scene, channel];
            m.payload = flow.encode_to_vec();
            links.push(m)
        }
        Ok(links)
    }
}
fn coords(v: Vector) -> [i32; 4] {
    [v.x, v.y, v.z, v.decimal_places as i32]
}
fn vector(v: [i32; 4]) -> Option<Vector> {
    Some(Vector {
        x: v[0],
        y: v[1],
        z: v[2],
        decimal_places: v[3] as u32,
    })
}
fn actor(i: Info, key: u32) -> Option<Avatar> {
    if i.scene_player.len() > 24 * 1024 {
        return None;
    }
    let player = ScenePlayer::decode(i.scene_player.as_slice()).ok()?;
    if player.player_id != 0 && i.player_id != player.player_id {
        return None;
    }
    let lead = player.team?.char1?;
    let pose = Pose {
        pos: coords(lead.pos?),
        rot: coords(lead.rot.unwrap_or_default()),
    };
    (lead.char_id != 0 && pose.valid()).then(|| Avatar {
        id: i.player_id,
        name: nickname(&i.player_name),
        channel: key,
        hero: lead.char_id,
        pose,
        issued: [0; 3],
    })
}
fn profile(a: Avatar) -> Result<Info> {
    let (scene_id, channel_id) = split_room(a.channel).ok_or(Fault::OutboundFrame)?;
    let name = nickname(&a.name);
    let scene_player = ScenePlayer {
        player_id: a.id,
        player_name: name.clone(),
        team: Some(Team {
            char1: Some(Hero {
                preset: Some(Preset {
                    hat: a.issued[0],
                    hair: a.issued[1],
                    clothes: a.issued[2],
                }),
                char_id: a.hero,
                pos: vector(a.pose.pos),
                rot: vector(a.pose.rot),
                char_lv: 1,
                weapon_id: 0,
            }),
        }),
    }
    .encode_to_vec();
    Ok(Info {
        player_id: a.id,
        player_name: name,
        scene_id,
        channel_id,
        avatar_id: 41101,
        scene_player,
        ..Default::default()
    })
}
