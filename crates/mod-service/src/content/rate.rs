//! One shared byte clock per traffic class. Never hold the clock while waiting or writing.
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};
use tokio::{sync::Notify, time::sleep_until};

struct Clock {
    bandwidth: u64,
    ready_at: Instant,
}

impl Clock {
    fn reserve(&mut self, now: Instant, bytes: usize) -> Instant {
        if self.bandwidth == 0 {
            return now;
        }
        // Account for timer rounding instead of adding a complete timer tick
        // to every 64 KiB write. Idle connections cannot bank unlimited credit.
        let credit = Duration::from_millis(16);
        self.ready_at = self.ready_at.max(now - credit)
            + Duration::from_secs_f64(bytes as f64 / self.bandwidth as f64);
        self.ready_at
    }
}

pub(super) struct Rate {
    clock: Mutex<Clock>,
    changed: Notify,
    sent: AtomicU64,
}

impl Rate {
    pub(super) fn new(bandwidth: u64) -> Self {
        Self {
            clock: Mutex::new(Clock {
                bandwidth,
                ready_at: Instant::now(),
            }),
            changed: Notify::new(),
            sent: AtomicU64::new(0),
        }
    }

    pub(super) fn update(&self, bandwidth: u64) {
        let mut clock = self.clock.lock().unwrap();
        if clock.bandwidth != bandwidth {
            clock.bandwidth = bandwidth;
            clock.ready_at = Instant::now();
            self.changed.notify_waiters();
        }
    }

    pub(super) fn record(&self, bytes: usize) {
        self.sent.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    pub(super) fn bytes_sent(&self) -> u64 {
        self.sent.load(Ordering::Relaxed)
    }

    pub(super) async fn throttle(&self, bytes: usize) {
        loop {
            let changed = self.changed.notified();
            let next = self.clock.lock().unwrap().reserve(Instant::now(), bytes);
            if next <= Instant::now() {
                return;
            }
            // An edit invalidates outstanding reservations under the old cap.
            tokio::select! {
                biased;
                _ = changed => continue,
                _ = sleep_until(next.into()) => return,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compensates_for_late_wakes_without_accumulating_idle_credit() {
        let mut now = Instant::now();
        let mut clock = Clock {
            bandwidth: 64 << 20,
            ready_at: now,
        };
        now += Duration::from_secs(10);
        let start = now;
        for _ in 0..1024 {
            if clock.reserve(now, 65536) > now {
                now += Duration::from_millis(15);
            }
        }
        assert!((984..=1016).contains(&(now - start).as_millis()));
        clock.bandwidth = 256 << 10;
        let later = now + Duration::from_secs(1);
        assert_eq!(
            clock.reserve(later, 65536) - later,
            Duration::from_millis(234)
        );
    }
    #[tokio::test]
    async fn edit_wakes_pending_reservations() {
        let rate = Rate::new(1);
        let wait = rate.throttle(65536);
        tokio::pin!(wait);
        assert!(tokio::time::timeout(Duration::from_millis(5), &mut wait)
            .await
            .is_err());
        rate.update(64 << 20);
        tokio::time::timeout(Duration::from_millis(150), wait)
            .await
            .unwrap();
    }
}
