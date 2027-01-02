//! Realm-wide bounded distributions. No identifiers, high-cardinality labels
//! or management locks on the packet path. Buckets are disjoint and cumulative
//! since process start, so two reads also give a recent-window distribution.
use std::{
    cell::Cell,
    ops::{Deref, DerefMut},
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Mutex, MutexGuard,
    },
    time::{Duration, Instant},
};

const BUCKETS: usize = 28; // 1 us through 2^26 us, plus overflow
pub(super) const SAMPLE_RATE: u32 = 64;

// Use high bits to avoid always sampling the same position of a regular burst.
// Independence and unpredictability are not required for diagnostics.
// Start concurrent workers in different phases so short bursts do not
// repeatedly sample the same receiver across every worker.
static SEED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x9e37_79b9);
thread_local! { static SEQUENCE: Cell<u32> = Cell::new(SEED.fetch_add(0x9e37_79b9, Relaxed)); }

#[cfg(test)]
pub(super) fn reset_sampler() {
    SEQUENCE.with(|seed| seed.set(0x9e37_79b9));
}

#[inline]
pub(crate) fn sample() -> bool {
    SEQUENCE.with(|seed| {
        let value = seed.get().wrapping_mul(1664525).wrapping_add(1013904223);
        seed.set(value);
        value < (u32::MAX / SAMPLE_RATE + 1)
    })
}

#[repr(align(64))]
pub(super) struct Distribution {
    counts: [AtomicU64; BUCKETS],
}

impl Distribution {
    pub(super) const fn new() -> Self {
        Self {
            counts: [const { AtomicU64::new(0) }; BUCKETS],
        }
    }

    #[inline]
    pub(super) fn record(&self, elapsed: Duration) {
        // A 1001 ns observation must not be reported as <= 1 us.
        let us = elapsed.as_nanos().div_ceil(1000).min(u64::MAX as u128) as u64;
        let index = (u64::BITS - us.saturating_sub(1).leading_zeros()) as usize;
        self.counts[index.min(BUCKETS - 1)].fetch_add(1, Relaxed);
    }

    pub(super) fn summary(&self, rate: u32) -> serde_json::Value {
        let counts: [u64; BUCKETS] = std::array::from_fn(|i| self.counts[i].load(Relaxed));
        let total: u64 = counts.iter().sum();
        let quantile = |pct: u64| {
            if total == 0 {
                return None;
            }
            let rank = (total as u128 * pct as u128).div_ceil(100) as u64;
            let mut n = 0;
            for (i, count) in counts[..BUCKETS - 1].iter().enumerate() {
                n += count;
                if n >= rank {
                    return Some(1u64 << i);
                }
            }
            None // Do not underreport the final, unbounded bucket.
        };
        serde_json::json!({
            "one_in": rate, "samples": total, "buckets": counts,
            "p50_le_us": quantile(50), "p95_le_us": quantile(95),
            "p99_le_us": quantile(99)
        })
    }
}

pub(crate) struct Metric {
    name: &'static str,
    rate: u32,
    timing: Distribution,
}

impl Metric {
    const fn new(name: &'static str, rate: u32) -> Self {
        Self {
            name,
            rate,
            timing: Distribution::new(),
        }
    }

    pub(crate) fn record(&self, elapsed: Duration) {
        self.timing.record(elapsed);
    }
}

pub(crate) static MOVE_READ: LockMetric =
    LockMetric::new("movement_read_wait", "movement_read_held", SAMPLE_RATE);
pub(crate) static MOVE_APPLY: LockMetric =
    LockMetric::new("movement_apply_wait", "movement_apply_held", SAMPLE_RATE);
pub(crate) static ATTACH: LockMetric = LockMetric::new("attach_wait", "attach_held", 1);
pub(crate) static LAYOUT_PREPARE: Metric = Metric::new("layout_prepare", 1);
pub(crate) static PROJECTION: Metric = Metric::new("snapshot_projection", 1);
pub(crate) static ENCODE: Metric = Metric::new("snapshot_encode", 1);
pub(crate) static QUEUE_SNAPSHOT: Metric = Metric::new("snapshot_map_and_enqueue", 1);
pub(crate) static CHECKPOINT_SCAN: Metric = Metric::new("checkpoint_scan", 1);
pub(crate) static CHECKPOINT_SQL: Metric = Metric::new("checkpoint_sql", 1);
pub(crate) static DECK_WAIT: Metric = Metric::new("deck_tick_lock_wait", 1);
pub(crate) static DECK_CHECK: Metric = Metric::new("deck_check_lock_wait", 1);
pub(crate) static DECK_COST: Metric = Metric::new("deck_tick_work", 1);
pub(crate) static DECK_LATE: Metric = Metric::new("deck_active_late", 1);
pub(super) static QUEUE: Metric = Metric::new("game_queue", SAMPLE_RATE);

