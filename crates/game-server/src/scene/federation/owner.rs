use super::{actor::Actor, Scope};
use anyhow::{bail, ensure, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub(super) const LEASE: Duration = Duration::from_secs(6);
pub(super) const MAX_ACTORS: usize = 512;
type RoomKey = (u32, u32);

#[derive(Deserialize)]
#[serde(tag = "op", deny_unknown_fields)]
enum Request {
    #[serde(rename = "scene.publish")]
    Publish {
        epoch: i64,
        sequence: i64,
        actors: Vec<Actor>,
    },
    #[serde(rename = "scene.renew")]
    Renew {
        epoch: i64,
        sequence: i64,
        boot: String,
    },
    #[serde(rename = "scene.read")]
    Read { source: String },
}

#[derive(Default)]
struct Snapshot {
    rows: Vec<Actor>,
    by_uid: HashMap<u32, usize>,
    rooms: HashMap<RoomKey, Vec<usize>>,
}

impl Snapshot {
    fn new(rows: Vec<Actor>, range: (u32, u32), scope: &Scope) -> Result<Self> {
        ensure!(rows.len() <= MAX_ACTORS, "world actor limit exceeded");
        let mut by_uid = HashMap::with_capacity(rows.len());
        let mut rooms: HashMap<RoomKey, Vec<usize>> = HashMap::new();
        for (i, actor) in rows.iter().enumerate() {
            actor.validate(range)?;
            ensure!(
                scope.owns(actor.room) && by_uid.insert(actor.uid, i).is_none(),
                "invalid room or duplicate actor"
            );
            rooms.entry(actor.room).or_default().push(i);
        }
        Ok(Self {
            rows,
            by_uid,
            rooms,
        })
    }

    fn changed_rooms(&self, old: &Self) -> HashSet<RoomKey> {
        let mut changed = HashSet::new();
        for actor in &self.rows {
            let before = old.by_uid.get(&actor.uid).map(|i| &old.rows[*i]);
            if before != Some(actor) {
                changed.insert(actor.room);
                if let Some(previous) = before {
                    changed.insert(previous.room);
                }
            }
        }
        for previous in &old.rows {
            if !self.by_uid.contains_key(&previous.uid) {
                changed.insert(previous.room);
            }
        }
        changed
    }

    fn shares_room(&self, other: &Self) -> bool {
        let (smaller, larger) = if self.rooms.len() <= other.rooms.len() {
            (&self.rooms, &other.rooms)
        } else {
            (&other.rooms, &self.rooms)
        };
        smaller.keys().any(|room| larger.contains_key(room))
    }

    fn projection(&self, reader: &Self) -> Vec<&Actor> {
        // Indices refer to the incoming wire order, including interleaved rooms.
        // Touch only the smaller room index and the matching rows. The fixed
        // bitmap restores order without sorting or scanning unrelated actors.
        let mut selected = [0_u64; MAX_ACTORS.div_ceil(64)];
        let mut select = |indices: &[usize]| {
            for &i in indices {
                selected[i / 64] |= 1_u64 << (i % 64);
            }
        };
        if reader.rooms.len() < self.rooms.len() {
            for room in reader.rooms.keys() {
                if let Some(indices) = self.rooms.get(room) {
                    select(indices);
                }
            }
        } else {
            for (room, indices) in &self.rooms {
                if reader.rooms.contains_key(room) {
                    select(indices);
                }
            }
        }
        let mut rows = Vec::new();
        for (block, mut bits) in selected.into_iter().enumerate() {
            while bits != 0 {
                rows.push(&self.rows[block * 64 + bits.trailing_zeros() as usize]);
                bits &= bits - 1;
            }
        }
        rows
    }
}

#[derive(Default)]
struct State {
    revision: u64,
    publications: BTreeMap<String, Publication>,
}

struct Publication {
    // A live owner keeps each origin's high-water mark even after lease expiry.
    // WORLD/1 full publications carry no owner boot nonce. A freshly restarted
    // owner can compare origin stamps only after its first full publication.
    stamp: (i64, i64),
    expires: Instant,
    actors: Arc<Snapshot>,
    // Directional: a movement invalidates every interested reader of this source.
    sources: BTreeMap<String, u64>,
}

impl State {
    fn expire(&mut self, now: Instant) {
        let expired: Vec<_> = self
            .publications
            .iter()
            .filter(|(_, p)| p.expires <= now && !p.actors.rooms.is_empty())
            .map(|(node, _)| node.clone())
            .collect();
        for node in expired {
            let p = self.publications.get_mut(&node).unwrap();
            p.actors = Arc::default();
            p.sources.clear();
            // Keep the high-water mark; delayed pre-expiry publications cannot resurrect ghosts.
            for peer in self.publications.values_mut() {
                peer.sources.remove(&node);
            }
        }
    }

    fn publish(
        &mut self,
        node: &str,
        actors: Snapshot,
        stamp: (i64, i64),
        now: Instant,
    ) -> Result<()> {
        ensure!(
            self.publications.get(node).is_none_or(|p| stamp > p.stamp),
            "stale world snapshot"
        );
        let old = self.publications.remove(node);
        let mut incoming = old.unwrap_or_else(|| Publication {
            stamp,
            expires: now,
            actors: Arc::default(),
            sources: BTreeMap::new(),
        });
        let changed = actors.changed_rooms(&incoming.actors);
        if !changed.is_empty() {
            self.revision += 1;
            // Only rooms whose occupancy went to or from zero can change
            // which source projections the publishing node itself subscribes to.
            let subscribed: Vec<_> = changed
                .iter()
                .filter(|room| {
                    actors.rooms.contains_key(*room) != incoming.actors.rooms.contains_key(*room)
                })
                .collect();
            for (peer, p) in &mut self.publications {
                if !changed.iter().any(|room| p.actors.rooms.contains_key(room)) {
                    continue;
                }
                if !actors.shares_room(&p.actors) {
                    p.sources.remove(node);
                    incoming.sources.remove(peer);
                } else {
                    p.sources.insert(node.to_owned(), self.revision);
                    if subscribed
                        .iter()
                        .any(|room| p.actors.rooms.contains_key(*room))
                    {
                        incoming.sources.insert(peer.clone(), self.revision);
                    }
                }
            }
        }
        incoming.stamp = stamp;
        incoming.expires = now + LEASE;
        incoming.actors = Arc::new(actors);
        self.publications.insert(node.to_owned(), incoming);
        Ok(())
    }
}

pub(super) struct Owner {
    boot: String,
    state: Mutex<State>,
    ranges: BTreeMap<String, (u32, u32)>,
    scope: Scope,
}

impl Owner {
    pub fn new(ranges: BTreeMap<String, (u32, u32)>, scope: Scope) -> Self {
        Self {
            boot: format!("{:032x}", rand::random::<u128>()),
            state: Mutex::default(),
            ranges,
            scope,
        }
    }

    pub fn exchange(&self, node: &str, raw: Value) -> Result<Value> {
        self.request(node, raw, Instant::now)
    }

    fn request(&self, node: &str, raw: Value, clock: impl FnOnce() -> Instant) -> Result<Value> {
        let range = *self
            .ranges
            .get(node)
            .ok_or_else(|| anyhow::anyhow!("unknown source"))?;
        let request = serde_json::from_value::<Request>(raw)?;
        // Parsing and row validation never block concurrent heartbeats or room reads.
        let (stamp, published, renew, read) = match request {
            Request::Publish {
                epoch,
                sequence,
                actors,
            } => (
                (epoch, sequence),
                Some(Snapshot::new(actors, range, &self.scope)?),
                None,
                None,
            ),
            Request::Renew {
                epoch,
                sequence,
                boot,
            } => ((epoch, sequence), None, Some(boot), None),
            Request::Read { source } => ((0, 0), None, None, Some(source)),
        };
        let mut state = self.state.lock().unwrap();
        let now = clock();
        state.expire(now);
        if let Some(source) = read {
            ensure!(
                node != source && self.ranges.contains_key(&source),
                "unknown remote source"
            );
            let projection = state.publications.get(node).and_then(|reader| {
                Some((
                    *reader.sources.get(&source)?,
                    reader.actors.clone(),
                    state.publications.get(&source)?.actors.clone(),
                ))
            });
            drop(state);
            let Some((revision, reader, target)) = projection else {
                return Ok(json!({"revision":0,"actors":[]}));
            };
            let rows = target.projection(&reader);
            return Ok(json!({"revision":revision,"actors":rows}));
        }
        ensure!(stamp.0 > 0 && stamp.1 > 0, "invalid world generation");
        if let Some(actors) = published {
            state.publish(node, actors, stamp, now)?;
        } else {
            let Some(p) = state.publications.get_mut(node) else {
                bail!("resubmit a full snapshot")
            };
            ensure!(
                renew.as_ref() == Some(&self.boot)
                    && p.expires > now
                    && stamp.0 == p.stamp.0
                    && stamp > p.stamp,
                "resubmit a full snapshot"
            );
            p.expires = now + LEASE;
            p.stamp = stamp;
        }
        Ok(json!({"boot":self.boot,"sources":state.publications[node].sources}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn owner() -> Owner {
        Owner::new(
            BTreeMap::from([
                ("a".into(), (100001, 101000)),
                ("b".into(), (200001, 201000)),
            ]),
            Scope {
                channels: (1, 99),
                stripes: BTreeMap::from([(9999, (0, 1))]),
            },
        )
    }
    fn actor(uid: u32, channel: u32, z: i32) -> Value {
        json!([
            uid,
            9999,
            channel,
            "player",
            101001,
            1,
            0,
            [0, 0, z, 0],
            [0, 0, 0, 0]
        ])
    }
    fn publish(epoch: i64, sequence: i64, actors: Vec<Value>) -> Value {
        json!({"op":"scene.publish","epoch":epoch,"sequence":sequence,"actors":actors})
    }
    fn renew(owner: &Owner, seq: i64) -> Value {
        json!({"op":"scene.renew","epoch":1,"sequence":seq,"boot":owner.boot})
    }

    #[test]
    fn revisions_follow_subscriptions_and_never_resurrect_expired_generations() {
        let owner = owner();
        let t = Instant::now();
        let mut old = vec![actor(100002, 2, 0), actor(100001, 1, 0)];
        let subscribed = vec![actor(200001, 1, 0)];
        let read = json!({"op":"scene.read","source":"a"});
        let call = |node, msg, at| owner.request(node, msg, || at);
        call("a", publish(1, 1, old.clone()), t).unwrap();
        let initial = call("b", publish(1, 1, subscribed), t).unwrap()["sources"]["a"]
            .as_u64()
            .unwrap();
        let reverse = call("a", renew(&owner, 2), t).unwrap()["sources"]["b"].clone();
        assert_eq!(
            call("b", read.clone(), t).unwrap(),
            json!({"revision":initial,"actors":[old[1]]})
        );
        old[0] = actor(100002, 2, 42);
        call("a", publish(1, 3, old.clone()), t).unwrap();
        assert_eq!(
            call("b", renew(&owner, 2), t).unwrap()["sources"]["a"],
            initial
        );
        old[1] = actor(100001, 1, 43);
        assert_eq!(
            call("a", publish(1, 4, old.clone()), t).unwrap()["sources"]["b"],
            reverse
        );
        let changed = call("b", renew(&owner, 3), t + LEASE / 2).unwrap()["sources"]["a"]
            .as_u64()
            .unwrap();
        assert!(changed > initial);
        assert!(call("a", publish(1, 4, Vec::new()), t + LEASE / 2).is_err());
        assert!(call("a", publish(1, 3, Vec::new()), t + LEASE / 2).is_err());
        assert_eq!(
            call("b", read.clone(), t + LEASE).unwrap(),
            json!({"revision":0,"actors":[]})
        );
        assert!(call("a", renew(&owner, 5), t + LEASE).is_err());
        assert!(call("a", publish(1, 4, old.clone()), t + LEASE).is_err());
        call("a", publish(2, 1, old.clone()), t + LEASE).unwrap();
        assert!(call("a", publish(1, 99, Vec::new()), t + LEASE).is_err());
        assert!(call("a", renew(&owner, 99), t + LEASE).is_err());
        let latest = call("b", read, t + LEASE).unwrap();
        assert!(latest["revision"].as_u64().unwrap() > changed);
        assert_eq!(latest["actors"], json!([old[1]]));
        let restarted = super::tests::owner();
        restarted.exchange("a", publish(2, 2, old)).unwrap();
        assert!(restarted
            .exchange(
                "a",
                json!({"op":"scene.renew","epoch":2,"sequence":3,"boot":owner.boot})
            )
            .is_err());
    }

    #[test]
    fn oversized_source_does_not_block_other_sources() {
        let mut ranges = owner().ranges;
        ranges.insert("c".into(), (300001, 301000));
        let owner = Owner::new(
            ranges,
            Scope {
                stripes: BTreeMap::from([(9999, (0, 1))]),
                channels: (1, 99),
            },
        );
        let at = Instant::now();
        let call = |n, msg| owner.request(n, msg, || at);
        let previous = actor(100001, 1, 0);
        call("a", publish(1, 1, vec![previous.clone()])).unwrap();
        let too_many = (100001..100514).map(|id| actor(id, 1, 0)).collect();
        assert!(call("a", publish(1, 2, too_many)).is_err());
        let other = actor(200001, 1, 7);
        call("b", publish(1, 1, vec![other.clone()])).unwrap();
        call("c", publish(1, 1, vec![actor(300001, 1, 0)])).unwrap();
        let read = |source| json!({"op":"scene.read","source":source});
        assert_eq!(call("c", read("a")).unwrap()["actors"], json!([previous]));
        assert_eq!(call("c", read("b")).unwrap()["actors"], json!([other]));
    }

    #[test]
    fn world_limits_apply_to_publications_without_replacing_the_last_valid_state() {
        let owner = owner();
        let allowed: Vec<_> = (100001..100513).map(|uid| actor(uid, 1, 0)).collect();
        owner.exchange("a", publish(1, 1, allowed.clone())).unwrap();
        let mut oversized = allowed.clone();
        oversized.push(actor(100513, 1, 0));
        assert!(owner.exchange("a", publish(1, 2, oversized)).is_err());
        assert!(owner
            .exchange("a", publish(1, 2, vec![actor(100001, 100, 0)]))
            .is_err());
        assert!(owner
            .exchange("a", publish(1, 2, vec![actor(200001, 1, 0)]))
            .is_err());
        owner
            .exchange("b", publish(1, 1, vec![actor(200001, 1, 0)]))
            .unwrap();
        assert_eq!(
            owner
                .exchange("b", json!({"op":"scene.read","source":"a"}))
                .unwrap()["actors"],
            json!(allowed)
        );
    }

    #[test]
    fn one_read_per_changed_room_across_sixteen_sources() {
        let nodes: Vec<_> = (0..16).map(|n| format!("n{n}")).collect();
        let ranges = nodes
            .iter()
            .enumerate()
            .map(|(i, node)| {
                let start = 100001 + i as u32 * 1000;
                (node.clone(), (start, start + 999))
            })
            .collect();
        let owner = Owner::new(
            ranges,
            Scope {
                channels: (1, 1000),
                stripes: BTreeMap::from([(9999, (0, 1))]),
            },
        );
        let now = Instant::now();
        let call = |node: usize, body| owner.request(&nodes[node], body, || now).unwrap();
        let mut actors = Vec::new();
        let mut sequences = [1; 16];
        let mut rooms = Vec::new();
        let mut revisions = [[0; 16]; 16];
        for i in 0..16 {
            let channels: Vec<_> = (0..16)
                .filter(|j| *j != i)
                .map(|j| 1 + (i.min(j) * 16 + i.max(j)) as u32)
                .collect();
            let source_rows: Vec<_> = (0..80)
                .map(|index| {
                    actor(
                        100001 + i as u32 * 1000 + index as u32,
                        channels[index % 15],
                        0,
                    )
                })
                .collect();
            call(i, publish(1, 1, source_rows.clone()));
            actors.push(source_rows);
            rooms.push(channels);
        }
        for round in 0..=32 {
            if round > 0 {
                let step = round - 1;
                let source = step % 16;
                actors[source][step][7][0] = json!(1);
                sequences[source] += 1;
                call(
                    source,
                    publish(1, sequences[source], actors[source].clone()),
                );
            }
            let mut reads = 0;
            for i in 0..16 {
                sequences[i] += 1;
                let response = call(i, renew(&owner, sequences[i]));
                for (j, source) in nodes.iter().enumerate().filter(|(j, _)| *j != i) {
                    let revision = response["sources"][source].as_u64().unwrap();
                    if revisions[i][j] == revision {
                        continue;
                    }
                    let view = call(i, json!({"op":"scene.read","source":source}));
                    let mut expected = Vec::new();
                    for row in &actors[j] {
                        if rooms[i].contains(&(row[2].as_u64().unwrap() as u32)) {
                            expected.push(row);
                        }
                    }
                    assert_eq!(view, json!({"revision":revision,"actors":expected}));
                    revisions[i][j] = revision;
                    reads += 1;
                }
            }
            assert_eq!(reads, if round == 0 { 240 } else { 1 });
        }
    }
}
