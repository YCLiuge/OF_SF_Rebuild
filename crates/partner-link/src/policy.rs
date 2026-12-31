//! Public rooms have a scene and a channel. Older plans omit the plaza scene.
//! Selecting a world chat never implicitly publishes scene membership.
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    net::{Ipv4Addr, SocketAddrV4},
};

pub const PLAZA: u32 = 9999;
pub const MAX_ROOM_CHANNEL: u32 = 99_999;
pub(crate) const MAX_WORLD_CHANNEL: u32 = 9_999;
const ROOM_SHIFT: u32 = 20;
pub const MAX_PARTNERS: usize = 8;
pub const MAX_SUGGESTIONS: usize = 32;
pub const MAX_PAIRS: usize = 32;
pub const MAX_VISITORS: usize = 256;
pub const MAX_IDS: usize = 1024;
pub const MAX_NODES: usize = 128;
pub const MAX_IGNORED: usize = 128;

/// Internal room keys keep the original plaza channel numbers. Only explicitly
/// supported public scenes can occupy the high bits. Never send a key over v2.
pub fn room_key(scene: u32, channel: u32) -> Option<u32> {
    if !(1..=MAX_ROOM_CHANNEL).contains(&channel) {
        return None;
    }
    match scene {
        PLAZA => Some(channel),
        1000..=1003 => Some((scene << ROOM_SHIFT) | channel),
        _ => None,
    }
}

pub fn split_room(key: u32) -> Option<(u32, u32)> {
    let scene = match key >> ROOM_SHIFT {
        0 => PLAZA,
        scene => scene,
    };
    let channel = key & ((1 << ROOM_SHIFT) - 1);
    (room_key(scene, channel)? == key).then_some((scene, channel))
}

/// The part before '&' survives a RemoteLink restart. Match whole names,
/// never a prefix ("East" must not match "East2").
pub fn server_name(origin: &str) -> &str {
    origin.split('&').next().unwrap_or_default().trim()
}
pub fn valid_origin(origin: &str) -> bool {
    let name = server_name(origin);
    !name.is_empty() && name.len() <= 96 && origin.len() <= 144
        && !origin.chars().any(|c| c.is_control() || matches!(c,
            '<'|'>'|'\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}'))
}
pub fn valid_ignored(names: &[String]) -> bool {
    let mut seen = HashSet::new();
    names.len() <= MAX_IGNORED
        && names
            .iter()
            .all(|s| valid_origin(s) && server_name(s) == s && seen.insert(s.to_lowercase()))
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    PendingTcp,
    LinkV2,
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Address {
    pub ip: Ipv4Addr,
    pub port: u16,
}

impl Address {
    pub fn socket(&self) -> SocketAddrV4 {
        SocketAddrV4::new(self.ip, self.port)
    }
    /// Untrusted v2 discovery and web enrollment are restricted to literal
    /// public IPv4. File-only private test routes retain their old policy.
    pub fn public_partner(&self) -> bool {
        let [a, b, c, _] = self.ip.octets();
        self.valid()
            && !self.ip.is_private()
            && !self.ip.is_documentation()
            && !matches!(
                (a, b, c),
                (192, 0, 0)
                    | (192, 31, 196)
                    | (192, 52, 193)
                    | (192, 88, 99)
                    | (192, 175, 48)
                    | (198, 18..=19, _)
            )
    }
    fn valid(&self) -> bool {
        let [a, b, _, _] = self.ip.octets();
        self.port >= 1024
            && a != 0
            && a != 127
            && a < 224
            && !self.ip.is_link_local()
            && !(a == 100 && (64..=127).contains(&b))
    }
}

/// A pinned operator route or an explicit owner-approved public route.
#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Endpoint {
    pub id: String,
    pub label: String,
    pub prefix: String,
    pub note: String,
    pub protocol: Protocol,
    pub addresses: Vec<Address>,
}
pub fn validate_registry(list: &[Endpoint]) -> bool {
    let mut ids = HashSet::new();
    let mut addresses = HashSet::new();
    !list.is_empty()
        && list.len() <= MAX_PARTNERS
        && list.iter().all(|e| {
            (1..=24).contains(&e.id.len())
                && e.id
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
                && ids.insert(&e.id)
                && label(&e.label)
                && e.prefix.len() <= 64
                && e.prefix
                    .chars()
                    .all(|c| !c.is_control() && !"<>&".contains(c))
                && e.note.chars().count() <= 128
                && e.note.chars().all(|c| !c.is_control())
                && (1..=8).contains(&e.addresses.len())
                && e.addresses
                    .iter()
                    .all(|a| a.valid() && addresses.insert(a.socket()))
        })
}

