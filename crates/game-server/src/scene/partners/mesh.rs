//! Split horizon between disjoint RemoteLink networks. Only validated public
//! snapshots and rate-limited text cross this switch. No raw packets, endpoints,
//! game connections or credentials. All work here is bounded, outside game ticks.
use super::{
    projection::{room_pairs, Aliases},
    throttle::Throttle,
    Status,
};
use of_partner_link::{
    ipc::{Avatar, Item, Node, Text, MAX_BATCH, TRANSIT_BASE},
    policy::{self, Settings},
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) const RELAY_CAP: usize = 32;
const CHAT_CAP: usize = 64;
type Visitors = Arc<Vec<Avatar>>;

#[derive(Default)]
struct Port {
    // The same network may be reachable via several approved addresses.
    origins: BTreeSet<String>,
    standby: bool,
    visitors: Visitors,
    chat: VecDeque<(usize, Instant, Text)>,
}

#[derive(Default)]
pub(super) struct Board {
    ports: BTreeMap<usize, Port>,
}

#[derive(Default)]
pub(super) struct Batch {
    pub visitors: Vec<Visitors>,
    pub chat: Vec<Text>,
    pub standby: bool,
    pub skipped: usize,
}

impl Board {
    pub fn update(&mut self, index: usize, nodes: &[Node]) {
        let origins = nodes
            .iter()
            .filter(|n| n.confirmed)
            .map(|n| n.origin.clone())
            .collect();
        let p = self.ports.entry(index).or_default();
        if p.origins != origins {
            p.origins = origins;
            self.elect();
        }
    }
    pub fn remove(&mut self, index: usize) {
        self.ports.remove(&index);
        for p in self.ports.values_mut() {
            p.chat.retain(|(source, _, _)| *source != index);
        }
        self.elect();
    }
    fn elect(&mut self) {
        // The first configured route wins any overlap. Never bridge two
        // routes that report the same source, even during a topology change.
        let mut covered = BTreeSet::new();
        let mut inactive = BTreeSet::new();
        for (&index, p) in &mut self.ports {
            p.standby = p.origins.is_empty() || !covered.is_disjoint(&p.origins);
            if p.standby {
                inactive.insert(index);
                p.visitors = Default::default();
                p.chat.clear();
            }
            covered.extend(p.origins.iter().cloned());
        }
        for p in self.ports.values_mut() {
            p.chat.retain(|(i, _, _)| !inactive.contains(i));
        }
    }
    pub fn exchange(&mut self, index: usize, visitors: Vec<Avatar>, messages: Vec<Text>) -> Batch {
        let mut result = Batch::default();
        let Some(port) = self.ports.get_mut(&index).filter(|p| !p.standby) else {
            return Batch {
                standby: true,
                ..result
            };
        };
        port.visitors = Arc::new(visitors);
        let now = Instant::now();
        let pending = std::mem::take(&mut port.chat);
        let mut active = BTreeSet::new();
        for (&i, p) in &mut self.ports {
            if i == index || p.standby {
                continue;
            }
            active.insert(i);
            result.visitors.push(p.visitors.clone());
            for msg in &messages {
                if p.chat.len() >= CHAT_CAP {
                    result.skipped += 1;
                    break;
                }
                p.chat.push_back((index, now, msg.clone()));
            }
        }
        for (from, at, msg) in pending {
            if active.contains(&from) && now.saturating_duration_since(at) <= Duration::from_secs(2)
            {
                result.chat.push(msg);
            } else {
                result.skipped += 1;
            }
        }
        result
    }
}

pub(super) fn delta(
    old: &BTreeMap<u32, Avatar>,
    next: &BTreeMap<u32, Avatar>,
    refresh: bool,
    out: &mut Vec<Item>,
) {
    for (uid, a) in old {
        if next
            .get(uid)
            .is_none_or(|b| a.hero != b.hero || a.name != b.name || a.channel != b.channel)
        {
            out.push(Item::Leave(a.id));
        }
    }
    for (uid, a) in next {
        match old.get(uid) {
            Some(b) if !refresh && b == a => {}
            Some(b)
                if !refresh && b.hero == a.hero && b.name == a.name && b.channel == a.channel =>
            {
                out.push(Item::Move {
                    id: a.id,
                    channel: a.channel,
                    hero: a.hero,
                    pose: a.pose,
                });
            }
            _ => out.push(Item::Enter(a.clone())),
        }
    }
}

