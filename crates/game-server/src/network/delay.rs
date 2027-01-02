use super::perf::{self, Distribution};
use std::sync::{
    atomic::{AtomicU32, AtomicU64, Ordering::Relaxed},
    mpsc::{self, SyncSender},
    OnceLock,
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(super) static SESSION_GATE: Stage = Stage::hot("session_gate");
pub(super) static DISPATCH: Stage = Stage::hot("dispatch");
pub(super) static WRITE: Stage = Stage::hot("socket_write");
pub(super) static PONG_QUEUE: Stage = Stage::new("pong_queue");
static PONG_BATCH: Stage = Stage::new("pong_batch_flush");
static PONG_COUNT: AtomicU64 = AtomicU64::new(0);
static PONG_PEAK_US: AtomicU64 = AtomicU64::new(0);
static ARRIVALS: Gaps = Gaps::new();

// Measured between two decoded heartbeats on the same logged-in socket.
// A quiet client, an upstream stall or a blocked reader can all cause a gap.
// Never treat a gap as an RTT estimate or as evidence of abuse.
struct Gaps {
    samples: AtomicU64,
    over_10s: AtomicU64,
    over_30s: AtomicU64,
    peak_ms: AtomicU64,
    last_long_utc_ms: AtomicU64,
}

impl Gaps {
    const fn new() -> Self {
        Self {
            samples: AtomicU64::new(0),
            over_10s: AtomicU64::new(0),
            over_30s: AtomicU64::new(0),
            peak_ms: AtomicU64::new(0),
            last_long_utc_ms: AtomicU64::new(0),
        }
    }

    fn record(&self, elapsed: Duration) {
        self.samples.fetch_add(1, Relaxed);
        self.peak_ms.fetch_max(elapsed.as_millis() as u64, Relaxed);
        if elapsed >= Duration::from_secs(10) {
            self.over_10s.fetch_add(1, Relaxed);
            if elapsed >= Duration::from_secs(30) {
                self.over_30s.fetch_add(1, Relaxed);
            }
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            self.last_long_utc_ms
                .fetch_max(now.as_millis() as u64, Relaxed);
        }
    }
}

pub(super) fn ping_interval(elapsed: Duration) {
    ARRIVALS.record(elapsed);
}
static FURNITURE_GATE: Stage = Stage::new("furniture_room_wait");
static FURNITURE_DB: Stage = Stage::new("furniture_db_wait");
static FURNITURE_BEGIN: Stage = Stage::new("furniture_begin");
static FURNITURE_COMMIT: Stage = Stage::new("furniture_commit");
static SNAPSHOT: Stage = Stage::new("scene_snapshot");
static SNAPSHOT_COUNT: AtomicU64 = AtomicU64::new(0);
static SNAPSHOT_BYTES: AtomicU64 = AtomicU64::new(0);
static SNAPSHOT_MAX: AtomicU64 = AtomicU64::new(0);

/// After a 1202/1016, the session still has to finish the current request
/// before reading the next heartbeat. Distinguish this tail from send pressure.
pub(crate) struct Transfer(Instant);

#[repr(usize)]
pub(crate) enum TransferStep {
    Destination,
    Departure,
    Checkpoint,
    Plaza,
    Chat,
    Story,
    Deposit,
}
static TRANSFER_WORK: [Stage; 7] = [
    Stage::new("destination"),
    Stage::new("departure"),
    Stage::new("checkpoint"),
    Stage::new("plaza"),
    Stage::new("chat"),
    Stage::new("story"),
    Stage::new("deposit"),
];
impl Transfer {
    pub(crate) fn new() -> Self {
        Self(Instant::now())
    }
    pub(crate) fn mark(&mut self, step: TransferStep) {
        let now = Instant::now();
        TRANSFER_WORK[step as usize].record(1201, now.duration_since(self.0));
        self.0 = now;
    }
}

pub(crate) enum FurnitureStep {
    Room,
    Begin,
    Advisory,
    Commit,
}

impl FurnitureStep {
    pub(crate) fn record(self, elapsed: Duration) {
        let stage = match self {
            Self::Room => &FURNITURE_GATE,
            Self::Begin => &FURNITURE_BEGIN,
            Self::Advisory => &FURNITURE_DB,
            Self::Commit => &FURNITURE_COMMIT,
        };
        // These stages are shared by multiple message IDs.
        stage.record(0, elapsed);
    }
}

pub(crate) fn scene_snapshot(bytes: usize, elapsed: Duration) {
    SNAPSHOT_COUNT.fetch_add(1, Relaxed);
    SNAPSHOT_BYTES.fetch_add(bytes as u64, Relaxed);
    SNAPSHOT_MAX.fetch_max(bytes as u64, Relaxed);
    SNAPSHOT.record(1016, elapsed);
}

/// Queue time ends at dequeue. Completion of the containing batch bounds the
/// time to write the pong, including a large scene frame ahead of it.
pub(super) fn pong_complete(elapsed: Duration, ok: bool) {
    if ok {
        PONG_BATCH.record(1008, elapsed);
        PONG_COUNT.fetch_add(1, Relaxed);
        PONG_PEAK_US.fetch_max(elapsed.as_micros() as u64, Relaxed);
    } else {
        // Preserve slow failures without treating them as completed flushes.
        PONG_BATCH.record_slow(1008, elapsed);
    }
}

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
    timings: Distribution,
    sample_rate: u32,
    name: &'static str,
    next_sample_ms: AtomicU64,
    slow: AtomicU64,
    worst_ms: AtomicU64,
    last_utc_ms: AtomicU64,
    last_message: AtomicU32,
}