fn label(s: &str) -> bool {
    (1..=12).contains(&s.chars().count())
        && s.trim() == s
        && s.chars()
            .all(|c| c.is_alphanumeric() || " ._-·".contains(c))
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Flow {
    Both,
    Receive,
    Send,
    Visible,
}
impl Flow {
    pub fn allows(self, outbound: bool) -> bool {
        match self {
            Self::Both => true,
            Self::Receive => !outbound,
            Self::Send => outbound,
            Self::Visible => false,
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Pair {
    pub local: u32,
    pub peer: u32,
    pub dir: Flow,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene: Option<u32>,
}
impl Pair {
    pub fn local_key(&self) -> u32 {
        room_key(self.scene.unwrap_or(PLAZA), self.local).unwrap_or(0)
    }
    pub fn peer_key(&self) -> u32 {
        room_key(self.scene.unwrap_or(PLAZA), self.peer).unwrap_or(0)
    }
    fn keys(&self, world: bool) -> Option<(u32, u32)> {
        if world {
            return (self.scene.is_none()
                && self.local != 0
                && (1..=MAX_WORLD_CHANNEL).contains(&self.peer)
                && self.dir != Flow::Visible)
                .then_some((self.local, self.peer));
        }
        let (local, peer) = (self.local_key(), self.peer_key());
        (local != 0 && peer != 0).then_some((local, peer))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub interval_ms: u32,
    pub burst: u32,
    pub repeat: u32,
    pub channel_rate: u32,
    pub peer_rate: u32,
    pub visitors: u32,
    pub movement: u32,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            interval_ms: 500,
            burst: 3,
            repeat: 2,
            channel_rate: 8,
            peer_rate: 30,
            visitors: 32,
            movement: 5,
        }
    }
}
impl Limits {
    fn valid(&self) -> bool {
        (250..=10000).contains(&self.interval_ms)
            && (1..=5).contains(&self.burst)
            && (1..=3).contains(&self.repeat)
            && (1..=15).contains(&self.channel_rate)
            && (self.channel_rate..=50).contains(&self.peer_rate)
            && (1..=32).contains(&self.visitors)
            && (1..=5).contains(&self.movement)
    }
}
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub id: String,
    pub label: String,
    pub address: Address,
    pub protocol: Protocol,
    pub enabled: bool,
    pub presence: bool,
    pub nearby: bool,
    pub world: bool,
    pub rooms: Vec<Pair>,
    pub channels: Vec<Pair>,
    pub limits: Limits,
}
#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub enabled: bool,
    #[serde(default)]
    pub mesh: bool,
    #[serde(default)]
    pub ignored: Vec<String>,
    pub partners: Vec<Settings>,
}

impl Plan {
    pub fn closed(registry: &[Endpoint]) -> Self {
        let first = vec![Pair {
            local: 1,
            peer: 1,
            dir: Flow::Both,
            scene: None,
        }];
        Self {
            enabled: false,
            mesh: false,
            ignored: Vec::new(),
            partners: registry
                .iter()
                .map(|e| Settings {
                    id: e.id.clone(),
                    label: e.label.clone(),
                    address: e.addresses[0].clone(),
                    protocol: e.protocol,
                    enabled: false,
                    presence: true,
                    nearby: true,
                    world: true,
                    rooms: first.clone(),
                    channels: first.clone(),
                    limits: Limits::default(),
                })
                .collect(),
        }
    }
    pub fn validate(
        &self,
        registry: &[Endpoint],
        scene: (u32, u32),
        world: (u32, u32),
    ) -> Result<(), &'static str> {
        if !validate_registry(registry) || self.partners.len() != registry.len() {
            return Err("partner_registry");
        }
        if !valid_ignored(&self.ignored) {
            return Err("partner_ignore");
        }
        if self.enabled && !self.partners.iter().any(|p| p.enabled) {
            return Err("partner_none");
        }
        let mut names = HashSet::new();
        for (e, p) in registry.iter().zip(&self.partners) {
            if e.id != p.id || !e.addresses.contains(&p.address) {
                return Err("partner_address");
            }
            if !label(&p.label) || !names.insert(p.label.to_lowercase()) {
                return Err("partner_label");
            }
            if p.enabled && p.protocol != Protocol::LinkV2 {
                return Err("partner_protocol");
            }
            if !p.limits.valid() {
                return Err("partner_limits");
            }
            if p.nearby && !p.presence
                || p.enabled && !p.presence && !p.world
                || p.presence && p.rooms.is_empty()
                || p.world && p.channels.is_empty()
            {
                return Err("partner_scope");
            }
            for (rows, range, is_world) in [(&p.rooms, scene, false), (&p.channels, world, true)] {
                let mut locals = HashSet::new();
                let mut peers = HashSet::new();
                if rows.len() > MAX_PAIRS
                    || rows.iter().any(|r| {
                        let Some((local, peer)) = r.keys(is_world) else {
                            return true;
                        };
                        !(range.0..=range.1).contains(&r.local)
                            || !locals.insert(local)
                            || !peers.insert(peer)
                    })
                {
                    return Err(if is_world {
                        "partner_world"
                    } else {
                        "partner_room"
                    });
                }
            }
        }
        Ok(())
    }
}

