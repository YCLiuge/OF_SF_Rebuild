//! Per-thread stripes keep fan-out independent of a shared statistics lock.
//! A successful flush confirms the local transport, not remote application.
use super::*;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

const LANES: usize = 64;
const NAMES: [&str; 4] = ["movement_1206", "presence_1208", "snapshot_1016", "other"];

#[derive(Default)]
struct Totals {
    queued: AtomicU64,
    skipped: AtomicU64,
    rejected: AtomicU64,
    flushed: AtomicU64,
    write_failed: AtomicU64,
}

#[repr(align(64))]
#[derive(Default)]
struct Lane {
    frames: [Totals; NAMES.len()],
    candidates: AtomicU64,
    adjacent: AtomicU64,
    ready: AtomicU64,
    overlap: AtomicU64,
}

static STATS: std::sync::LazyLock<[Lane; LANES]> =
    std::sync::LazyLock::new(|| std::array::from_fn(|_| Lane::default()));
static NEXT: AtomicUsize = AtomicUsize::new(0);
thread_local! {
    static LANE: &'static Lane = &STATS[NEXT.fetch_add(1, Relaxed) % LANES];
}

fn kind(id: u32) -> usize {
    match id {
        1206 => 0,
        1208 => 1,
        1016 => 2,
        _ => 3,
    }
}

#[inline]
pub(super) fn admission(id: u32, result: &io::Result<bool>) {
    LANE.with(|lane| {
        let counters = &lane.frames[kind(id)];
        let cell = match result {
            Ok(true) => &counters.queued,
            Ok(false) => &counters.skipped,
            Err(_) => &counters.rejected,
        };
        cell.fetch_add(1, Relaxed);
    });
}

// Count the actual enqueue results while consuming the room iterator. A
// projection with a different message ID still belongs to its own counters.
#[inline]
fn tally(id: u32, results: impl Iterator<Item = (u32, io::Result<bool>)>) -> (usize, [usize; 3]) {
    let (mut queued, mut skipped, mut rejected, mut other) = (0usize, 0, 0, 0);
    for (msg_id, result) in results {
        if msg_id != id {
            admission(msg_id, &result);
            other += 1;
            continue;
        }
        match result {
            Ok(true) => queued += 1,
            Ok(false) => skipped += 1,
            Err(_) => rejected += 1,
        }
    }
    (
        queued + skipped + rejected + other,
        [queued, skipped, rejected],
    )
}

#[inline]
pub(super) fn fanout(id: u32, results: impl Iterator<Item = (u32, io::Result<bool>)>) -> usize {
    let (recipients, counts) = tally(id, results);
    if recipients != 0 {
        LANE.with(|lane| {
            let frame = &lane.frames[kind(id)];
            let cells = [&frame.queued, &frame.skipped, &frame.rejected];
            for (cell, n) in cells.into_iter().zip(counts) {
                if n != 0 {
                    cell.fetch_add(n as u64, Relaxed);
                }
            }
        });
    }
    recipients
}

pub(crate) fn ready(overlaps: bool) {
    LANE.with(|lane| {
        lane.ready.fetch_add(1, Relaxed);
        if overlaps {
            lane.overlap.fetch_add(1, Relaxed);
        }
    });
}

// Independent fields let the probe sample the same queue population. Store
// nanoseconds since the first sample so both still fit in one Option<Instant>.
static ORIGIN: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);

#[derive(Clone, Copy, Default)]
pub(super) struct Observation {
    group: Option<NonZeroU64>,
    queued_ns: Option<NonZeroU64>,
}

impl Observation {
    #[inline]
    pub(super) fn timestamp(id: u32, group: Option<NonZeroU64>) -> Self {
        let queued_ns = (id == 1008 || perf::sample()).then(|| {
            // Reserve zero for unsampled frames, including on coarse clocks.
            let ns = ORIGIN.elapsed().as_nanos().min(u128::from(u64::MAX - 1));
            NonZeroU64::new(ns as u64 + 1).unwrap()
        });
        Self { group, queued_ns }
    }

