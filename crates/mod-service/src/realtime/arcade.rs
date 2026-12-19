//! ARCADE / ARCADE_EVENT. A directory is local to one chat channel on one
//! relay. This is independent of GAME rooms and of SCREEN subscriptions.
use super::*;
use state::{Phase, Round};
use std::sync::Weak;

mod state;
#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Hall {
    matches: BTreeMap<String, Round>,
    clock: Option<Arc<()>>,
    listeners: HashMap<String, (Arc<Peer>, Option<Instant>)>,
}

// A legacy TCP session can join several channels but only one arcade match.
// Releasing that match invalidates all seats without locking another shard.
pub(super) struct Seat {
    current: Weak<String>,
    budget: Budget,
}

impl Seat {
    pub fn new() -> Self {
        Self {
            current: Weak::new(),
            budget: Budget::new(),
        }
    }
}

fn fault(code: &'static str) -> Fault {
    Fault(code, code)
}

impl Hall {
    // The legacy protocol sends an initial push. A managed connection may
    // only be using chat or SCREEN. Subscribe it on its first successful
    // ARCADE request. The arcade client polls every two seconds.
    pub(super) fn join_channel(&mut self, peer: &Arc<Peer>) {
        if peer.binding.is_none() {
            self.listeners.insert(peer.id.clone(), (peer.clone(), None));
        }
    }

    fn subscribe(&mut self, peer: &Arc<Peer>) {
        if peer.binding.is_some() {
            self.listeners
                .insert(peer.id.clone(), (peer.clone(), Some(Instant::now())));
        }
    }

    // Only channels with timed rounds need a clock. Hold neither the server
    // nor a user connection open, and never tick a replacement channel.
    fn run_clock(&mut self, rooms: &Rooms, key: String) {
        if self.clock.is_some() {
            return;
        }
        let owner = Arc::downgrade(self.clock.insert(Arc::new(())));
        let rooms = Arc::downgrade(rooms);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(250)).await;
                let Some(rooms) = rooms.upgrade() else { break };
                let mut shard = rooms.lock().unwrap();
                if owner.upgrade().is_none() {
                    break;
                }
                let Some(room) = shard.get_mut(&key) else {
                    break;
                };
                room.expire_arcade(millis());
                if room
                    .arcade
                    .matches
                    .values()
                    .all(|m| m.phase == Phase::Lobby)
                {
                    room.arcade.clock = None;
                    break;
                }
            }
        });
    }

    fn directory(&self, channel: &str, now: u64) -> Vec<Value> {
        self.matches
            .values()
            .map(|m| m.directory(channel, now))
            .collect()
    }

    fn fits(&self, channel: &str, next: &Round, now: u64) -> bool {
        // All events carry the whole directory. Check the largest snapshot
        // plus the proposed directory once, not once per room in that list.
        let mut directory = 0;
        let mut largest = 0;
        for m in self
            .matches
            .values()
            .filter(|m| m.id != next.id)
            .chain([next])
        {
            directory += m.directory(channel, now).to_string().len() + 1;
            largest = largest.max(m.snapshot(channel, now).to_string().len());
        }
        let overhead = frame(
            "ARCADE_EVENT",
            &json!({
                "type":"finished", "arcade":null, "rooms":[], "serverNowMs":now
            }),
        )
        .len();
        2 * (directory + largest + overhead) + 512 <= LINE
    }
}

impl Room {
    fn arcade_envelope(&self, game: Option<&Round>, now: u64) -> Value {
        let snapshot = game.map_or_else(
            || json!({"exists":false, "channel":self.name, "phase":"idle", "serverNowMs":now, "beacon":null}),
            |m| m.snapshot(&self.name, now),
        );
        json!({"arcade":snapshot, "rooms": self.arcade.directory(&self.name, now), "serverNowMs":now})
    }

    fn arcade_line(&self, game: &Round, action: &str, now: u64) -> Line {
        let mut event = self.arcade_envelope(Some(game), now);
        let kind = if action == "released" {
            event["arcade"] = game.released(&self.name, now);
            action
        } else if game.phase == Phase::Podium {
            "finished"
        } else {
            action
        };
        event["type"] = json!(kind);
        frame("ARCADE_EVENT", &event)
    }

    fn arcade_event(&mut self, game: &Round, action: &str, now: u64) {
        let line = self.arcade_line(game, action, now);
        self.arcade.listeners.retain(|_, (peer, last)| {
            if last.is_some_and(|seen| seen.elapsed() >= IDLE) {
                return false;
            }
            peer.send(&line, Some(&self.bytes));
            true
        });
    }

    fn expire_arcade(&mut self, now: u64) {
        let due: Vec<_> = self
            .arcade
            .matches
            .iter()
            .filter(|(_, m)| m.due(now))
            .map(|(key, _)| key.clone())
            .collect();
        for key in due {
            let mut game = self
                .arcade
                .matches
                .remove(&key)
                .expect("match under shard lock");
            if game.phase == Phase::Running {
                game.finish_timeout(now);
                self.arcade.matches.insert(key, game.clone());
                self.arcade_event(&game, "finished", now);
            } else {
                self.arcade_event(&game, "released", now);
            }
        }
    }