impl Settings {
    /// Nearby traffic uses room keys on both sides. World channels stay raw.
    pub fn route(&self, world: bool, number: u32, outbound: bool) -> Option<u32> {
        let rows = if world && self.world {
            &self.channels
        } else if !world && self.presence && self.nearby {
            &self.rooms
        } else {
            return None;
        };
        rows.iter().find_map(|r| {
            let (local, peer) = r.keys(world)?;
            let (from, to) = if outbound {
                (local, peer)
            } else {
                (peer, local)
            };
            (from == number && r.dir.allows(outbound)).then_some(to)
        })
    }
    pub fn local_room(&self, channel: u32) -> Option<u32> {
        if !self.presence {
            return None;
        }
        self.rooms.iter().find_map(|r| {
            let (local, peer) = r.keys(false)?;
            (peer == channel).then_some(local)
        })
    }
}

/// Public chat only. Reject mixed rich/Mod/emote text as a unit, preserving the
/// exact native message (and its meaning) on the originating server.
pub fn plain_text(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty()
        && s.len() <= 512
        && s.chars().count() <= 150
        && !s.starts_with(['/', '!', '#', '！', '／', '\\'])
        && !s.chars().any(|c| {
            c.is_control()
                || matches!(c,
            '<' | '>' | '[' | ']' | '{' | '}' | '\u{00ad}' | '\u{061c}' | '\u{feff}'
            | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
            | '\u{e000}'..='\u{f8ff}' | '\u{fffc}')
        })
}

