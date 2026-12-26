use super::*;

mod deadline;
mod vote;
use vote::{Ballot, Decision, Voter};
#[cfg(test)]
mod tests;

const DAY_MS: u64 = 86_400_000;
const WATCH_IDLE: Duration = Duration::from_secs(45);

/// The managed clients share one relay socket between several extensions.
/// Only the watch panel polls snapshots (every five seconds). Legacy TCP
/// clients expect the initial push even when they have never sent SCREEN.
#[derive(Default)]
pub(super) struct Viewers(HashMap<String, (Arc<Peer>, Option<Instant>)>);

impl Viewers {
    pub(super) fn join(&mut self, peer: &Arc<Peer>) {
        if peer.binding.is_none() {
            self.0.insert(peer.id.clone(), (peer.clone(), None));
        }
    }

    fn watch(&mut self, peer: &Arc<Peer>) {
        if peer.binding.is_some() {
            let entry = self.0.get_mut(peer.id.as_str());
            let seen = Some(Instant::now());
            if let Some((_, last)) = entry {
                *last = seen;
            } else {
                self.0.insert(peer.id.clone(), (peer.clone(), seen));
            }
        }
    }

    pub(super) fn leave(&mut self, peer: &Peer) {
        self.0.remove(&peer.id);
    }

    fn broadcast(&mut self, line: &Line, budget: &Arc<Semaphore>) {
        let now = Instant::now();
        self.0.retain(|_, (peer, last)| {
            if last.is_some_and(|t| now.duration_since(t) >= WATCH_IDLE) {
                return false;
            }
            peer.send(line, Some(budget));
            true
        });
    }
}

#[derive(Clone)]
struct Player {
    owner: Arc<Peer>,
    screen_id: String,
    ballot: Ballot,
    idle_until: Instant,
    duration_ms: Option<u64>,
    placement: Value,
    bvid: String,
    page: u64,
    live: u64,
    position: u64,
    started: Option<Instant>,
}

impl Player {
    fn position(&self) -> u64 {
        if self.live > 0 {
            return 0;
        }
        let elapsed = self
            .started
            .map_or(0, |start| start.elapsed().as_millis() as u64);
        (self.position + elapsed).min(DAY_MS)
    }
}

#[derive(Default)]
pub(super) struct Screen {
    version: u64,
    player: Option<Player>,
    clock: Option<watch::Sender<Instant>>,
    // Independent of the socket on managed connections. Only a successful
    // viewer vote incurs a cooldown, scoped to this channel, never to chat.
    cooldowns: HashMap<Voter, Instant>,
}

impl Screen {
    fn clear(&mut self) {
        self.player = None;
        self.clock = None;
        self.version += 1;
    }
}

impl Room {
    fn screen_snapshot(&self) -> Value {
        let player = self.screen.player.as_ref();
        let mut snapshot = json!({
            "channel": self.name, "exists": player.is_some(),
            "ownerId": player.map_or("", |state| &state.owner.id), "ownerName": player.map_or("", |state| &state.owner.nick),
            "version": self.screen.version, "serverTimeMs": millis(), "positionMs": player.map_or(0, Player::position),
            "isPlaying": player.is_some_and(|state| state.started.is_some()),
            "liveRoomId": player.map_or(0, |state| state.live), "bvid": player.map_or("", |state| &state.bvid),
            "page": player.map_or(1, |state| state.page), "placement": player.map(|state| &state.placement),
        });
        if let Some(state) = player {
            snapshot["screenId"] = json!(state.screen_id);
            state
                .ballot
                .describe(&mut snapshot, &self.viewers, &state.owner, Instant::now());
        }
        snapshot
    }

    fn push_screen(&mut self) -> Value {
        let snapshot = self.screen_snapshot();
        let line = frame("SCREENMSG", &snapshot);
        // Every string in a screen snapshot is bounded at input.
        debug_assert!(line.len() <= LINE);
        self.viewers.broadcast(&line, &self.bytes);
        snapshot
    }

    fn viewer_reply(&self, mut snapshot: Value, viewer: &Peer) -> ServiceResult {
        snapshot["hasVoted"] = self
            .screen
            .player
            .as_ref()
            .is_some_and(|p| p.ballot.voted(viewer))
            .into();
        Ok(json!({ "screen": snapshot }))
    }

    pub(super) fn clear_screen(&mut self, peer: &Peer) {
        if self
            .screen
            .player
            .as_ref()
            .is_some_and(|state| state.owner.id == peer.id)
        {
            self.screen.clear();
            self.push_screen();
        } else {
            // Viewers::leave already removed this socket.
            self.expire_screen(Instant::now());
        }
    }

