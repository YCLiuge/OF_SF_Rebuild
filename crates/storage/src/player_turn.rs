use crate::Error;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Mutex as AsyncMutex, MutexGuard};

#[derive(Default)]
struct Lane {
    gate: Arc<AsyncMutex<()>>,
    holders: usize,
}
type Lanes = Mutex<HashMap<i64, Lane>>;

/// Wait for the player's local turn before checking out a database connection.
/// PostgreSQL still enforces ordering across processes and CLI invocations.
#[derive(Default)]
pub(crate) struct PlayerTurns {
    shards: [Lanes; 32],
}

pub(crate) struct Ticket<'a> {
    uid: i64,
    shard: &'a Lanes,
    gate: Arc<AsyncMutex<()>>,
}

impl PlayerTurns {
    pub(crate) fn reserve(&self, uid: i64) -> Result<Ticket<'_>, Error> {
        let shard = &self.shards[uid as usize % self.shards.len()];
        let mut lanes = shard.lock().unwrap_or_else(|e| e.into_inner());
        let entry = lanes.entry(uid).or_default();
        if entry.holders >= 128 {
            return Err(Error::Busy);
        }
        entry.holders += 1;
        Ok(Ticket {
            uid,
            shard,
            gate: entry.gate.clone(),
        })
    }
}

impl Ticket<'_> {
    pub(crate) async fn enter(&self) -> Result<MutexGuard<'_, ()>, Error> {
        tokio::time::timeout(Duration::from_secs(2), self.gate.lock())
            .await
            .map_err(|_| Error::Busy)
    }
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        let mut lanes = self.shard.lock().unwrap_or_else(|e| e.into_inner());
        let lane = lanes.get_mut(&self.uid).expect("a live ticket owns a lane");
        lane.holders -= 1;
        if lane.holders == 0 {
            lanes.remove(&self.uid);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn limits_and_reclaims_waiters_per_player() {
        let turns = PlayerTurns::default();
        let tickets: Vec<_> = (0..128).map(|_| turns.reserve(20).unwrap()).collect();
        assert!(matches!(turns.reserve(20), Err(Error::Busy)));
        assert!(turns.reserve(52).is_ok()); // same shard, distinct player
        drop(tickets);
        assert!(turns.shards.iter().all(|s| s.lock().unwrap().is_empty()));
    }
}
