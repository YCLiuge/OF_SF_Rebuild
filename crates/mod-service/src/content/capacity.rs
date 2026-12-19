//! A download owns one permit until its transfer exits, including cancellation.
//! Shrinking the limit blocks new admissions without interrupting current ranges.
use super::Rate;
use of_delivery_control::{now, Control, Limits, Status};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

struct State {
    limits: Limits,
    active: usize,
}

pub(super) struct Capacity {
    state: Mutex<State>,
    pub(super) rate: Rate,
}

pub(super) struct Permit<'a>(&'a Capacity);
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().active -= 1;
    }
}

impl Capacity {
    pub(super) fn new(limits: Limits) -> Self {
        Self {
            state: Mutex::new(State { limits, active: 0 }),
            rate: Rate::new(limits.bytes_per_second),
        }
    }

    pub(super) fn acquire(&self) -> Option<Permit<'_>> {
        let mut state = self.state.lock().unwrap();
        if state.active >= state.limits.parallel {
            return None;
        }
        state.active += 1;
        Some(Permit(self))
    }

    fn apply(&self, next: Limits) -> bool {
        let mut state = self.state.lock().unwrap();
        if next.revision <= state.limits.revision {
            return next == state.limits;
        }
        self.rate.update(next.bytes_per_second);
        state.limits = next;
        true
    }

    pub(super) fn watch(self: &Arc<Self>, control: Control) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut last = Instant::now();
            let mut bytes = 0;
            let mut prior_error = false;
            let mut last_report = None;
            loop {
                let Some(capacity) = weak.upgrade() else {
                    break;
                };
                let files = control.clone();
                let result = tokio::task::spawn_blocking(move || {
                    let applied = files.limits().is_ok_and(|new| capacity.apply(new));
                    let state = capacity.state.lock().unwrap();
                    let (limits, active) = (state.limits, state.active);
                    drop(state);
                    let instant = Instant::now();
                    let total = capacity.rate.bytes_sent();
                    let elapsed = instant.duration_since(last).as_secs_f64();
                    let status = Status {
                        applied: limits,
                        active,
                        throughput: ((total - bytes) as f64 / elapsed.max(0.001)) as u64,
                        sampled_at: now(),
                        read_error: !applied,
                    };
                    let key = (limits, active, !applied);
                    if last_report != Some(key)
                        || elapsed >= 4.0
                        || (total != bytes && elapsed >= 1.0)
                    {
                        files.report(status)?;
                        return Ok::<_, std::io::Error>((instant, total, Some(key), !applied));
                    }
                    Ok((last, bytes, last_report, !applied))
                })
                .await;
                let error = match result {
                    Ok(Ok((sent_at, count, report, bad))) => {
                        last = sent_at;
                        bytes = count;
                        last_report = report;
                        bad
                    }
                    _ => true,
                };
                if error != prior_error {
                    eprintln!("Delivery policy or status file error: {error}");
                    prior_error = error;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shrink_without_evicting_and_reject_stale_changes() {
        let start = Limits {
            revision: 1,
            bytes_per_second: 4 << 20,
            parallel: 2,
        };
        let cap = Capacity::new(start);
        let a = cap.acquire().unwrap();
        let b = cap.acquire().unwrap();
        assert!(cap.acquire().is_none());
        assert!(cap.apply(Limits {
            revision: 2,
            parallel: 1,
            ..start
        }));
        assert!(!cap.apply(start));
        assert!(!cap.apply(Limits {
            revision: 2,
            ..start
        }));
        drop(a);
        assert!(cap.acquire().is_none());
        drop(b);
        assert!(cap.acquire().is_some());
    }
}
