use std::sync::{
    atomic::{AtomicU32, AtomicU64, Ordering::Relaxed},
    mpsc::{self, SyncSender},
    OnceLock,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(super) static SESSION_GATE: Stage = Stage::new("session_gate");
pub(super) static DISPATCH: Stage = Stage::new("dispatch");
pub(super) static WRITE: Stage = Stage::new("socket_write");
pub(super) static PONG_QUEUE: Stage = Stage::new("pong_queue");

// A 1008 can already be on the wire while the previous ping still owns the
// ordered session. Attribute long waits to the work following that reply.
// Ordinary ticks only read the monotonic clock. No allocation or lock.
pub(crate) struct Heartbeat(std::time::Instant);

#[repr(usize)]
pub(crate) enum HeartbeatStep {
    Hud,
    Fireworks,
    BossMail,
    Mail,
    Prayer,
    Jobs,
    Consumables,
    Fishing,
    Coins,
    Life,
    Activities,
}

static PING_WORK: [Stage; 11] = [
    Stage::new("hud"),
    Stage::new("fireworks"),
    Stage::new("boss_mail"),
    Stage::new("mail"),
    Stage::new("prayer"),
    Stage::new("jobs"),
    Stage::new("consumables"),
    Stage::new("fishing"),
    Stage::new("coins"),
    Stage::new("life"),
    Stage::new("activities"),
];

impl Heartbeat {
    pub(crate) fn new() -> Self {
        Self(std::time::Instant::now())
    }

    pub(crate) fn mark(&mut self, step: HeartbeatStep) {
        let now = std::time::Instant::now();
        PING_WORK[step as usize].record(1007, now.saturating_duration_since(self.0));
        self.0 = now;
    }
}

struct Sample {
    utc_ms: u64,
    stage: &'static str,
    message_id: u32,
    elapsed: Duration,
}

static REPORTS: OnceLock<Option<SyncSender<Sample>>> = OnceLock::new();

pub(super) fn start() {
    REPORTS.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Sample>(32);
        std::thread::Builder::new()
            .name("game-latency-log".into())
            .spawn(move || {
                while let Ok(sample) = rx.recv() {
                    eprintln!(
                        "game_latency utc_ms={} stage={} message_id={} elapsed_ms={}",
                        sample.utc_ms,
                        sample.stage,
                        sample.message_id,
                        sample.elapsed.as_millis()
                    );
                }
            })
            .ok()
            .map(|_| tx)
    });
}

pub(super) struct Stage {
    name: &'static str,
    next_sample_ms: AtomicU64,
    slow: AtomicU64,
    worst_ms: AtomicU64,
    last_utc_ms: AtomicU64,
    last_message: AtomicU32,
}

pub(crate) fn slow_stages() -> serde_json::Value {
    let mut result = serde_json::Map::new();
    for stage in [&SESSION_GATE, &DISPATCH, &PONG_QUEUE, &WRITE] {
        result.insert(
            stage.name.into(),
            serde_json::json!({
                "over_100ms":stage.slow.load(Relaxed),
                "peak_ms":stage.worst_ms.load(Relaxed),
                "last_utc_ms":stage.last_utc_ms.load(Relaxed),
                "last_message_id":stage.last_message.load(Relaxed)
            }),
        );
    }
    let mut heartbeat = serde_json::Map::new();
    for step in &PING_WORK {
        heartbeat.insert(
            step.name.into(),
            serde_json::json!({
                "over_100ms": step.slow.load(Relaxed),
                "peak_ms": step.worst_ms.load(Relaxed)
            }),
        );
    }
    result.get_mut("dispatch").unwrap()["heartbeat"] = heartbeat.into();
    result.into()
}

impl Stage {
    const fn new(name: &'static str) -> Self {
        Self {
            name,
            next_sample_ms: AtomicU64::new(0),
            slow: AtomicU64::new(0),
            worst_ms: AtomicU64::new(0),
            last_utc_ms: AtomicU64::new(0),
            last_message: AtomicU32::new(0),
        }
    }

    pub(super) fn record(&self, message_id: u32, elapsed: Duration) {
        if elapsed < Duration::from_millis(100) {
            return;
        }
        let utc_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        // Count shorter stalls too, without logging each incident or touching
        // a shared counter on normal packets.
        self.slow.fetch_add(1, Relaxed);
        self.last_message.store(message_id, Relaxed);
        self.worst_ms.fetch_max(elapsed.as_millis() as u64, Relaxed);
        self.last_utc_ms.fetch_max(utc_ms, Relaxed);
        if elapsed < Duration::from_secs(1) {
            return;
        }
        let next = self.next_sample_ms.load(Relaxed);
        if let Some(Some(queue)) = REPORTS.get() {
            if utc_ms >= next
                && self
                    .next_sample_ms
                    .compare_exchange(next, utc_ms + 2_000, Relaxed, Relaxed)
                    .is_ok()
            {
                // Diagnostics must never hold a session up while the log volume is busy.
                let _ = queue.try_send(Sample {
                    utc_ms,
                    stage: self.name,
                    message_id,
                    elapsed,
                });
            }
        }
    }
}

#[cfg(test)]
#[test]
fn latency_only_counts_slow_stages() {
    let stage = Stage::new("test");
    for ms in [0, 99, 100, 480, 112] {
        stage.record(1008, Duration::from_millis(ms));
    }
    assert_eq!(stage.slow.load(Relaxed), 3);
    assert_eq!(stage.worst_ms.load(Relaxed), 480);
    assert!(stage.last_utc_ms.load(Relaxed) > 0);
}
