use std::sync::{
    atomic::{AtomicUsize, Ordering::Relaxed},
    Arc,
};

/// Outbound packets never wait for capacity. A full queue rejects the send.
/// Track credits directly so returning a small packet does not visit an async
/// semaphore's waiter queue twice (once locally and once for the realm).
#[derive(Clone)]
pub(super) struct ByteBudget(Arc<AtomicUsize>);

pub(super) struct Reservation {
    available: Arc<AtomicUsize>,
    bytes: usize,
}

impl ByteBudget {
    pub fn new(bytes: usize) -> Self {
        Self(Arc::new(AtomicUsize::new(bytes)))
    }

    pub fn available_permits(&self) -> usize {
        self.0.load(Relaxed)
    }

    pub fn reserve(&self, bytes: u32) -> Option<Reservation> {
        let bytes = bytes as usize;
        // The counter carries only a byte total. Packet publication and
        // ownership transfer still use the ordered mpsc queue.
        self.0
            .fetch_update(Relaxed, Relaxed, |n| n.checked_sub(bytes))
            .ok()?;
        Some(Reservation {
            available: self.0.clone(),
            bytes,
        })
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.available.fetch_add(self.bytes, Relaxed);
    }
}

/// Receivers normally charge separate counters. Large frames can borrow idle
/// capacity anywhere in the realm, including scattered free bytes.
pub(super) struct OutputBudget {
    lanes: Box<[ByteBudget]>,
}

pub(super) enum Charge {
    Single { _permit: Reservation },
    Split { _permits: Vec<Reservation> },
}

impl Charge {
    pub fn one(permit: Reservation) -> Self {
        Self::Single { _permit: permit }
    }
}

impl OutputBudget {
    pub fn new(bytes: usize) -> Self {
        let lanes = (bytes / (super::wire::MAX_BODY + 32)).clamp(1, 32);
        Self::striped(bytes, lanes)
    }
    fn striped(bytes: usize, count: usize) -> Self {
        let lanes = (0..count)
            .map(|i| ByteBudget::new(bytes / count + usize::from(i < bytes % count)))
            .collect();
        Self { lanes }
    }
    pub fn available_permits(&self) -> usize {
        self.lanes.iter().map(|s| s.available_permits()).sum()
    }
    pub fn charge(&self, uid: u32, mut bytes: u32) -> Option<Charge> {
        let first = uid as usize % self.lanes.len();
        let lanes = || self.lanes[first..].iter().chain(&self.lanes[..first]);
        for lane in lanes() {
            if let Some(permit) = lane.reserve(bytes) {
                return Some(Charge::one(permit));
            }
        }
        let mut permits = Vec::new();
        for lane in lanes() {
            let n = bytes.min(lane.available_permits() as u32);
            if n == 0 {
                continue;
            }
            if let Some(permit) = lane.reserve(n) {
                bytes -= n;
                permits.push(permit);
                if bytes == 0 {
                    return Some(Charge::Split { _permits: permits });
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concurrent_writers_never_overspend_and_return_every_credit() {
        let budget = ByteBudget::new(500);
        let start = std::sync::Barrier::new(12);
        let finish = std::sync::Barrier::new(12);
        let acquired = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..12 {
                scope.spawn(|| {
                    start.wait();
                    let credit = budget.reserve(75);
                    if credit.is_some() {
                        acquired.fetch_add(1, Relaxed);
                    }
                    finish.wait();
                    drop(credit);
                });
            }
        });
        assert_eq!(acquired.load(Relaxed), 6);
        assert_eq!(budget.available_permits(), 500);
        assert!(budget.reserve(501).is_none());
        assert_eq!(budget.available_permits(), 500);
    }

    #[test]
    fn fragmented_capacity_lends_and_refunds_the_whole_charge() {
        let budget = OutputBudget::striped(2048, 4);
        let occupants: Vec<_> = (0..4).map(|uid| budget.charge(uid, 300).unwrap()).collect();
        assert_eq!(budget.available_permits(), 848);
        assert!(budget.charge(3, 849).is_none());
        let across = budget.charge(3, 848).unwrap();
        assert_eq!(budget.available_permits(), 0);
        drop(occupants);
        assert_eq!(budget.available_permits(), 1200);
        drop(across);
        assert_eq!(budget.available_permits(), 2048);
    }
}
