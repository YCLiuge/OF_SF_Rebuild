//! Outbound RemoteLink v2 extension with opt-in multi-network projection. The host owns policy and
//! projections; the optional worker has no account or game socket access.
mod mesh;
mod process;
mod projection;
#[cfg(test)]
mod tests;
mod throttle;

use super::{store::Stream, Peer, Scene};
use crate::runtime::Runtime;
use of_partner_link::{
    ipc::{DatagramIssue, Fault, Node},
    policy::{self, Endpoint, Plan, Settings, PLAZA},
};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    sync::{Arc, OnceLock, RwLock},
    time::Instant,
};
use tokio::{
    sync::{broadcast, watch},
    task::JoinHandle,
};

#[derive(Default)]
pub(crate) struct Hub {
    live: OnceLock<Arc<Control>>,
    failure: OnceLock<&'static str>,
}
#[derive(Clone)]
pub(super) struct Chat {
    uid: u32,
    generation: u64,
    visit: u64,
    scene: u32,
    channel: u32,
    world: bool,
    name: String,
    body: String,
    at: Instant,
    revision: i64,
}
#[derive(Clone)]
pub(crate) struct Config {
    pub plan: Plan,
    pub revision: i64,
    pub changed_by: String,
    pub changed_at: i64,
    pub review: bool,
}
pub(crate) struct Control {
    pub registry: Vec<Endpoint>,
    pub digest: String,
    pub update: tokio::sync::Mutex<()>,
    current: RwLock<Config>,
    slots: Vec<Arc<Slot>>,
    chat: broadcast::Sender<Chat>,
    site: String,
    board: std::sync::Mutex<mesh::Board>,
}
#[derive(Clone, Copy, Serialize)]
struct Failure {
    at: i64,
    fault: Fault,
    was_online: bool,
}

#[derive(Clone, Copy, Serialize)]
struct DatagramReport {
    at: i64,
    events: u64,
    issue: DatagramIssue,
}

#[derive(Default, Clone, Serialize)]
struct Status {
    state: &'static str,
    remote: String,
    fault: Option<Fault>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_failure: Option<Failure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_udp: Option<DatagramReport>,
    since: i64,
    retry_at: i64,
    visitors: usize,
    local: usize,
    sent: u64,
    received: u64,
    filtered: u64,
    id_drops: [u64; 2],
    pressure: u64,
    nodes: Vec<Node>,
    standby: bool,
    relayed: usize,
    relay_chat: u64,
}
impl Status {
    fn record_udp(&mut self, issue: DatagramIssue) {
        let events = self.last_udp.map_or(1, |r| r.events.saturating_add(1));
        self.last_udp = Some(DatagramReport {
            at: super::millis(),
            events,
            issue,
        });
    }
    fn new(state: &'static str) -> Self {
        Self {
            state,
            since: super::millis(),
            ..Default::default()
        }
    }
}
struct Slot {
    index: usize,
    desired: watch::Sender<Option<Settings>>,
    status: RwLock<Status>,
}
impl Slot {
    fn set(&self, s: Status) {
        *self.status.write().unwrap_or_else(|e| e.into_inner()) = s;
    }
}

pub(crate) fn bounds() -> ((u32, u32), (u32, u32)) {
    let r = crate::management::rules::active();
    ((r.public_min, r.public_max), (r.world_min, r.world_max))
}

