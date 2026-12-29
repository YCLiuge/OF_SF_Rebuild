//! Reduced, single-neighbour RemoteLink v2. In particular, this worker is never
//! a route to a second server. Only this instance's fresh heartbeat opens a link.
use crate::{
    ipc::{Avatar, Fault, Item, Pose, Start, Text, Up, MAX_BATCH},
    policy::{nickname, plain_text, MAX_IDS, PLAZA},
    wire::*,
};
use prost::Message;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    time::{SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, Fault>;
#[cfg(test)]
mod tests;

const CAP: usize = 64 * 1024;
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

pub(super) fn pack(m: &Link) -> Result<Vec<u8>> {
    if m.encoded_len() > CAP {
        return Err(Fault::Capacity);
    }
    snap::raw::Encoder::new()
        .compress_vec(&m.encode_to_vec())
        .map_err(|_| Fault::Protocol)
}
fn unpack(buf: &[u8]) -> Result<Link> {
    if buf.len() > CAP || snap::raw::decompress_len(buf).map_err(|_| Fault::Protocol)? > CAP {
        return Err(Fault::Capacity);
    }
    let b = snap::raw::Decoder::new()
        .decompress_vec(buf)
        .map_err(|_| Fault::Protocol)?;
    Link::decode(&b[..]).map_err(|_| Fault::Protocol)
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
    // Use the live directory's display name. Chats cannot override that name.
    name: Option<String>,
    actor: Option<Avatar>,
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
    sent_version: u64,
    seen: Seen,
    directory: HashMap<u32, Entry>,
    pub filtered: u32,
}
impl Bridge {
    pub fn new(start: Start) -> Self {
        let instance = nonce();
        Self {
            start,
            conv: rand::random::<u32>().max(1),
            me: format!("Rota&{}&{}", &instance[..8], timestamp() / 1_000_000_000),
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
        }
    }

    pub fn propose(&self) -> Vec<u8> {
        let mut bytes = vec![1];
        let msg = Hello {
            conv: self.conv,
            server_name: self.me.clone(),
            instance_id: self.instance.clone(),
            protocol_version: 2,
            challenge: self.challenge.clone(),
            ..Default::default()
        };
        msg.encode(&mut bytes).unwrap();
        bytes
    }

    /// Never accept an unsolicited session, including a second PROPOSE.
    pub fn negotiate(&mut self, data: &[u8]) -> Result<Option<Vec<u8>>> {
        let h = Hello::decode(data).map_err(|_| Fault::Protocol)?;
        if self.accepted || h.conv != self.conv {
            return Ok(None);
        }
        if h.protocol_version != 2 || !matches!(h.kind, 1 | 4) {
            return Err(Fault::Protocol);
        }
        if h.server_name.is_empty()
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
        if h.kind == 4 {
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
        if kind == DATA {
            msg.relay_to.push(self.remote.clone())
        }
        msg
    }
    pub fn heartbeat(&mut self, occupied: &[u32]) -> Link {
        let mut m = self.envelope(HEARTBEAT);
        m.has_state = true;
        m.peer_names.push(self.remote.clone());
        for &ch in occupied.iter().filter(|ch| self.start.rooms.contains(ch)) {
            m.subs.push((u64::from(PLAZA) << 32) | u64::from(ch))
        }
        m
    }
    pub fn refresh(&mut self) -> Link {
        self.envelope(SERVERS)
    }

    pub fn receive(
        &mut self,
        buf: &[u8],
        now: u64,
        events: &mut Vec<Up>,
        out: &mut Vec<Item>,
    ) -> Result<()> {
        let m = unpack(buf)?;
        if !self.accepted
            || m.origin != self.remote
            || !m.addrs.is_empty()
            || m.peer_names
                .iter()
                .chain(&m.relay_to)
                .any(|s| s != &self.me)
            || m.player_servers
                .iter()
                .any(|s| !s.is_empty() && s != &self.remote)
        {
            return Err(Fault::Topology);
        }
        if !uuid(&m.id) {
            return Err(Fault::Protocol);
        }
        if !self.seen.fresh(m.id) {
            return Ok(());
        }
        let count = out.len();
        match m.kind {
            HEARTBEAT => {
                if m.has_state && m.state_version > self.beat {
                    if m.peer_names.len() != 1 {
                        return Err(Fault::Topology);
                    }
                    self.beat = m.state_version;
                    if self.last_beat.is_none() {
                        events.push(Up::Ready(nickname(
                            self.remote.split('&').next().unwrap_or_default(),
                        )));
                    }
                    self.last_beat = Some(now);
                }
                return Ok(());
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
            4 => return Err(Fault::Identity),
            _ if self.last_beat.is_none()
                || !m.channel_owner_server.is_empty()
                || m.channel_owner_id != 0 => {}
            PLAYER => {
                if let Some(info) = m.player_info {
                    self.update(info, m.state_version, out)?
                }
            }
            DATA if m.player_servers.is_empty() => match (m.msg_id, &m.datas[..]) {
                (CHAT, [room, sid, cid]) => self.chat(*room, *sid, *cid, &m.payload, out),
                (MOVEMENT, [PLAZA, ch]) if self.start.rooms.contains(ch) => {
                    self.movement(*ch, &m.payload, out)
                }
                _ => {}
            },
            _ => {}
        }
        if out.len() == count {
            self.filtered = self.filtered.saturating_add(1)
        }
        if out.len() > MAX_BATCH {
            return Err(Fault::Capacity);
        }
        Ok(())
    }
    fn update(&mut self, info: Info, version: u64, out: &mut Vec<Item>) -> Result<()> {
        let id = info.player_id;
        if id == 0 || version == 0 {
            return Ok(());
        }
        if self.directory.len() >= MAX_IDS && !self.directory.contains_key(&id) {
            return Err(Fault::Capacity);
        }
        let entry = self.directory.entry(id).or_default();
        if version <= entry.version {
            return Ok(());
        }
        entry.version = version;
        entry.name =
            (!info.offline && !self.start.channels.is_empty()).then(|| nickname(&info.player_name));
        let old = &mut entry.actor;
        let next = if !info.offline
            && info.scene_id == PLAZA
            && self.start.rooms.contains(&info.channel_id)
            && info.dungeon_id == 0
            && info.channel_owner_id == 0
            && info.channel_owner_server.is_empty()
        {
            actor(info)
        } else {
            None
        };
        if *old != next {
            if let Some(a) = &next {
                out.push(Item::Enter(a.clone()))
            } else if old.is_some() {
                out.push(Item::Leave(id))
            }
            *old = next;
        }
        Ok(())
    }
    fn chat(&self, room: u32, sid: u32, cid: u32, b: &[u8], out: &mut Vec<Item>) {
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
        let (channel, name) = match kind {
            0 if sid == PLAZA => {
                let Some(a) = self
                    .directory
                    .get(&m.player_id)
                    .and_then(|e| e.actor.as_ref())
                else {
                    return;
                };
                if a.channel != cid {
                    return;
                }
                (cid, a.name.clone())
            }
            // World chat subscribes to the chat room, never the sender's scene.
            1 if self.start.channels.contains(&room) => {
                let Some(name) = self
                    .directory
                    .get(&m.player_id)
                    .and_then(|e| e.name.as_ref())
                else {
                    return;
                };
                (room, name.clone())
            }
            _ => return,
        };
        out.push(Item::Say(Text {
            id: m.player_id,
            name,
            world: kind == 1,
            channel,
            body: m.text.trim().to_owned(),
        }))
    }
    fn movement(&mut self, channel: u32, b: &[u8], out: &mut Vec<Item>) {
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
            let Some(a) = self
                .directory
                .get_mut(&d.player_id)
                .and_then(|e| e.actor.as_mut())
            else {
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
            return Err(Fault::Protocol);
        }
        let mut links = vec![];
        let mut moves: BTreeMap<u32, Movement> = BTreeMap::new();
        for item in items {
            match item {
                Item::Enter(a)
                    if a.id != 0 && self.start.rooms.contains(&a.channel) && a.pose.valid() =>
                {
                    let mut m = self.envelope(PLAYER);
                    m.player_info = Some(profile(a));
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
                    m.msg_id = CHAT;
                    m.datas = if t.world {
                        vec![t.channel, 0, 0]
                    } else {
                        vec![0, PLAZA, t.channel]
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
                _ => return Err(Fault::Protocol),
            }
        }
        for (ch, flow) in moves {
            let mut m = self.envelope(DATA);
            m.msg_id = MOVEMENT;
            m.datas = vec![PLAZA, ch];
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
fn actor(i: Info) -> Option<Avatar> {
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
        channel: i.channel_id,
        hero: lead.char_id,
        pose,
        issued: [0; 3],
    })
}
fn profile(a: Avatar) -> Info {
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
    Info {
        player_id: a.id,
        player_name: name,
        scene_id: PLAZA,
        channel_id: a.channel,
        avatar_id: 41101,
        scene_player,
        ..Default::default()
    }
}