/// Namespace exported guests separately from local player aliases. Rota
/// workers recognise this band only for Rota-origin packets and refuse a
/// second bridge. Stock RemoteLink still handles its own multi-hop paths.
pub(super) struct Relay {
    ids: Aliases,
    outbound: BTreeMap<u32, Avatar>,
}
impl Default for Relay {
    fn default() -> Self {
        Self {
            ids: Aliases::new(
                TRANSIT_BASE + rand::random::<u32>() % 80_000_000,
                1_000_000_000,
            ),
            outbound: Default::default(),
        }
    }
}
impl Relay {
    pub fn presence(
        &mut self,
        settings: &Settings,
        batch: &Batch,
        refresh: bool,
        out: &mut Vec<Item>,
        st: &mut Status,
    ) {
        let mut next = BTreeMap::new();
        let mut per_room = BTreeMap::new();
        if settings.presence && !batch.standby {
            for source in &batch.visitors {
                for a in source.iter() {
                    if next.len() >= RELAY_CAP {
                        break;
                    }
                    let Some((_, peer)) =
                        room_pairs(settings).find(|&(local, _)| local == a.channel)
                    else {
                        continue;
                    };
                    let count = per_room.entry(peer).or_insert(0u32);
                    if *count >= settings.limits.visitors {
                        continue;
                    }
                    let Ok(alias) = self.ids.get(a.id, |key| {
                        self.outbound.contains_key(&key) || next.contains_key(&key)
                    }) else {
                        st.pressure += 1;
                        continue;
                    };
                    let mut routed = a.clone();
                    routed.id = alias;
                    routed.channel = peer;
                    next.insert(a.id, routed);
                    *count += 1;
                }
            }
        }
        delta(&self.outbound, &next, refresh, out);
        self.outbound = next;
        st.relayed = self.outbound.len();
    }
    pub fn messages(
        &mut self,
        settings: &Settings,
        messages: Vec<Text>,
        out: &mut Vec<Item>,
        sent: &mut Throttle,
        now: u64,
        st: &mut Status,
    ) {
        for mut t in messages {
            let Some(ch) = settings.route(t.world, t.channel, true) else {
                continue;
            };
            if !policy::plain_text(&t.body)
                || !t.world && !self.outbound.get(&t.id).is_some_and(|a| a.channel == ch)
            {
                continue;
            }
            if out.len() >= MAX_BATCH {
                st.pressure += 1;
                continue;
            }
            let Ok(alias) = self.ids.get(t.id, |key| self.outbound.contains_key(&key)) else {
                st.pressure += 1;
                continue;
            };
            t.id = alias;
            t.channel = ch;
            if sent.admit(&settings.limits, &t, now) {
                out.push(Item::Say(t));
                st.relay_chat += 1;
            } else {
                st.filtered += 1;
            }
        }
    }
}

#[test]
fn relay_selects_map_specific_subscriptions_quotas_and_chat_authors() {
    use super::projection::{same_numbered_rooms, Projection};
    use crate::scene::Scene;
    use of_partner_link::{
        ipc::Pose,
        policy::{room_key, Flow},
    };
    let mut settings = same_numbered_rooms();
    settings.rooms[0].dir = Flow::Visible;
    settings.rooms[1].dir = Flow::Send;
    let local = room_key(1000, 1).unwrap();
    let remote = room_key(1000, 8).unwrap();
    let other = room_key(1001, 1).unwrap();
    let scene = Scene::new();
    let mut projection = Projection::new(settings, 1);
    projection.enable_transit();
    let mut status = Status::default();
    let visitor = |id, channel| Avatar {
        id,
        channel,
        hero: 101001,
        name: "小林".into(),
        pose: Pose::default(),
        issued: [0; 3],
    };
    let speech = |id, channel| Text {
        id,
        channel,
        name: "小林".into(),
        world: false,
        body: "附近".into(),
    };
    let mut batch = Batch {
        visitors: vec![Arc::new(vec![
            visitor(1, 1),
            visitor(2, local),
            visitor(3, local),
            visitor(4, other),
        ])],
        ..Default::default()
    };
    let (subs, mut items) = projection.routed_tick(&scene, &mut status, &batch).unwrap();
    assert_eq!(subs, [8, remote]);
    let [Item::Enter(plaza), Item::Enter(stage)] = items.as_slice() else {
        panic!("expected one visitor per mapped room")
    };
    assert_eq!((plaza.channel, stage.channel), (8, remote));
    let stage_id = stage.id;
    projection.transit_chat(
        vec![
            speech(1, 1),
            speech(1, local),
            speech(3, local),
            speech(4, other),
            speech(2, local),
        ],
        &mut items,
        1,
        &mut status,
    );
    assert!(matches!(&items[2..], [Item::Say(t)] if t.channel == remote && t.id == stage_id));
    batch.visitors = vec![Arc::new(vec![visitor(1, 1)])];
    let (subs, mut items) = projection.routed_tick(&scene, &mut status, &batch).unwrap();
    assert_eq!(subs, [8]);
    projection.transit_chat(vec![speech(2, local)], &mut items, 2000, &mut status);
    assert_eq!(items, [Item::Leave(stage_id)]);
}
