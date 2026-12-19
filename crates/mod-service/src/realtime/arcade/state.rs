use super::*;
use serde::Serialize;

// Wire settings shared by ArcadeProtocol and the 1.4.3-arcade-avatars relay.
// The clients use the seed to animate blocks. The relay never accepts a board,
// a winner, a score, or a target player supplied by another participant.
const MAX_PLAYERS: usize = 16;
const COUNTDOWN_MS: u64 = 3_000;
const ROUND_MS: u64 = 46_000;
const PODIUM_MS: u64 = 10_000;

#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Phase {
    Lobby,
    Running,
    Podium,
    Idle,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Player {
    id: String,
    nick: String,
    head_id: i32,
    dance_index: u8,
    alive: bool,
    rank: usize,
    reason: &'static str,
}

impl Player {
    fn new(peer: &Peer, head_id: i32) -> Self {
        Self {
            id: peer.id.clone(),
            nick: peer.nick.clone(),
            head_id,
            dance_index: 0,
            alive: true,
            rank: 0,
            reason: "",
        }
    }
}

#[derive(Clone)]
pub(super) struct Round {
    pub id: Arc<String>,
    pub phase: Phase,
    host: String,
    players: Vec<Player>,
    pub(super) version: u64,
    seed: i32,
    start: u64,
    podium_until: u64,
    beacon: Value,
}

impl Round {
    pub fn new(peer: &Peer, head_id: i32) -> Self {
        Self {
            id: Arc::new(new_id()),
            phase: Phase::Lobby,
            host: peer.id.clone(),
            players: vec![Player::new(peer, head_id)],
            version: 1,
            seed: 0,
            start: 0,
            podium_until: 0,
            beacon: Value::Null,
        }
    }

    pub fn directory(&self, channel: &str, now: u64) -> Value {
        let name = self
            .players
            .iter()
            .find(|p| p.id == self.host)
            .map_or("", |p| p.nick.as_str());
        json!({
            "exists": self.phase != Phase::Idle, "channel": channel,
            "matchId": self.id.as_str(), "phase": self.phase,
            "hostId": self.host, "hostName": name, "playerCount": self.players.len(),
            "version": self.version, "serverNowMs": now, "beacon": self.beacon,
        })
    }

    pub fn snapshot(&self, channel: &str, now: u64) -> Value {
        let mut ranking: Vec<_> = self.players.iter().filter(|p| p.rank > 0).collect();
        ranking.sort_unstable_by_key(|p| p.rank);
        json!({
            "exists": self.phase != Phase::Idle, "channel": channel,
            "matchId": self.id.as_str(), "phase": self.phase, "hostId": self.host,
            "seed": self.seed, "startAtMs": self.start, "serverNowMs": now,
            "podiumUntilMs": self.podium_until, "version": self.version, "beacon": self.beacon,
            "boardWidth": 9, "blockCount": 81, "stepMs": 500, "warningMs": 1000,
            "players": self.players, "ranking": ranking,
        })
    }

    pub fn released(&self, channel: &str, now: u64) -> Value {
        json!({"exists": false, "channel": channel, "matchId": self.id.as_str(),
            "phase": "idle", "version": self.version + 1, "serverNowMs": now, "beacon": null})
    }

    pub fn join(&mut self, peer: &Peer, head_id: i32) -> Result<(), Fault> {
        if self.players.iter().any(|p| p.id == peer.id) {
            return Ok(());
        }
        if self.phase != Phase::Lobby {
            return Err(fault("arcade_not_lobby"));
        }
        if self.players.len() >= MAX_PLAYERS {
            return Err(fault("arcade_full"));
        }
        self.players.push(Player::new(peer, head_id));
        self.version += 1;
        Ok(())
    }