    fn vote_release(&mut self, peer: &Peer, payload: &Value, rooms: &Rooms) -> ServiceResult {
        let state = self
            .screen
            .player
            .as_mut()
            .ok_or(Fault("screen_missing", "No screen exists"))?;
        if payload["screenId"].as_str() != Some(state.screen_id.as_str()) {
            return Err(Fault("screen_changed", "This screen has been replaced"));
        }
        let round = payload["voteRound"]
            .as_u64()
            .filter(|v| *v != 0)
            .ok_or(Fault("bad_screen", "Expected a positive vote round"))?;
        let now = Instant::now();
        match state
            .ballot
            .cast(&self.viewers, &state.owner, peer, round, now)?
        {
            Decision::Duplicate => return self.viewer_reply(self.screen_snapshot(), peer),
            Decision::Counted => self.arm_screen(rooms),
            Decision::Release => {
                if let Some(owner) = Voter::of(&state.owner) {
                    self.screen.cooldowns.insert(owner, now + vote::COOLDOWN);
                }
                self.screen.clear();
            }
        }
        let snapshot = self.push_screen();
        self.viewer_reply(snapshot, peer)
    }

    pub(super) fn handle_screen(
        &mut self,
        session: &mut Session,
        payload: &Value,
        size: usize,
        rooms: &Rooms,
    ) -> ServiceResult {
        let peer = &session.peer;
        if peer.binding.as_ref().is_some_and(|b| !b.current()) {
            return Err(Fault("not_in_channel", "Refresh channel membership"));
        }
        let action = payload["action"].as_str().unwrap_or_default();
        let mut fields = vec!["id", "channel", "action"];
        match action {
            "create" => fields.push("placement"),
            "resize" => fields.push("width"),
            "move" => fields.extend(["x", "y", "z"]),
            "setVideo" => fields.extend(["bvid", "page"]),
            "setLive" => fields.push("roomId"),
            "seek" => fields.push("positionMs"),
            "voteRelease" => fields.extend(["screenId", "voteRound"]),
            "finish" => fields.extend(["screenId", "version"]),
            "snapshot" => fields.extend(["screenId", "version", "durationMs"]),
            "remove" | "play" | "pause" => (),
            _ => return Err(Fault("bad_screen", "Unknown screen action")),
        }
        if !only_fields(payload, &fields) {
            return Err(Fault(
                "bad_screen",
                "Unknown action/field; URLs and media payloads are forbidden",
            ));
        }
        if !session.screen.take(Duration::from_secs(1), 16, 16384, size) {
            return Err(Fault("rate_limited", "Too many control messages"));
        }
        let now = Instant::now();
        self.expire_screen(now);
        if action == "snapshot" {
            self.viewers.watch(peer);
            let version = self.screen.version;
            if self
                .screen
                .player
                .as_mut()
                .is_some_and(|p| p.observe(peer, payload, version))
            {
                self.arm_screen(rooms);
            }
            return self.viewer_reply(self.screen_snapshot(), peer);
        }
        if action == "voteRelease" {
            return self.vote_release(peer, payload, rooms);
        }
        let mut next = self.screen.player.clone();
        if action == "create" {
            if next.is_some() {
                return Err(Fault("screen_exists", "A screen already exists"));
            }
            self.screen.cooldowns.retain(|_, until| *until > now);
            if Voter::of(peer).is_some_and(|id| self.screen.cooldowns.contains_key(&id)) {
                return Err(Fault(
                    "screen_cooldown",
                    "Wait before creating another screen here",
                ));
            }
            let placement = &payload["placement"];
            if !only_fields(placement, &["x", "y", "z", "yaw", "width"])
                || !["x", "y", "z"]
                    .iter()
                    .all(|field| number(&placement[*field], -100_000.0, 100_000.0))
                || !number(&placement["yaw"], -360.0, 360.0)
                || !number(&placement["width"], 0.1, 100.0)
            {
                return Err(Fault(
                    "bad_screen",
                    "Invalid placement: XYZ ±100000, yaw ±360, width 0.1..100",
                ));
            }
            next = Some(Player {
                owner: peer.clone(),
                screen_id: new_id(),
                ballot: Ballot::new(),
                idle_until: now + deadline::EMPTY,
                duration_ms: None,
                placement: placement.clone(),
                bvid: String::new(),
                page: 1,
                live: 0,
                position: 0,
                started: None,
            });
        } else {
            let state = next
                .as_mut()
                .ok_or(Fault("screen_missing", "No screen exists"))?;
            if state.owner.id != peer.id {
                return Err(Fault(
                    "not_screen_owner",
                    "Only the creating connection controls this screen",
                ));
            }
            match action {
                "remove" => next = None,
                "finish" => {
                    if payload["screenId"].as_str() != Some(state.screen_id.as_str())
                        || payload["version"].as_u64() != Some(self.screen.version)
                    {
                        return Err(Fault("screen_changed", "Playback has changed"));
                    }
                    if state.live != 0 || state.bvid.is_empty() || state.started.is_none() {
                        return Err(Fault("bad_screen", "Only playing videos can finish"));
                    }
                    next = None;
                }
                "move" => {
                    if !move_screen(&mut state.placement, payload)? {
                        // A repeated tap acknowledgement must not generate room traffic.
                        return Ok(json!({ "screen": self.screen_snapshot() }));
                    }
                }
                "resize" => {
                    if !number(&payload["width"], 0.1, 100.0) {
                        return Err(Fault(
                            "bad_screen",
                            "Width must be a finite number 0.1..100 world units",
                        ));
                    }
                    state.placement["width"] = payload["width"].clone();
                }
                "setVideo" => {
                    let bvid = payload["bvid"].as_str().unwrap_or_default();
                    let page = payload["page"].as_u64().unwrap_or(0);
                    if !matches!(bvid.strip_prefix("BV"), Some(rest) if rest.len() == 10 && rest.bytes().all(|b| b.is_ascii_alphanumeric()))
                        || !(1..=1000).contains(&page)
                    {
                        return Err(Fault(
                            "bad_screen",
                            "Expected BVID (BV + 10 alphanumerics), page 1..1000",
                        ));
                    }
                    if state.bvid != bvid || state.page != page {
                        state.ballot.reset();
                    }
                    state.idle_until = now + deadline::PAUSED;
                    state.duration_ms = None;
                    state.bvid = bvid.into();
                    state.page = page;
                    state.live = 0;
                    state.position = 0;
                    state.started = None;
                }
                "setLive" => {
                    let live = payload["roomId"]
                        .as_u64()
                        .filter(|id| (1..=999_999_999_999).contains(id))
                        .ok_or(Fault(
                            "bad_screen",
                            "Room ID must be an integer 1..999999999999",
                        ))?;
                    if state.live != live {
                        state.ballot.reset();
                    }
                    state.duration_ms = None;
                    state.bvid.clear();
                    state.page = 1;
                    state.live = live;
                    state.position = 0;
                    state.started = Some(now);
                }
                "seek" => {
                    if state.live != 0 {
                        return Err(Fault("screen_live_seek", "Live streams cannot seek"));
                    }
                    if state.bvid.is_empty() {
                        return Err(Fault("screen_no_video", "Set a video or live room first"));
                    }
                    state.position = payload["positionMs"]
                        .as_u64()
                        .filter(|pos| *pos <= DAY_MS)
                        .ok_or(Fault(
                            "bad_screen",
                            "Position must be integer milliseconds 0..86400000",
                        ))?;
                    state.started = state.started.map(|_| now);
                }
                "play" => {
                    if state.live == 0 && state.bvid.is_empty() {
                        return Err(Fault("screen_no_video", "Set a video or live room first"));
                    }
                    state.started.get_or_insert(now);
                }
                "pause" => {
                    if state.started.is_some() {
                        state.position = state.position();
                        state.started = None;
                        state.idle_until = now + deadline::PAUSED;
                    }
                }
                _ => unreachable!("screen actions validated"),
            }
        }
        self.screen.player = next;
        self.screen.version += 1;
        self.viewers.watch(peer);
        self.arm_screen(rooms);
        Ok(json!({ "screen": self.push_screen() }))
    }
}

