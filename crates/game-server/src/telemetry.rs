use crate::message_ids;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[repr(align(64))]
#[derive(Default)]
struct Counter(AtomicU64);

pub struct Telemetry {
    requests: [Counter; 64],
    missing: Box<[AtomicU64]>,
    plaza: [PlazaCounters; 64],
}
const PLAZA_IDS: [u32; 12] = [
    1911, 1913, 1919, 1923, 1951, 1967, 1977, 1999, 2003, 2209, 2671, 2673,
];
#[repr(align(64))]
struct PlazaCounters([AtomicU64; 12]);

// One increment per room publication, irrespective of its audience size.
// Sampling the management endpoint never takes a gameplay lock.
const FANOUT_IDS: [u32; 22] = [
    1206, 1208, 1696, 1698, 1802, 1910, 1916, 1922, 1926, 1936, 1970, 1972, 1976, 1980,
    2002, 2006, 2008, 2160, 2212, 2424, 2614, 2746,
];
const REPLAY_IDS: [u32; 9] = [1203, 1681, 1911, 1919, 1967, 1977, 1999, 2507, 2673];
#[repr(align(64))]
#[derive(Default)]
struct FanoutCounters {
    notices: [AtomicU64; FANOUT_IDS.len()],
    offers: [AtomicU64; FANOUT_IDS.len()],
    repeats: [AtomicU64; REPLAY_IDS.len()],
    idle_self_echoes: AtomicU64,
    idle_timing_echoes: AtomicU64,
    oversized_recorders: AtomicU64,
}
static FANOUT: std::sync::LazyLock<[FanoutCounters; 64]> =
    std::sync::LazyLock::new(|| std::array::from_fn(|_| FanoutCounters::default()));

pub(crate) fn room_fanout(shard: u32, msg: u32, recipients: usize) {
    if let Ok(index) = FANOUT_IDS.binary_search(&msg) {
        let counters = &FANOUT[shard as usize % FANOUT.len()];
        counters.notices[index].fetch_add(1, Relaxed);
        counters.offers[index].fetch_add(recipients as u64, Relaxed);
    }
}
pub(crate) fn action_repeat(uid: u32, msg: u32) {
    if let Ok(index) = REPLAY_IDS.binary_search(&msg) {
        FANOUT[uid as usize % FANOUT.len()].repeats[index].fetch_add(1, Relaxed);
    }
}
pub(crate) fn idle_echo(uid: u32, timing_only: bool) {
    let counters = &FANOUT[uid as usize % FANOUT.len()];
    counters.idle_self_echoes.fetch_add(1, Relaxed);
    if timing_only {
        counters.idle_timing_echoes.fetch_add(1, Relaxed);
    }
}
pub(crate) fn oversized_recorder(uid: u32) {
    FANOUT[uid as usize % FANOUT.len()]
        .oversized_recorders
        .fetch_add(1, Relaxed);
}
pub(crate) fn room_activity() -> serde_json::Value {
    let notices: Vec<_> = FANOUT_IDS
        .iter()
        .enumerate()
        .map(|(index, id)| {
            serde_json::json!({
                "id":id,
                "notices":FANOUT.iter().map(|s| s.notices[index].load(Relaxed)).sum::<u64>(),
                "recipient_offers":FANOUT.iter().map(|s| s.offers[index].load(Relaxed)).sum::<u64>()
            })
        })
        .collect();
    let repeats: Vec<_> = REPLAY_IDS.iter().enumerate().map(|(index, id)| serde_json::json!({
        "id":id, "suppressed":FANOUT.iter().map(|s| s.repeats[index].load(Relaxed)).sum::<u64>()
    })).collect();
    let oversized = FANOUT
        .iter()
        .map(|s| s.oversized_recorders.load(Relaxed))
        .sum::<u64>();
    let idle = FANOUT.iter().map(|s| s.idle_self_echoes.load(Relaxed)).sum::<u64>();
    serde_json::json!({"notices":notices, "repeated_requests":repeats, "unrepresentable_recorders":oversized,
        "idle_self_echoes":idle,
        "idle_timing_echoes":FANOUT.iter().map(|s| s.idle_timing_echoes.load(Relaxed)).sum::<u64>()})
}
impl Telemetry {
    pub fn new() -> Self {
        Self {
            requests: std::array::from_fn(|_| Counter::default()),
            missing: (0..=4702).map(|_| AtomicU64::new(0)).collect(),
            plaza: std::array::from_fn(|_| {
                PlazaCounters(std::array::from_fn(|_| AtomicU64::new(0)))
            }),
        }
    }
    pub fn received(&self, uid: u32) {
        self.requests[uid as usize % self.requests.len()]
            .0
            .fetch_add(1, Relaxed);
    }
    pub fn missing(&self, id: u32) {
        if let Some(value) = self.missing.get(id as usize) {
            value.fetch_add(1, Relaxed);
        }
    }
    pub fn requests(&self) -> u64 {
        self.requests.iter().map(|c| c.0.load(Relaxed)).sum()
    }
    pub fn total_missing(&self) -> u64 {
        self.missing.iter().map(|v| v.load(Relaxed)).sum()
    }
    pub fn plaza_received(&self, uid: u32, id: u32) {
        if let Ok(slot) = PLAZA_IDS.binary_search(&id) {
            self.plaza[uid as usize % 64].0[slot].fetch_add(1, Relaxed);
        }
    }
    pub fn plaza_activity(&self) -> Vec<serde_json::Value> {
        PLAZA_IDS.iter().enumerate().map(|(i,&id)|serde_json::json!({"id":id,"request":message_ids::legacy_response(id).map(|p|p.1),"requests":self.plaza.iter().map(|s|s.0[i].load(Relaxed)).sum::<u64>()})).collect()
    }
    pub fn busiest_missing(&self) -> Vec<serde_json::Value> {
        let mut counts: Vec<_> = self
            .missing
            .iter()
            .enumerate()
            .filter_map(|(i, n)| {
                let count = n.load(Relaxed);
                (count != 0).then_some((count, i as u32))
            })
            .collect();
        counts.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        counts
            .into_iter()
            .take(16)
            .filter_map(|(count, id)| {
                message_ids::legacy_response(id)
                    .map(|(_, name)| serde_json::json!({"id":id,"name":name,"count":count}))
            })
            .collect()
    }
}