    pub fn host_action(
        &mut self,
        peer: &Peer,
        beacon: Option<&Value>,
        now: u64,
    ) -> Result<(), Fault> {
        if self.host != peer.id {
            return Err(fault("not_arcade_host"));
        }
        if self.phase != Phase::Lobby {
            return Err(fault("arcade_not_lobby"));
        }
        if let Some(value) = beacon {
            self.beacon = validate_beacon(value)?;
        } else {
            if self.players.len() < 2 {
                return Err(fault("arcade_need_players"));
            }
            self.beacon = Value::Null;
            self.seed = rand::thread_rng().gen_range(1..i32::MAX);
            self.start = now + COUNTDOWN_MS;
            self.phase = Phase::Running;
        }
        self.version += 1;
        Ok(())
    }

    pub fn fall(&mut self, peer: &Peer, now: u64) -> Result<(), Fault> {
        if self.phase != Phase::Running {
            return Err(fault("arcade_not_running"));
        }
        if now < self.start {
            return Err(fault("arcade_not_started"));
        }
        let index = self
            .players
            .iter()
            .position(|p| p.id == peer.id)
            .ok_or(fault("not_arcade_player"))?;
        if self.players[index].alive {
            self.eliminate(index, "fall", now);
        }
        Ok(())
    }

    pub fn leave(&mut self, peer: &Peer, reason: &'static str, now: u64) {
        let Some(index) = self.players.iter().position(|p| p.id == peer.id) else {
            return;
        };
        if self.phase == Phase::Lobby {
            self.players.remove(index);
            if self.host == peer.id {
                self.beacon = Value::Null;
                if let Some(next) = self.players.first() {
                    self.host.clone_from(&next.id);
                } else {
                    self.phase = Phase::Idle;
                }
            }
            self.version += 1;
        } else if self.phase == Phase::Running && self.players[index].alive {
            self.eliminate(index, reason, now);
        }
    }

    fn eliminate(&mut self, index: usize, reason: &'static str, now: u64) {
        let rank = self.players.iter().filter(|p| p.alive).count();
        let player = &mut self.players[index];
        player.rank = rank;
        player.alive = false;
        player.reason = reason;
        self.version += 1;
        if rank <= 2 {
            self.phase = Phase::Podium;
            self.podium_until = now + PODIUM_MS;
            for p in &mut self.players {
                if p.alive {
                    p.rank = 1;
                }
                if (1..=3).contains(&p.rank) {
                    p.dance_index = rand::thread_rng().gen_range(0..4);
                }
            }
        }
    }

    pub fn due(&self, now: u64) -> bool {
        match self.phase {
            Phase::Running => now >= self.start + ROUND_MS,
            Phase::Podium => now >= self.podium_until,
            _ => false,
        }
    }

    pub fn finish_timeout(&mut self, now: u64) {
        // Ties go to the earlier entrant.
        for i in (0..self.players.len()).rev() {
            if self.phase != Phase::Running {
                break;
            }
            if self.players[i].alive {
                self.eliminate(i, "timeout", now);
            }
        }
    }
}

fn validate_beacon(value: &Value) -> ServiceResult {
    let scene_ok = value["scene"].as_str().is_some_and(|s| {
        !s.is_empty()
            && s.trim() == s
            && s.encode_utf16().count() <= 128
            && !s.chars().any(char::is_control)
    });
    let bounded = |field: &str, max: f64| value[field].as_f64().is_some_and(|v| v.abs() <= max);
    // ownerId identifies an in-game object. Host authority always comes from
    // the relay session and never from any field in this object.
    if !scene_ok
        || !only_fields(value, &["scene", "ownerId", "placed", "x", "y", "z", "yaw"])
        || value["ownerId"].as_i64().is_none_or(|v| v <= 0)
        || !value["placed"].is_boolean()
        || !["x", "y", "z"].iter().all(|key| bounded(key, 1_000_000.0))
        || !bounded("yaw", 360.0)
    {
        return Err(fault("bad_arcade_beacon"));
    }
    Ok(value.clone())
}