/// Clients compute local right/up from yaw. Accept only a short translation
/// and retain all media state (including the monotonic playback clock).
fn move_screen(placement: &mut Value, request: &Value) -> Result<bool, Fault> {
    let mut distance2 = 0.0;
    for axis in ["x", "y", "z"] {
        let Some(value) = request[axis]
            .as_f64()
            .filter(|n| (-100_000.0..=100_000.0).contains(n))
        else {
            return Err(Fault("bad_screen", "Expected bounded XYZ coordinates"));
        };
        let old = placement[axis]
            .as_f64()
            .ok_or(Fault("bad_screen", "Missing previous position"))?;
        distance2 += (value - old).powi(2);
    }
    if distance2 > 1.0 {
        return Err(Fault(
            "bad_screen",
            "Move at most one world unit per adjustment",
        ));
    }
    if distance2 == 0.0 {
        return Ok(false);
    }
    for axis in ["x", "y", "z"] {
        placement[axis] = request[axis].clone();
    }
    Ok(true)
}

#[cfg(test)]
#[test]
fn move_screen_keeps_rotation_size_and_rejects_partial_or_large_offsets() {
    let mut position = json!({"x": 0.0, "y": 2.0, "z": 3.0, "yaw": 90.0, "width": 5.0});
    let delta = json!({"x": 0.0, "y": 2.1, "z": 2.9});
    assert!(move_screen(&mut position, &delta).unwrap());
    let after = json!({"x": 0.0, "y": 2.1, "z": 2.9, "yaw": 90.0, "width": 5.0});
    assert_eq!(position, after);
    assert!(!move_screen(&mut position, &delta).unwrap());
    for invalid in [
        json!({"x": 0, "y": 2}),
        json!({"x": 1, "y": 3, "z": 3}),
        json!({"x": "0", "y": 2, "z": 3}),
        json!({"x": 0, "y": 2, "z": 100001}),
    ] {
        assert!(move_screen(&mut position, &invalid).is_err());
        assert_eq!(position, after);
    }
}

fn number(value: &Value, min: f64, max: f64) -> bool {
    value
        .as_f64()
        .is_some_and(|number| (min..=max).contains(&number))
}
