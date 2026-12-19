use super::{
    actor::Actor,
    local::Roster,
    owner::{Owner, LEASE, MAX_ACTORS},
    projection::{self, Group, Groups, Rooms},
    Key, Scope,
};
use crate::runtime::Runtime;
use anyhow::{ensure, Result};
use rebuild_world::World;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::watch,
    time::{sleep, sleep_until, Instant},
};

#[derive(Deserialize)]
struct Reply {
    boot: String,
    sources: BTreeMap<String, u64>,
}
#[derive(Deserialize)]
struct Read {
    revision: u64,
    actors: Vec<Actor>,
}

#[derive(Default)]
struct Cache {
    published: Option<u64>,
    boot: Option<String>,
    rooms: Arc<BTreeSet<Key>>,
    groups: Groups,
    by_room: Rooms,
}

pub(super) struct Route {
    runtime: Arc<Runtime>,
    world: Arc<World>,
    local: Arc<Owner>,
    node: String,
    scope: Scope,
    epoch: i64,
}

impl Route {
    pub fn new(
        runtime: Arc<Runtime>,
        world: Arc<World>,
        local: Arc<Owner>,
        node: String,
        scope: Scope,
        epoch: i64,
    ) -> Self {
        Self {
            runtime,
            world,
            local,
            node,
            scope,
            epoch,
        }
    }

    async fn call(&self, body: Value) -> Result<Value> {
        if self.node == self.world.topology.node_id {
            self.local.exchange(&self.node, body)
        } else {
            self.world.call(&self.node, body).await
        }
    }

    async fn tick(&self, previous: &Cache, local: &Roster, sequence: i64) -> Result<Cache> {
        ensure!(
            !local.over_limit(),
            "WORLD/1 source exceeds {MAX_ACTORS} actors for this owner"
        );
        let request = match (&previous.published, &previous.boot) {
            (Some(last), Some(boot)) if *last == local.version => {
                json!({"op":"scene.renew","epoch":self.epoch,"sequence":sequence,"boot":boot})
            }
            _ => {
                json!({"op":"scene.publish","epoch":self.epoch,"sequence":sequence,"actors":local.actors().collect::<Vec<_>>()})
            }
        };
        let Reply { boot, sources } = serde_json::from_value(self.call(request).await?)?;
        let rooms = local.rooms.clone();
        let same_subscription =
            previous.boot.as_ref() == Some(&boot) && Arc::ptr_eq(&rooms, &previous.rooms);
        let mut groups = BTreeMap::new();

        for (peer, advertised) in sources {
            let range = *self
                .world
                .topology
                .uid_ranges
                .get(&peer)
                .ok_or_else(|| anyhow::anyhow!("unknown public source"))?;
            ensure!(
                peer != self.world.topology.node_id && advertised > 0,
                "invalid source revision"
            );
            let cached = previous
                .groups
                .get(&peer)
                .filter(|g| same_subscription && g.revision == advertised);
            let group = if let Some(old) = cached {
                old.clone()
            } else {
                let Read { revision, actors } = serde_json::from_value(
                    self.call(json!({"op":"scene.read","source":peer})).await?,
                )?;
                // An expired source can disappear between publish and read. A positive
                // regressing revision means the owner changed under an in-flight read.
                ensure!(
                    (revision == 0 && actors.is_empty() || revision >= advertised)
                        && actors.len() <= MAX_ACTORS,
                    "stale or oversized public snapshot"
                );
                let mut seen = BTreeSet::new();
                for actor in &actors {
                    actor.validate(range)?;
                    ensure!(
                        rooms.contains(&actor.room)
                            && self.scope.owns(actor.room)
                            && seen.insert(actor.uid),
                        "invalid public projection"
                    );
                }
                Group::new(revision, actors, previous.groups.get(&peer))
            };
            groups.insert(peer, group);
        }
        let by_room = projection::update(&previous.groups, &groups, &previous.by_room);
        Ok(Cache {
            published: Some(local.version),
            boot: Some(boot),
            groups,
            rooms,
            by_room,
        })
    }

    pub async fn run(self, mut stop: watch::Receiver<bool>) -> Result<()> {
        let mut cache = Cache::default();
        let mut local = Roster::default();
        let mut sequence = 0;
        let mut deadline = None;
        let mut failed = false;
        let mut had_players = false;
        loop {
            if *stop.borrow() {
                break;
            }
            self.runtime.scene.capture(&self.scope, &mut local);
            let active = local.actors().len() > 0;
            if active || had_players {
                sequence += 1;
                let delivered = cache.by_room.clone();
                let rpc = self.tick(&cache, &local, sequence);
                let result = {
                    tokio::pin!(rpc);
                    let expire = async {
                        if let Some(at) = deadline {
                            sleep_until(at).await
                        } else {
                            std::future::pending::<()>().await
                        }
                    };
                    tokio::select! {
                        _=stop.changed()=>break,
                        result=&mut rpc=>result,
                        _=expire=>{
                            deadline=None;
                            Err(anyhow::anyhow!("public scene lease expired"))
                        }
                    }
                };
                match result {
                    Ok(next) => {
                        cache = next;
                        deadline = Some(Instant::now() + LEASE);
                        had_players = active;
                        if failed {
                            eprintln!("public scene shard {} reconnected", self.node);
                        }
                        failed = false;
                    }
                    Err(error) => {
                        if !failed {
                            eprintln!("public scene shard {} unavailable: {error}", self.node);
                        }
                        failed = true;
                        cache.published = None;
                        if deadline.is_none_or(|at| Instant::now() >= at) {
                            deadline = None;
                            cache = Cache::default();
                        }
                        had_players = active || deadline.is_some();
                    }
                }
                self.runtime.scene.deliver(&delivered, &cache.by_room);
            }
            tokio::select! {_=stop.changed()=>break,_=sleep(Duration::from_millis(300))=>{}}
        }
        Ok(())
    }
}