// Keep the existing slow_stages schema and every >=100 ms event intact.
pub(super) fn timings(out: &mut serde_json::Map<String, serde_json::Value>) {
    for stage in [
        &SESSION_GATE,
        &DISPATCH,
        &PONG_QUEUE,
        &PONG_BATCH,
        &WRITE,
        &FURNITURE_GATE,
        &FURNITURE_BEGIN,
        &FURNITURE_DB,
        &FURNITURE_COMMIT,
        &SNAPSHOT,
    ] {
        out.insert(
            stage.name.to_owned(),
            stage.timings.summary(stage.sample_rate),
        );
    }
    for (prefix, stages) in [
        ("heartbeat", &PING_WORK[..]),
        ("transfer", &TRANSFER_WORK[..]),
    ] {
        for stage in stages {
            out.insert(
                format!("{prefix}_{}", stage.name),
                stage.timings.summary(stage.sample_rate),
            );
        }
    }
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
    let transfer: serde_json::Map<_, _> = TRANSFER_WORK
        .iter()
        .map(|step| (step.name.to_owned(), step.summary()))
        .collect();
    result["dispatch"]["transfer"] = transfer.into();
    for stage in [
        &FURNITURE_GATE,
        &FURNITURE_BEGIN,
        &FURNITURE_DB,
        &FURNITURE_COMMIT,
    ] {
        result["dispatch"][stage.name] = stage.summary();
    }
    let mut snapshot = SNAPSHOT.summary();
    snapshot["count"] = SNAPSHOT_COUNT.load(Relaxed).into();
    snapshot["body_bytes"] = SNAPSHOT_BYTES.load(Relaxed).into();
    snapshot["largest_body_bytes"] = SNAPSHOT_MAX.load(Relaxed).into();
    result["dispatch"]["scene_snapshot"] = snapshot;
    result["pong_queue"]["through_batch_flush"] = PONG_BATCH.summary();
    result["pong_queue"]["flushed"] = PONG_COUNT.load(Relaxed).into();
    result["pong_queue"]["peak_successful_flush_us"] = PONG_PEAK_US.load(Relaxed).into();
    result["pong_queue"]["request_intervals"] = serde_json::json!({
        "samples": ARRIVALS.samples.load(Relaxed),
        "at_least_10s": ARRIVALS.over_10s.load(Relaxed),
        "at_least_30s": ARRIVALS.over_30s.load(Relaxed),
        "peak_ms": ARRIVALS.peak_ms.load(Relaxed),
        "last_long_utc_ms": ARRIVALS.last_long_utc_ms.load(Relaxed)
    });
    result.into()
}

impl Stage {
    fn summary(&self) -> serde_json::Value {
        serde_json::json!({
            "over_100ms": self.slow.load(Relaxed),
            "peak_ms": self.worst_ms.load(Relaxed),
            "last_utc_ms": self.last_utc_ms.load(Relaxed),
        })
    }

    const fn hot(name: &'static str) -> Self {
        Self {
            sample_rate: perf::SAMPLE_RATE,
            ..Self::new(name)
        }
    }

    const fn new(name: &'static str) -> Self {
        Self {
            name,
            timings: Distribution::new(),
            sample_rate: 1,
            next_sample_ms: AtomicU64::new(0),
            slow: AtomicU64::new(0),
            worst_ms: AtomicU64::new(0),
            last_utc_ms: AtomicU64::new(0),
            last_message: AtomicU32::new(0),
        }
    }

    pub(super) fn record(&self, message_id: u32, elapsed: Duration) {
        if self.sample_rate == 1 || perf::sample() {
            self.timings.record(elapsed);
        }
        self.record_slow(message_id, elapsed);
    }

    fn record_slow(&self, message_id: u32, elapsed: Duration) {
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
fn heartbeat_interval_counts_boundaries_without_logging_normal_clients() {
    let gaps = Gaps::new();
    for ms in [5000, 9999, 10000, 29999, 30000, 37001] {
        gaps.record(Duration::from_millis(ms));
    }
    assert_eq!(gaps.samples.load(Relaxed), 6);
    assert_eq!(gaps.over_10s.load(Relaxed), 4);
    assert_eq!(gaps.over_30s.load(Relaxed), 2);
    assert_eq!(gaps.peak_ms.load(Relaxed), 37001);
    assert_ne!(gaps.last_long_utc_ms.load(Relaxed), 0);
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