pub(crate) struct LockMetric {
    wait: Metric,
    held: Metric,
}

impl LockMetric {
    const fn new(wait: &'static str, held: &'static str, rate: u32) -> Self {
        Self {
            wait: Metric::new(wait, rate),
            held: Metric::new(held, rate),
        }
    }

    #[inline]
    pub(crate) fn lock<'a, T>(&'static self, lock: &'a Mutex<T>, observe: bool) -> Measured<'a, T> {
        let began = observe.then(Instant::now);
        let guard = lock.lock().unwrap();
        let stamp = began.map(|began| Stamp {
            metric: self,
            began,
            acquired: Instant::now(),
        });
        Measured {
            guard,
            _stamp: stamp,
        }
    }
}

// Field order releases the lock before recording either histogram, including
// on early returns. No additional clock read on unsampled movement.
pub(crate) struct Measured<'a, T> {
    guard: MutexGuard<'a, T>,
    _stamp: Option<Stamp>,
}
impl<T> Deref for Measured<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}
impl<T> DerefMut for Measured<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}
struct Stamp {
    metric: &'static LockMetric,
    began: Instant,
    acquired: Instant,
}
impl Drop for Stamp {
    fn drop(&mut self) {
        let elapsed = self.acquired.elapsed();
        self.metric
            .wait
            .record(self.acquired.duration_since(self.began));
        self.metric.held.record(elapsed);
    }
}

pub(crate) fn report() -> serde_json::Value {
    let mut samples = serde_json::Map::new();
    for metric in [
        &MOVE_READ.wait,
        &MOVE_READ.held,
        &MOVE_APPLY.wait,
        &MOVE_APPLY.held,
        &ATTACH.wait,
        &ATTACH.held,
        &LAYOUT_PREPARE,
        &PROJECTION,
        &ENCODE,
        &QUEUE_SNAPSHOT,
        &CHECKPOINT_SCAN,
        &CHECKPOINT_SQL,
        &DECK_WAIT,
        &DECK_CHECK,
        &DECK_COST,
        &DECK_LATE,
        &QUEUE,
    ] {
        samples.insert(metric.name.to_owned(), metric.timing.summary(metric.rate));
    }
    super::delay::timings(&mut samples);
    let bounds: Vec<_> = (0..BUCKETS)
        .map(|i| (i < BUCKETS - 1).then_some(1u64 << i))
        .collect();
    serde_json::json!({ "bounds_us": bounds, "timings": samples, "delivery": super::delivery::summary() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_do_not_round_down_or_hide_overflow() {
        let d = Distribution::new();
        assert!(d.summary(1)["p50_le_us"].is_null());
        for ns in [0, 1, 1000, 1001, 2000, 2001, 4000, 4001] {
            d.record(Duration::from_nanos(ns));
        }
        let v = d.summary(1);
        assert_eq!(v["samples"], 8);
        assert_eq!(v["buckets"][0], 3);
        assert_eq!(v["p50_le_us"], 2);
        assert_eq!(v["p99_le_us"], 8);
        d.record(Duration::MAX);
        assert!(d.summary(1)["p99_le_us"].is_null());
    }

    #[test]
    fn lock_records_both_sides_without_requiring_a_normal_return() {
        static PAIR: LockMetric = LockMetric::new("test_wait", "test_held", 1);
        let state = Mutex::new(0u32);
        let mutate = |sample| -> Option<()> {
            let mut guard = PAIR.lock(&state, sample);
            *guard += 1;
            None?
        };
        assert!(mutate(true).is_none());
        assert!(mutate(false).is_none());
        assert_eq!(*state.try_lock().unwrap(), 2);
        assert_eq!(PAIR.wait.timing.summary(1)["samples"], 1);
        assert_eq!(PAIR.held.timing.summary(1)["samples"], 1);
    }
}
