use super::Failure;
use std::{num::NonZeroUsize, sync::Arc, time::Duration};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Memory-hard password work has its own budget. Session resume and game traffic
/// use neither the CPU slots nor this short queue.
pub(super) struct PasswordWorkers {
    running: Arc<Semaphore>,
    waiting: Semaphore,
    limit: usize,
    queue_limit: usize,
}
impl PasswordWorkers {
    pub(super) fn capacity(&self) -> usize {
        self.limit
    }

    pub(super) fn configured() -> anyhow::Result<Self> {
        let limit = match std::env::var("OFSF_PASSWORD_JOBS") {
            Ok(value) => value.parse::<NonZeroUsize>()?.get(),
            Err(std::env::VarError::NotPresent) => 8,
            Err(e) => return Err(e.into()),
        };
        anyhow::ensure!(
            limit <= Semaphore::MAX_PERMITS,
            "OFSF_PASSWORD_JOBS exceeds the supported semaphore range"
        );
        Ok(Self::new(limit))
    }
    fn new(limit: usize) -> Self {
        let queue_limit = limit.saturating_mul(2).min(64);
        Self {
            running: Arc::new(Semaphore::new(limit)),
            waiting: Semaphore::new(queue_limit),
            limit,
            queue_limit,
        }
    }
    pub(super) async fn acquire(&self) -> Result<OwnedSemaphorePermit, Failure> {
        if let Ok(permit) = self.running.clone().try_acquire_owned() {
            return Ok(permit);
        }
        let _place = self
            .waiting
            .try_acquire()
            .map_err(|_| Failure(429, "rate_limited"))?;
        tokio::time::timeout(Duration::from_secs(3), self.running.clone().acquire_owned())
            .await
            .map_err(|_| Failure(429, "rate_limited"))?
            .map_err(|_| Failure(503, "hash_unavailable"))
    }
    pub(super) fn telemetry(&self) -> serde_json::Value {
        serde_json::json!({"limit":self.limit,"in_use":self.limit-self.running.available_permits(),
            "waiting":self.queue_limit-self.waiting.available_permits(),"queue_limit":self.queue_limit})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn queued_job_reserves_the_next_slot_before_new_arrivals() {
        let workers = PasswordWorkers::new(1);
        // Leave both waiters parked between handoffs. A separate OS thread then
        // attempts to barge before the executor can poll the entitled waiter.
        for _ in 0..32 {
            let occupied = workers.acquire().await.ok().unwrap();
            let first = workers.acquire();
            let second = workers.acquire();
            tokio::pin!(first, second);
            for mut pending in [first.as_mut(), second.as_mut()] {
                tokio::select! {
                    biased;
                    _ = &mut pending => panic!("all slots are occupied"),
                    _ = std::future::ready(()) => {}
                }
            }
            let barge = || {
                std::thread::scope(|scope| {
                    scope
                        .spawn(|| {
                            for _ in 0..4096 {
                                assert!(workers.running.clone().try_acquire_owned().is_err());
                            }
                        })
                        .join()
                        .unwrap();
                })
            };
            drop(occupied);
            barge();
            drop(first.await.ok().unwrap());
            barge();
            assert!(second.await.is_ok());
        }
    }

    #[tokio::test]
    async fn cancelled_request_keeps_its_slot_until_blocking_work_finishes() {
        let workers = PasswordWorkers::new(1);
        let slot = workers.acquire().await.ok().unwrap();
        let (started, running) = tokio::sync::oneshot::channel();
        let (finish, finished) = std::sync::mpsc::channel();
        let request = tokio::spawn(async move {
            tokio::task::spawn_blocking(move || {
                let _slot = slot;
                let _ = started.send(());
                let _ = finished.recv();
            })
            .await
            .unwrap()
        });
        running.await.unwrap();
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        assert!(workers.running.clone().try_acquire_owned().is_err());
        finish.send(()).unwrap();
        assert!(workers.acquire().await.is_ok());
    }
    #[tokio::test]
    async fn transient_burst_waits_without_taking_more_hash_slots() {
        let jobs = Arc::new(PasswordWorkers::new(1));
        let current = jobs.acquire().await.ok().unwrap();
        let mut waiters = Vec::new();
        for _ in 0..2 {
            let workers = jobs.clone();
            waiters.push(tokio::spawn(async move { workers.acquire().await.is_ok() }));
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            while jobs.waiting.available_permits() != 0 {
                tokio::task::yield_now().await
            }
        })
        .await
        .unwrap();
        assert!(matches!(jobs.acquire().await, Err(Failure(429, _))));
        drop(current);
        for waiter in waiters {
            assert!(waiter.await.unwrap());
        }
        assert_eq!(jobs.running.available_permits(), 1);
        assert_eq!(jobs.waiting.available_permits(), 2);
    }
}
