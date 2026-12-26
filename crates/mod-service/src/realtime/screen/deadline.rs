//! Only a screen with a pending deadline has a timer. Expiry never depends on
//! a new player request, and a delayed timer always rechecks the current media.
use super::*;

pub(super) const EMPTY: Duration = Duration::from_secs(120);
pub(super) const PAUSED: Duration = Duration::from_secs(300);
const END_GRACE: Duration = Duration::from_secs(90);

impl Player {
    pub(super) fn release_at(&self) -> Option<Instant> {
        let Some(start) = self.started else {
            return Some(self.idle_until);
        };
        if self.live != 0 {
            return None;
        }
        let length = self.duration_ms?;
        Some(start + Duration::from_millis(length.saturating_sub(self.position)) + END_GRACE)
    }

    // The owner piggybacks the decoder duration on its existing snapshot.
    // Ignore stale hints instead of rejecting a client's resynchronization.
    pub(super) fn observe(&mut self, peer: &Peer, data: &Value, version: u64) -> bool {
        if self.owner.id != peer.id
            || self.started.is_none()
            || self.live != 0
            || self.bvid.is_empty()
            || data["screenId"].as_str() != Some(self.screen_id.as_str())
            || data["version"].as_u64() != Some(version)
        {
            return false;
        }
        let Some(length) = data["durationMs"]
            .as_u64()
            .filter(|n| (1..=DAY_MS).contains(n))
        else {
            return false;
        };
        if self.duration_ms == Some(length) {
            return false;
        }
        self.duration_ms = Some(length);
        true
    }
}

impl Screen {
    pub(super) fn deadline(&self) -> Option<Instant> {
        let player = self.player.as_ref()?;
        player
            .release_at()
            .into_iter()
            .chain(player.ballot.deadline())
            .min()
    }
}

impl Room {
    pub(super) fn expire_screen(&mut self, now: Instant) {
        let Some(player) = &mut self.screen.player else {
            return;
        };
        if player.release_at().is_some_and(|time| now >= time) {
            self.screen.clear();
            self.push_screen();
        } else if player.ballot.prune(&self.viewers, &player.owner, now) {
            self.push_screen();
        }
    }

    pub(super) fn arm_screen(&mut self, rooms: &Rooms) {
        let Some(when) = self.screen.deadline() else {
            self.screen.clock = None;
            return;
        };
        if let Some(clock) = &self.screen.clock {
            clock.send_if_modified(|current| {
                if *current == when {
                    return false;
                }
                *current = when;
                true
            });
            return;
        }
        let (clock, mut wake) = watch::channel(when);
        self.screen.clock = Some(clock);
        let key = folded(&self.name);
        let shard = Arc::downgrade(rooms);
        tokio::spawn(async move {
            loop {
                let at = *wake.borrow_and_update();
                tokio::select! {
                    update = wake.changed() => {
                        if update.is_err() { return }
                        continue;
                    }
                    _ = tokio::time::sleep_until(TokioInstant::from_std(at)) => {}
                }
                let Some(rooms) = shard.upgrade() else { return };
                let mut entries = rooms.lock().unwrap();
                // The old sender is dropped as soon as its screen is removed.
                if wake.has_changed().is_err() {
                    return;
                }
                let Some(room) = entries.get_mut(&key) else {
                    return;
                };
                room.expire_screen(Instant::now());
                room.arm_screen(&rooms);
            }
        });
    }
}
