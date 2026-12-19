//! Optional accounting for overload tests, including early driver exits.
//! Each task accumulates locally. A cancelled task contributes through Drop.
use super::{json, percentiles, Duration, Value};
use std::sync::{Mutex, OnceLock};

static TOTAL: OnceLock<Mutex<Totals>> = OnceLock::new();

#[derive(Default)]
struct Totals {
    planned: usize,
    target_deliveries: usize,
    attempted: usize,
    written: usize,
    rejected: usize,
    deliveries: usize,
    actual: Vec<u64>,
    planned_time: Vec<u64>,
    lag: Vec<u64>,
}

pub(super) fn enable(planned: usize, target_deliveries: usize) {
    TOTAL.get_or_init(|| {
        Mutex::new(Totals {
            planned,
            target_deliveries,
            ..Totals::default()
        })
    });
}

pub(super) fn active() -> bool {
    TOTAL.get().is_some()
}

pub(super) struct Progress {
    pub attempted: usize,
    pub written: usize,
    pub rejected: usize,
    pub deliveries: usize,
    timings: Option<Vec<[u64; 3]>>,
}

impl Progress {
    pub fn begin() -> Self {
        Self {
            attempted: 0,
            written: 0,
            rejected: 0,
            deliveries: 0,
            timings: active().then(Vec::new),
        }
    }

    pub fn confirm(&mut self, actual: Duration, planned: Duration, lag: Duration) {
        if let Some(values) = &mut self.timings {
            values.push([actual, planned, lag].map(|v| v.as_micros() as u64));
        }
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        let Some(values) = self.timings.take() else {
            return;
        };
        let mut total = TOTAL.get().unwrap().lock().unwrap();
        total.attempted += self.attempted;
        total.written += self.written;
        total.rejected += self.rejected;
        total.deliveries += self.deliveries;
        for [actual, planned, lag] in values {
            total.actual.push(actual);
            total.planned_time.push(planned);
            total.lag.push(lag);
        }
    }
}

pub(super) fn report() -> Value {
    let mut t = TOTAL.get().unwrap().lock().unwrap();
    let confirmed = t.actual.len();
    let mut data = json!({
        "planned": t.planned,
        "not_started": t.planned - t.attempted,
        "attempted": t.attempted,
        "write_incomplete": t.attempted - t.written,
        "write_completed": t.written,
        "confirmed": confirmed,
        "rejected": t.rejected,
        "unresolved": t.written.saturating_sub(confirmed + t.rejected),
        "target_movement_deliveries": t.target_deliveries,
        "verified_movement_deliveries": t.deliveries
    });
    if confirmed > 0 {
        data["confirmed_actual_ms"] = percentiles(&mut t.actual);
        data["confirmed_scheduled_ms"] = percentiles(&mut t.planned_time);
        data["confirmed_send_lag_ms"] = percentiles(&mut t.lag);
    }
    data
}