pub fn nickname(raw: &str) -> String {
    let text: String = raw
        .chars()
        .filter(|c| c.is_alphanumeric() || " ._·-".contains(*c))
        .take(14)
        .collect();
    let s = text.trim();
    if s.is_empty() {
        "访客".to_owned()
    } else {
        s.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn list() -> Vec<Endpoint> {
        vec![Endpoint {
            id: "pair1".into(),
            label: "访客服".into(),
            prefix: "beef".into(),
            note: String::new(),
            protocol: Protocol::LinkV2,
            addresses: vec![Address {
                ip: Ipv4Addr::new(192, 0, 2, 1),
                port: 11000,
            }],
        }]
    }
    #[test]
    fn off_and_pinned() {
        let a = list();
        let mut v = Plan::closed(&a);
        let ok = |v: &Plan| v.validate(&a, (1, 123), (1, 32)).is_ok();
        assert!(ok(&v) && !v.enabled && !v.partners[0].enabled);
        v.enabled = true;
        assert!(!ok(&v));
        v.partners[0].enabled = true;
        assert!(ok(&v));
        for op in 0..9 {
            let mut tmp = v.clone();
            let p = &mut tmp.partners[0];
            match op {
                0 => p.address.port += 1,
                1 => p.presence = false,
                2 => p.protocol = Protocol::PendingTcp,
                3 => p.rooms.push(p.rooms[0]),
                4 => p.channels[0].dir = Flow::Visible,
                5 => p.channels[0].peer = 0,
                6 => p.channels[0].local = 33,
                7 => p.limits.visitors = 33,
                _ => p.label = " <b>".into(),
            }
            assert!(!ok(&tmp))
        }
        let mut b = list();
        b[0].addresses[0].ip = Ipv4Addr::LOCALHOST;
        assert!(!validate_registry(&b));
    }
    #[test]
    fn names_are_literals_and_old_plans_remain_closed() {
        let old: Plan = serde_json::from_str(r#"{"enabled":false,"partners":[]}"#).unwrap();
        assert!(!old.mesh && old.ignored.is_empty());
        let mut plan = Plan::closed(&list());
        plan.ignored = vec!["BEEf".into(), "测试服".into()];
        assert!(plan.validate(&list(), (1, 5), (1, 5)).is_ok());
        for name in ["", "beEF", "other&42", " xx", "xx\n", "<x>", "xx\u{202e}"] {
            plan.ignored.push(name.to_string());
            assert_eq!(
                plan.validate(&list(), (1, 5), (1, 5)),
                Err("partner_ignore")
            );
            plan.ignored.pop();
        }
    }
    #[test]
    fn separate_scopes() {
        let mut x = Plan::closed(&list()).partners.remove(0);
        x.rooms[0].dir = Flow::Send;
        x.channels[0] = Pair {
            local: 5,
            peer: 8,
            dir: Flow::Receive,
            scene: None,
        };
        assert_eq!(x.route(true, 8, false), Some(5));
        assert_eq!(x.route(true, 5, true), None);
        assert_eq!(x.route(false, 1, false), None);
        assert_eq!(x.route(false, 1, true), Some(1));
        assert_eq!(x.local_room(1), Some(1));
        x.presence = false;
        assert_eq!(x.route(false, 1, true), None);
        assert_eq!(x.local_room(1), None);
        assert_eq!(x.route(true, 8, false), Some(5));
    }

    #[test]
    fn every_public_room_round_trips_and_rejects_noncanonical_numbers() {
        for scene in [PLAZA, 1000, 1001, 1002, 1003] {
            for channel in 1..=99_999 {
                let key = room_key(scene, channel).unwrap();
                assert_eq!(split_room(key), Some((scene, channel)));
                if scene == PLAZA {
                    assert_eq!(key, channel);
                } else {
                    assert_eq!(key, (scene << 20) | channel);
                }
            }
            for channel in [0, 100_000, 1 << 20, (1000 << 20) | 1, u32::MAX] {
                assert_eq!(room_key(scene, channel), None);
            }
        }
        for scene in [0, 1, 999, 1004, 1000 + 4096, u32::MAX] {
            assert_eq!(room_key(scene, 1), None);
        }
        for key in [
            0,
            100_000,
            1000 << 20,
            (1000 << 20) | 100_000,
            (1004 << 20) | 1,
            u32::MAX,
        ] {
            assert_eq!(split_room(key), None);
        }
    }

    #[test]
    fn old_plaza_rows_and_new_scene_rows_share_only_the_requested_scope() {
        let legacy = r#"{"local":1,"peer":8,"dir":"both"}"#;
        let plaza: Pair = serde_json::from_str(legacy).unwrap();
        assert_eq!(plaza.scene, None);
        assert_eq!(serde_json::to_string(&plaza).unwrap(), legacy);
        let stage = Pair {
            scene: Some(1000),
            dir: Flow::Receive,
            ..plaza
        };
        let visible = Pair {
            scene: Some(1001),
            dir: Flow::Visible,
            ..plaza
        };
        assert_eq!(serde_json::to_value(stage).unwrap()["scene"], 1000);
        let registry = list();
        let mut plan = Plan::closed(&registry);
        let validate = |v: &Plan| v.validate(&registry, (1, 20), (1, 10));
        plan.partners[0].rooms = vec![plaza, stage, visible];
        plan.partners[0].channels = vec![plaza];
        assert_eq!(validate(&plan), Ok(()));
        let p = &plan.partners[0];
        for world in [false, true] {
            assert_eq!(p.route(world, 1, true), Some(8));
            assert_eq!(p.route(world, 8, false), Some(1));
        }
        assert_eq!(
            p.route(false, stage.peer_key(), false),
            Some(stage.local_key())
        );
        assert_eq!(p.route(false, stage.local_key(), true), None);
        assert_eq!(p.route(true, stage.peer_key(), false), None);
        assert_eq!(p.route(false, visible.peer_key(), false), None);
        assert_eq!(p.local_room(visible.peer_key()), Some(visible.local_key()));
        assert_eq!(p.local_room(room_key(1003, 8).unwrap()), None);

        for invalid in [
            Pair {
                scene: Some(PLAZA),
                ..plaza
            },
            Pair { local: 2, ..stage },
            Pair { peer: 9, ..stage },
            Pair {
                scene: Some(1004),
                ..plaza
            },
            Pair {
                scene: Some(0),
                ..plaza
            },
            Pair {
                local: 21,
                peer: 9,
                ..stage
            },
            Pair {
                local: 2,
                peer: 100_000,
                ..stage
            },
        ] {
            plan.partners[0].rooms.push(invalid);
            assert_eq!(validate(&plan), Err("partner_room"));
            plan.partners[0].rooms.pop();
        }
        for scene in [Some(PLAZA), Some(1000), Some(0)] {
            plan.partners[0].channels[0].scene = scene;
            assert_eq!(validate(&plan), Err("partner_world"));
            assert_eq!(plan.partners[0].route(true, 8, false), None);
        }
        let invalid = Pair {
            scene: Some(8888),
            ..plaza
        };
        assert_eq!((invalid.local_key(), invalid.peer_key()), (0, 0));
    }

    #[test]
    fn room_limit_is_shared_across_maps() {
        let registry = list();
        let mut plan = Plan::closed(&registry);
        let rows = (0..=MAX_PAIRS).map(|n| Pair {
            scene: Some(1000 + (n % 4) as u32),
            local: 1 + (n / 4) as u32,
            peer: 1 + (n / 4) as u32,
            dir: Flow::Both,
        });
        plan.partners[0].rooms = rows.collect();
        assert_eq!(
            plan.validate(&registry, (1, 20), (1, 10)),
            Err("partner_room")
        );
        plan.partners[0].rooms.pop();
        assert_eq!(plan.validate(&registry, (1, 20), (1, 10)), Ok(()));
    }
}