    pub(super) fn leave_arcade(&mut self, session: &mut Session, disconnected: bool) {
        self.arcade.listeners.remove(&session.peer.id);
        let Some(id) = session.arcade.current.upgrade() else {
            return;
        };
        let Some(mut game) = self.arcade.matches.remove(id.as_str()) else {
            return;
        };
        let reason = if disconnected {
            "disconnected"
        } else {
            "channel_left"
        };
        let now = millis();
        session.arcade.current = Weak::new();
        let previous = game.version;
        game.leave(&session.peer, reason, now);
        if previous == game.version {
            self.arcade.matches.insert((*id).clone(), game);
            return;
        }
        if game.phase != Phase::Idle {
            self.arcade.matches.insert((*id).clone(), game.clone());
        }
        self.arcade_event(&game, "leave", now);
    }

    pub(super) fn handle_arcade(
        &mut self,
        session: &mut Session,
        payload: &Value,
        size: usize,
        rooms: &Rooms,
    ) -> ServiceResult {
        if !session
            .arcade
            .budget
            .take(Duration::from_secs(1), 16, 16384, size)
        {
            return Err(fault("rate_limited"));
        }
        let action = payload["action"].as_str().unwrap_or_default();
        let mut fields = vec!["id", "channel", "action", "matchId"];
        match action {
            "create" | "join" => fields.push("headId"),
            "beacon" => fields.push("beacon"),
            "fall" if payload.get("playerId").is_some() || payload.get("targetId").is_some() => {
                return Err(fault("bad_arcade_target"));
            }
            "snapshot" | "start" | "fall" | "leave" => (),
            _ => return Err(fault("bad_arcade_action")),
        }
        if !only_fields(payload, &fields) {
            return Err(fault("bad_arcade_action"));
        }
        let now = millis();
        self.expire_arcade(now);
        let current = session.arcade.current.upgrade();
        let requested = payload["matchId"].as_str();
        if action == "snapshot" {
            let game = requested
                .or_else(|| current.as_ref().map(|id| id.as_str()))
                .and_then(|id| self.arcade.matches.get(id));
            if requested.is_some() && game.is_none() {
                return Err(fault("stale_arcade"));
            }
            let response = self.arcade_envelope(game, now);
            self.arcade.subscribe(&session.peer);
            return Ok(response);
        }
        let head_id = match payload.get("headId") {
            None => 0,
            Some(value) => value
                .as_u64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or(fault("bad_arcade_head"))?,
        };
        let peer = &session.peer;
        let game = if action == "create" {
            if current.is_some() {
                return Err(fault("already_in_arcade"));
            }
            Round::new(peer, head_id)
        } else {
            let id = requested.ok_or(fault("match_id_required"))?;
            let mut next = self
                .arcade
                .matches
                .get(id)
                .cloned()
                .ok_or(fault("stale_arcade"))?;
            if action == "join" {
                if current.as_ref().is_some_and(|m| m.as_str() != id) {
                    return Err(fault("already_in_arcade"));
                }
                if current.is_none() && next.phase != Phase::Lobby {
                    return Err(fault("arcade_not_lobby"));
                }
                next.join(peer, head_id)?;
            } else {
                if current.as_ref().is_none_or(|m| m.as_str() != id) {
                    return Err(fault("not_arcade_player"));
                }
                match action {
                    "beacon" => next.host_action(peer, Some(&payload["beacon"]), now)?,
                    "start" => next.host_action(peer, None, now)?,
                    "fall" => next.fall(peer, now)?,
                    "leave" => next.leave(peer, "left", now),
                    _ => unreachable!("validated arcade action"),
                }
            }
            next
        };
        // A repeated JOIN or FALL can succeed without changing the round.
        // Preserve the sender's reply and event ordering without sending a
        // second copy of every room and player to all directory listeners.
        let unchanged = self.arcade.matches.get(game.id.as_str())
            .is_some_and(|stored| stored.version == game.version);
        if !unchanged && matches!(action, "create" | "join" | "beacon")
            && !self.arcade.fits(&self.name, &game, now)
        {
            return Err(fault("arcade_too_large"));
        }
        if game.phase == Phase::Idle {
            self.arcade.matches.remove(game.id.as_str());
        } else if !unchanged {
            self.arcade.matches.insert((*game.id).clone(), game.clone());
        }
        if action == "start" {
            self.arcade.run_clock(rooms, folded(&self.name));
        }
        let view = if action == "leave" {
            session.arcade.current = Weak::new();
            None
        } else {
            session.arcade.current = Arc::downgrade(&game.id);
            Some(&game)
        };
        // The author client expects its correlated reply before its own echo.
        session.reply(payload, Ok(self.arcade_envelope(view, now)));
        self.arcade.subscribe(peer);
        if unchanged {
            peer.send(&self.arcade_line(&game, action, now), Some(&self.bytes));
        } else {
            self.arcade_event(&game, action, now);
        }
        Ok(Value::Null)
    }
}
