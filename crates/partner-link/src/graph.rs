//! RemoteLink discovery over one already-connected neighbour. Names here are
//! routing labels, never socket destinations. A reported edge alone is not
//! proof of life. Only a recent reciprocal path admits a third party.
use crate::{
    ipc::Node,
    policy::{server_name, valid_origin, MAX_NODES, PLAZA},
    wire::Link,
};
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};

const TTL: u64 = 15_000;

struct State {
    version: u64,
    last: u64,
    peers: BTreeSet<String>,
    rooms: BTreeSet<u32>,
    ignored: bool,
    dropped: u64,
}
#[derive(Default)]
pub(crate) struct Graph {
    states: BTreeMap<String, State>,
    hops: BTreeMap<String, u16>,
    ignored: HashSet<String>,
    own: String,
    next_expiry: u64,
    pub changed: bool,
}

impl Graph {
    pub fn new(site: &str, ignored: &[String]) -> Self {
        Self {
            ignored: ignored.iter().map(|s| s.to_lowercase()).collect(),
            own: if site.is_empty() {
                String::new()
            } else {
                format!("Rota&{site}-")
            },
            ..Default::default()
        }
    }
    pub fn local(&self, name: &str) -> bool {
        !self.own.is_empty() && name.starts_with(&self.own)
    }
    pub fn known(&self, name: &str) -> bool {
        self.hops.contains_key(name)
    }
    pub fn permit(&self, name: &str) -> bool {
        self.known(name) && self.states.get(name).is_some_and(|s| !s.ignored)
    }
    pub fn subscribed(&self, name: &str, room: u32) -> bool {
        self.permit(name) && self.states[name].rooms.contains(&room)
    }
    pub fn reject(&mut self, name: &str) {
        if let Some(state) = self.states.get_mut(name) {
            state.dropped = state.dropped.saturating_add(1);
        }
    }
    pub fn state(&mut self, msg: &Link, direct: &str, me: &str, now: u64) -> bool {
        if !msg.has_state
            || msg.state_version == 0
            || !valid_origin(&msg.origin)
            || self.local(&msg.origin)
            || msg.origin == me
            || (msg.origin == direct && !msg.peer_names.iter().any(|n| n == me))
            || self
                .states
                .get(&msg.origin)
                .is_some_and(|s| s.version >= msg.state_version)
            || (msg.origin != direct
                && !self.states.contains_key(&msg.origin)
                && self.states.len() >= MAX_NODES)
        {
            return false;
        }
        let peers: BTreeSet<_> = msg
            .peer_names
            .iter()
            .filter(|n| n.as_str() != me && *n != &msg.origin && !self.local(n) && valid_origin(n))
            .take(MAX_NODES)
            .cloned()
            .collect();
        let rooms = msg
            .subs
            .iter()
            .filter(|n| **n >> 32 == u64::from(PLAZA))
            .map(|n| *n as u32)
            .take(512)
            .collect();
        let old = self.states.get(&msg.origin);
        let changed = old.is_none_or(|s| s.peers != peers);
        self.states.insert(
            msg.origin.clone(),
            State {
                version: msg.state_version,
                last: now,
                peers,
                rooms,
                ignored: self
                    .ignored
                    .contains(&server_name(&msg.origin).to_lowercase()),
                dropped: old.map_or(0, |s| s.dropped),
            },
        );
        if changed {
            self.rebuild(direct);
        }
        true
    }
    pub fn expire(&mut self, direct: &str, now: u64) {
        if now < self.next_expiry {
            return;
        }
        self.next_expiry = now + 250;
        let count = self.states.len();
        self.states
            .retain(|name, s| name == direct || now.saturating_sub(s.last) < TTL);
        if count != self.states.len() {
            self.rebuild(direct);
        }
    }
    fn rebuild(&mut self, direct: &str) {
        let mut hops = BTreeMap::new();
        if self.states.contains_key(direct) {
            hops.insert(direct.to_string(), 1);
            let mut q = VecDeque::from([direct]);
            while let Some(here) = q.pop_front() {
                let next = hops[here] + 1;
                for name in &self.states[here].peers {
                    if hops.contains_key(name) {
                        continue;
                    }
                    if self
                        .states
                        .get(name)
                        .is_some_and(|s| s.peers.contains(here))
                    {
                        hops.insert(name.clone(), next);
                        q.push_back(name);
                    }
                }
            }
        }
        if hops != self.hops {
            self.changed = true;
            self.hops = hops;
        }
    }
    pub fn destinations(&self, direct: &str, room: Option<u32>) -> Vec<String> {
        self.hops
            .keys()
            .filter(|name| {
                if name.as_str() == direct {
                    return false;
                }
                let state = &self.states[*name];
                !state.ignored && room.is_none_or(|n| state.rooms.contains(&n))
            })
            .cloned()
            .collect()
    }
    pub fn status(&self) -> Vec<Node> {
        let mut nodes = self
            .hops
            .iter()
            .map(|(name, hops)| {
                let s = &self.states[name];
                Node {
                    origin: name.clone(),
                    hops: *hops,
                    confirmed: true,
                    ignored: s.ignored,
                    visitors: 0,
                    dropped: s.dropped,
                }
            })
            .collect::<Vec<_>>();
        nodes.sort_by_key(|n| n.hops);
        let mut listed = BTreeSet::new();
        for i in 0..self.hops.len() {
            if nodes.len() >= MAX_NODES {
                break;
            }
            let name = &nodes[i].origin;
            let peers = &self.states[name].peers;
            let distance = nodes[i].hops + 1;
            for n in peers {
                if nodes.len() >= MAX_NODES {
                    break;
                }
                if !self.known(n) && listed.insert(n) {
                    nodes.push(Node {
                        origin: n.clone(),
                        hops: distance,
                        confirmed: false,
                        ignored: self.ignored.contains(&server_name(n).to_lowercase()),
                        visitors: 0,
                        dropped: 0,
                    });
                }
            }
        }
        nodes
    }
}