impl Hub {
    pub(crate) fn controller(&self) -> Option<Arc<Control>> {
        self.live.get().cloned()
    }
    pub(crate) fn view(&self) -> Value {
        if let Some(c) = self.live.get() {
            c.view()
        } else {
            json!({"available":false,"reason":self.failure.get().copied().unwrap_or("missing")})
        }
    }
    pub(super) fn capture(
        &self,
        scene: &Scene,
        peer: &Peer,
        kind: i32,
        expression: u32,
        text: &str,
    ) -> Option<Chat> {
        let c = self.live.get()?;
        if c.chat.receiver_count() == 0
            || expression != 0
            || !(0..=1).contains(&kind)
            || !policy::plain_text(text)
        {
            return None;
        }
        let entry = scene.entry(peer).ok()?;
        let cursor = entry.cursor.try_lock().ok()?;
        let world = kind == 1;
        let (scene, channel, visit) = if world {
            (0, cursor.world, cursor.world_access)
        } else {
            let &((scene_id, ch), _) = cursor.location.as_ref()?;
            if policy::room_key(scene_id, ch).is_none()
                || !super::public_channel(ch)
                || cursor.instance.is_some()
                || peer.room_team() != 0
            {
                return None;
            }
            (scene_id, ch, cursor.room_access)
        };
        let current = c.current.try_read().ok()?;
        if !current.plan.enabled {
            return None;
        }
        Some(Chat {
            uid: peer.player.uid,
            generation: peer.generation,
            visit,
            scene,
            channel,
            world,
            name: policy::nickname(&peer.player.name),
            body: text.trim().to_owned(),
            at: Instant::now(),
            revision: current.revision,
        })
    }
    pub(super) fn committed(&self, event: Chat, stream: Stream) {
        if stream.kind == i32::from(event.world)
            && stream.room == i64::from(event.channel)
            && stream.sub == i64::from(event.scene)
        {
            if let Some(c) = self.live.get() {
                let _ = c.chat.send(event);
            }
        }
    }
}
impl Control {
    pub(crate) fn snapshot(&self) -> Config {
        self.current
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    pub(crate) fn apply(&self, next: Config) {
        let mut state = self.current.write().unwrap_or_else(|e| e.into_inner());
        let reconfigure = (state.plan.mesh || next.plan.mesh) && state.plan != next.plan
            || state.plan.ignored != next.plan.ignored;
        if reconfigure {
            *self.board.lock().unwrap_or_else(|e| e.into_inner()) = mesh::Board::default();
        }
        for (slot, p) in self.slots.iter().zip(&next.plan.partners) {
            let wanted = (next.plan.enabled && p.enabled).then(|| p.clone());
            // Unchanged neighbours stay connected. An explicit save can rearm
            // a stopped link after its topology was corrected.
            let restart = reconfigure
                || slot.status.read().unwrap_or_else(|e| e.into_inner()).state == "blocked";
            slot.desired.send_if_modified(|prior| {
                if *prior == wanted && !restart {
                    return false;
                }
                *prior = wanted;
                true
            });
        }
        *state = next;
    }
    pub(crate) fn view(&self) -> Value {
        let s = self.current.read().unwrap_or_else(|e| e.into_inner());
        let (scene, world) = bounds();
        let statuses: Vec<_> = self
            .slots
            .iter()
            .map(|slot| {
                slot.status
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
            })
            .collect();
        json!({"available":true,"registry":self.registry,"revision":s.revision,"plan":s.plan,
        "changed_by":s.changed_by,"changed_at":s.changed_at,"review":s.review,
        "scene":[scene.0,scene.1.min(policy::MAX_ROOM_CHANNEL)],"world":world,"status":statuses,
        "max_pairs":policy::MAX_PAIRS,"maps":[
            {"id":PLAZA,"label":"罗塔花园广场"},
            {"id":1000,"label":"海上舞台"},
            {"id":1001,"label":"水晶球"},
            {"id":1002,"label":"鸳鸯锅"},
            {"id":1003,"label":"星愿学园"}
        ]})
    }
}

async fn load(rt: &Runtime) -> Result<Control, &'static str> {
    let path = std::env::var_os("OFSF_PARTNER_ROUTES")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .map(|p| p.with_file_name("partner-links.json"))
        })
        .ok_or("missing")?;
    let meta = tokio::fs::symlink_metadata(&path)
        .await
        .map_err(|_| "missing")?;
    if !meta.is_file() || meta.len() > 32768 {
        return Err("invalid");
    }
    let bytes = tokio::fs::read(&path).await.map_err(|_| "invalid")?;
    let registry: Vec<Endpoint> = serde_json::from_slice(&bytes).map_err(|_| "invalid")?;
    if !policy::validate_registry(&registry) {
        return Err("invalid");
    }
    // Reserved translator IDs cannot overlap local wire identities, including imports.
    if rt.scene.federation_range.get().is_some()
        || crate::management::rules::active().uid_start < 1_000_001
    {
        return Err("identity");
    }
    let (revision,raw,saved,changed_by,changed_at,overlap):(i64,String,String,String,i64,bool)=sqlx::query_as(
        "SELECT revision,plan,registry,changed_by,coalesce((extract(epoch from changed_at)*1000)::bigint,0),
         EXISTS(SELECT FROM of_native_players WHERE coalesce(wire_id,uid) BETWEEN 800000 AND 999999
                OR uid BETWEEN 800000 AND 999999 OR public_label BETWEEN 800000 AND 999999)
         FROM of_native_partner_plan WHERE singleton")
        .fetch_one(&rt.accounts.pool).await.map_err(|_|"storage")?;
    if overlap {
        return Err("identity");
    }
    let digest = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&registry).map_err(|_| "invalid")?)
    );
    let (scene, world) = bounds();
    let mut plan = Plan::closed(&registry);
    let mut review = revision != 0;
    if saved == digest {
        if let Ok(mut old) = serde_json::from_str::<Plan>(&raw) {
            old.enabled = false;
            if old.validate(&registry, scene, world).is_ok() {
                plan = old;
                review = false
            }
        }
    }
    let slots = (0..registry.len())
        .map(|index| {
            Arc::new(Slot {
                index,
                desired: watch::channel(None).0,
                status: RwLock::new(Status::new("off")),
            })
        })
        .collect();
    Ok(Control {
        current: RwLock::new(Config {
            revision,
            plan,
            review,
            changed_at,
            changed_by,
        }),
        registry,
        digest,
        slots,
        chat: broadcast::channel(128).0,
        site: format!("{:016x}", rand::random::<u64>()),
        board: Default::default(),
        update: Default::default(),
    })
}

pub(crate) async fn start(rt: &Arc<Runtime>, stop: watch::Receiver<bool>) -> Vec<JoinHandle<()>> {
    let c = match load(rt).await {
        Ok(c) => Arc::new(c),
        Err(e) => {
            let _ = rt.scene.partners.failure.set(e);
            if e != "missing" {
                eprintln!("partner links unavailable ({e}), keeping realm local")
            }
            return vec![];
        }
    };
    let _ = rt.scene.partners.live.set(c.clone());
    c.slots
        .iter()
        .map(|slot| {
            let desired = slot.desired.subscribe();
            tokio::spawn(process::supervise(
                rt.scene.clone(),
                c.clone(),
                slot.clone(),
                desired,
                stop.clone(),
            ))
        })
        .collect()
}