    #[inline]
    fn queued_at(self) -> Option<Instant> {
        let ns = self.queued_ns?.get() - 1;
        Some(*ORIGIN + Duration::from_nanos(ns))
    }
}

#[derive(Default)]
struct Adjacency {
    last: Option<NonZeroU64>,
    candidates: u64,
    adjacent: u64,
}

impl Adjacency {
    fn observe(&mut self, sample: Observation) {
        if let Some(token) = sample.group {
            self.candidates += 1;
            self.adjacent += u64::from(self.last == Some(token));
            self.last = Some(token);
        } else {
            self.last = None;
        }
    }
}

pub(super) fn complete(batch: &[Outbound], start: Instant, end: Instant, flushed: bool) {
    let mut counts = [0u64; NAMES.len()];
    let mut window = Adjacency::default();
    for frame in batch {
        let id = frame.packet.msg_id;
        counts[kind(id)] += 1;
        window.observe(frame.observation);
        if let Some(at) = frame.observation.queued_at() {
            let age = start.saturating_duration_since(at);
            if id == 1008 {
                delay::PONG_QUEUE.record(1008, age);
                delay::pong_complete(end.saturating_duration_since(at), flushed);
            } else {
                perf::QUEUE.record(age);
            }
        }
    }
    LANE.with(|lane| {
        for (counters, n) in lane.frames.iter().zip(counts) {
            if n != 0 {
                let dst = if flushed {
                    &counters.flushed
                } else {
                    &counters.write_failed
                };
                dst.fetch_add(n, Relaxed);
            }
        }
        if flushed && window.candidates != 0 {
            lane.candidates.fetch_add(window.candidates, Relaxed);
            lane.adjacent.fetch_add(window.adjacent, Relaxed);
        }
    });
}

fn summarize(lanes: &[Lane]) -> serde_json::Value {
    let sum = |read: &dyn Fn(&Lane) -> u64| lanes.iter().map(read).sum::<u64>();
    let mut frames = serde_json::Map::new();
    for (i, name) in NAMES.iter().enumerate() {
        let queued = sum(&|l| l.frames[i].queued.load(Relaxed));
        let skipped = sum(&|l| l.frames[i].skipped.load(Relaxed));
        let rejected = sum(&|l| l.frames[i].rejected.load(Relaxed));
        let flushed = sum(&|l| l.frames[i].flushed.load(Relaxed));
        let write_failed = sum(&|l| l.frames[i].write_failed.load(Relaxed));
        // Reader drop and concurrent reserved sends can race. Do not drain
        // the receiver twice or add bookkeeping to every successful send.
        let unconfirmed = queued.saturating_sub(flushed).saturating_sub(write_failed);
        frames.insert(
            name.to_string(),
            serde_json::json!({
                "attempted": queued + skipped + rejected,
                "queued": queued, "skipped": skipped, "rejected": rejected,
                "flushed": flushed, "write_failed": write_failed, "unconfirmed": unconfirmed,
            }),
        );
    }
    serde_json::json!({
        "frames": frames,
        "unconfirmed_scope": "Approximate queued minus flushed and write_failed. Includes pending writes and frames discarded on close, write failure or after 1010. Counters are read independently.",
        "movement_probe": {
            "enabled": crate::scene::movement_observation(),
            "ready_publications": sum(&|l| l.ready.load(Relaxed)),
            "overlapping_publications": sum(&|l| l.overlap.load(Relaxed)),
            "candidate_frames": sum(&|l| l.candidates.load(Relaxed)),
            "adjacent_frames": sum(&|l| l.adjacent.load(Relaxed)),
        }
    })
}

pub(super) fn summary() -> serde_json::Value {
    summarize(&STATS[..])
}

#[cfg(test)]
#[path = "delivery/tests.rs"]
mod tests;
