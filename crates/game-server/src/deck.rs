//! Opt-in PC arena. The native world never consumes arena coordinates, HP,
//! damage or rewards. Objects here are leases, not persistent character state.
mod combat;
mod map;
mod session;
mod snapshot;
#[cfg(test)]
mod tests;
mod transport;
pub(crate) use transport::{run, serve};

use crate::{network::Peer, scene::Scene};
use combat::{Battle, Input};
use of_mod_protocol::extension::Capability;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use snapshot::Delivery;
use std::{
    collections::HashMap,
    sync::{atomic::Ordering, Arc, Mutex},
    time::Instant,
};
use tokio::sync::{watch, Notify, Semaphore};

type Id = u32;
type Ms = u64;
const LOBBY: Ms = 120_000;
const LOADING: Ms = 20_000;
const REJOIN: Ms = 20_000;
const RESULTS: Ms = 15_000;
const COOLDOWN: Ms = 15_000;
const JOIN_DISTANCE: f32 = 5.;
const BOOT: u32 = 0x8000_0000;
const ROOM_CAP: usize = 32;
const CONNECTION_CAP: usize = 192;
const IN_NATIVE_PARTY: &str = "请先退出原游戏队伍，再加入枪战";
pub(crate) struct Spot {
    pub channel: u32,
    pub plaza: crate::scene::DeckPlaza,
    pub xyz: [f32; 3],
    pub busy: bool,
    pub team: [Id; 3],
}
fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).hypot(a[2] - b[2]).hypot(a[1] - b[1])
}
// Walkable apron around plaza spawn. The beacon is visual only, never a
// native prop, a warp destination, or a request to move the public avatar.
fn pad(x: f32, z: f32, area: u8) -> bool {
    x.is_finite()
        && z.is_finite()
        && ((x - 24.15).hypot(z - 9.59) <= 6.0 || (area == 2 && (x - 18.0).hypot(z + 6.0) <= 4.0))
}
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Hello { v: u32, hash: String },
    Ping,
    Create { size: u8, x: f32, z: f32 },
    Join { room: Id },
    Side { room: Id },
    Ready { room: Id, on: bool },
    Loaded { room: Id, round: u32 },
    Input { room: Id, data: Input },
    Again { room: Id, round: u32 },
    Leave { room: Id },
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Debug)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Lobby,
    Loading,
    Countdown,
    Playing,
    Result,
}
struct Seat {
    uid: Id,
    // The native legacy projection needs all three IDs to select a unique
    // visible leader. Only that leader is sent to other room members.
    team: [Id; 3],
    name: Option<String>,
    side: usize,
    ready: bool,
    loaded: bool,
    again: bool,
    lost: Option<Ms>,
    held: Option<Held>,
}
struct Held {
    actor: Peer,
    consent: u64,
}
fn authorized(scene: &Scene, p: &Peer, consent: u64) -> bool {
    scene
        .with_mod_role(p, consent, Capability::RoleBind, |_| Ok(()))
        .is_ok()
}
impl Held {
    fn intact(&self, scene: &Scene, room: Id) -> bool {
        self.actor.deck_active.load(Ordering::Acquire)
            && self.actor.room_team() == (BOOT | room)
            && authorized(scene, &self.actor, self.consent)
    }
    fn matches(&self, p: &Peer, consent: u64) -> bool {
        self.actor.generation == p.generation && self.consent == consent
    }
}
impl Seat {
    fn new(uid: Id, name: Option<String>, side: usize, spot: Spot) -> Self {
        Self {
            uid,
            team: spot.team,
            name,
            side,
            ready: false,
            loaded: false,
            again: false,
            lost: None,
            held: None,
        }
    }
    fn label(&self, index: usize) -> &str {
        self.name
            .as_deref()
            .unwrap_or(["队员一", "队员二", "队员三", "队员四"][index])
    }
    fn release(&mut self, scene: &Scene, room: Id) {
        if let Some(p) = self.held.take() {
            scene.leave_deck(&p.actor, BOOT | room);
        }
    }
}
struct Room {
    id: Id,
    channel: Id,
    plaza: crate::scene::DeckPlaza,
    xyz: [f32; 3],
    count: usize,
    seats: Vec<Seat>,
    phase: Phase,
    until: Ms,
    round: u32,
    game: Option<Battle>,
}
impl Room {
    fn reset(&mut self) {
        for seat in &mut self.seats {
            seat.ready = false;
            seat.loaded = false;
            seat.again = false;
        }
    }
    fn index(&self, uid: Id) -> Option<usize> {
        self.seats.iter().position(|s| s.uid == uid)
    }
    fn phase(&mut self, phase: Phase, until: Ms) {
        self.phase = phase;
        self.until = until
    }
    fn sides(&self, side: usize) -> usize {
        self.seats.iter().filter(|s| s.side == side).count()
    }
    fn add(&mut self, uid: Id, name: Option<String>, spot: Spot) -> Result<(), &'static str> {
        if self.phase != Phase::Lobby || self.seats.len() >= self.count {
            return Err("已满员或已开局");
        }
        let side = usize::from(self.sides(1) < self.sides(0));
        self.reset();
        self.seats.push(Seat::new(uid, name, side, spot));
        Ok(())
    }
    fn ready(&self) -> bool {
        self.seats.len() == self.count && self.seats.iter().all(|s| s.ready)
    }
    fn present(&self, scene: &Scene, clients: &HashMap<Id, Link>) -> bool {
        self.seats.iter().all(|s| {
            s.loaded
                && s.held.as_ref().is_some_and(|held| {
                    held.intact(scene, self.id)
                        && clients.get(&s.uid).is_some_and(|c| {
                            c.verified && !c.output.is_closed() && held.matches(&c.actor, c.consent)
                        })
                })
        })
    }
    fn countdown(&mut self, now: Ms) {
        self.game = Some(Battle::start(
            &self.seats.iter().map(|s| s.side).collect::<Vec<_>>(),
            self.round,
            now + 3000,
        ));
        self.phase(Phase::Countdown, now + 3000);
    }
}
struct Link {
    id: u64,
    actor: Peer,
    consent: u64,
    channel: Id,
    verified: bool,
    due: Ms,
    name: Option<String>,
    output: watch::Sender<Arc<Delivery>>,
    note: &'static str,
    seq: u32,
}
impl Link {
    fn spot(&self, scene: &Scene) -> Option<Spot> {
        let spot = scene.deck_spot(&self.actor)?;
        (self.channel == spot.channel).then_some(spot)
    }
    fn eligible(&self, scene: &Scene) -> bool {
        authorized(scene, &self.actor, self.consent)
    }
    fn available(&self, scene: &Scene) -> Result<Spot, &'static str> {
        let here = self.spot(scene).ok_or("请先进入罗塔广场的公共频道")?;
        if here.busy || self.actor.room_team() != 0 {
            return Err("请先结束钓鱼、乘坐、多人动作或其他玩法");
        }
        Ok(here)
    }
    fn check(&self, scene: &Scene, loc: [f32; 3], radius: f32) -> Result<Spot, &'static str> {
        let here = self.available(scene)?;
        if distance(here.xyz, loc) > radius {
            return Err("请走近信标后再试");
        }
        Ok(here)
    }
}
#[derive(Default)]
struct Metrics {
    steps: u64,
    slow: u64,
    peak_us: u64,
    replaced: u64,
    closed: u64,
    declined: u64,
    completed: u64,
    disconnects: u64,
    reason: &'static str,
}
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
pub(crate) struct Options {
    pub mode: u8, // 0 close, 1 accept, 2 drain
    pub area: u8,
    pub limit: usize,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            mode: 1,
            area: 1,
            limit: 12,
        }
    }
}
struct Hub {
    scene: Arc<Scene>,
    clients: HashMap<Id, Link>,
    rooms: HashMap<Id, Room>,
    roster: HashMap<Id, Id>,
    cool: HashMap<Id, Ms>,
    next: u32,
    session: u64,
    opts: Options,
    stats: Metrics,
    poll: Ms,
    half: bool,
    revision: u64,
}
pub(crate) struct Service {
    inner: Mutex<Hub>,
    start: Instant,
    wake: Notify,
    admit: Semaphore,
}
impl Service {
    pub fn new(scene: Arc<Scene>) -> Self {
        let opts = Options::default();
        Self {
            inner: Mutex::new(Hub {
                scene,
                clients: HashMap::new(),
                rooms: HashMap::new(),
                roster: HashMap::new(),
                cool: HashMap::new(),
                next: rand::random::<Id>() & 0x3fff_ffff,
                session: 0,
                opts,
                stats: Metrics::default(),
                poll: 0,
                half: false,
                revision: 1,
            }),
            start: Instant::now(),
            wake: Notify::new(),
            admit: Semaphore::new(CONNECTION_CAP),
        }
    }
    fn now(&self) -> Ms {
        self.start.elapsed().as_millis() as Ms + 1
    }
    pub(crate) fn report(&self) -> Value {
        let h = self.inner.lock().unwrap();
        let m = &h.stats;
        let now = self.now();
        let mut rooms=h.rooms.values().map(|r|json!({"id":r.id,"channel":r.channel,"phase":r.phase,"size":r.count,"seats":r.seats.len(),
            "ready":r.seats.iter().filter(|p|p.ready).count(),"round":r.round,"left":r.game.as_ref().filter(|_|r.phase==Phase::Playing).map_or(r.until,|b|b.end).saturating_sub(now)/1000,
            "scores":r.game.as_ref().map(|b|b.scores)})).collect::<Vec<_>>();
        rooms.sort_by_key(|r| r["id"].as_u64());
        json!({"options":h.opts,"revision":h.revision,"rooms":rooms,"members":h.roster.len(),"clients":h.clients.len(),
        "waiting":h.rooms.values().filter(|r|r.phase==Phase::Lobby).map(|r|r.seats.len()).sum::<usize>(),
        "steps":m.steps,"slow":m.slow,"peak_us":m.peak_us,"replaced":m.replaced,"closed":m.closed,
        "lost":m.disconnects,"declined":m.declined,"reason":m.reason,"completed":m.completed})
    }
    pub(crate) fn configure(&self, revision: u64, options: Options) -> bool {
        let mut h = self.inner.lock().unwrap();
        if h.revision != revision
            || options.mode > 2
            || !(1..=ROOM_CAP).contains(&options.limit)
            || !(1..=2).contains(&options.area)
        {
            return false;
        }
        h.revision += 1;
        h.opts = options;
        if options.mode != 1 {
            let ids: Vec<_> = h
                .rooms
                .values()
                .filter(|r| options.mode == 0 || r.phase == Phase::Lobby)
                .map(|r| r.id)
                .collect();
            for room in ids {
                h.close(room, "训练甲板维护中，已返回广场")
            }
        }
        h.poll = 0;
        for client in h.clients.values_mut() {
            client.due = 0
        }
        self.wake.notify_one();
        true
    }
}
