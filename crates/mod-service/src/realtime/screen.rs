use super::*;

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

#[derive(Clone, Default)]
pub(super) struct Screen {
    version: u64,
    player: Option<Player>,
}

impl Screen {
    fn snapshot(&self, channel: &str) -> Value {
        let player = self.player.as_ref();
        json!({
            "channel": channel, "exists": player.is_some(),
            "ownerId": player.map_or("", |state| &state.owner.id), "ownerName": player.map_or("", |state| &state.owner.nick),
            "version": self.version, "serverTimeMs": millis(), "positionMs": player.map_or(0, Player::position),
            "isPlaying": player.is_some_and(|state| state.started.is_some()),
            "liveRoomId": player.map_or(0, |state| state.live), "bvid": player.map_or("", |state| &state.bvid),
            "page": player.map_or(1, |state| state.page), "placement": player.map(|state| &state.placement),
        })
    }
}

impl Room {
    pub(super) fn clear_screen(&mut self, peer: &Peer) {
        if self
            .screen
            .player
            .as_ref()
            .is_some_and(|state| state.owner.id == peer.id)
        {
            self.screen.player = None;
            self.screen.version += 1;
            let line = frame("SCREENMSG", &self.screen.snapshot(&self.name));
            self.viewers.broadcast(&line, &self.bytes);
        }
    }

    pub(super) fn handle_screen(
        &mut self,
        session: &mut Session,
        payload: &Value,
        size: usize,
    ) -> ServiceResult {
        let action = payload["action"].as_str().unwrap_or_default();
        let mut fields = vec!["id", "channel", "action"];
        match action {
            "create" => fields.push("placement"),
            "resize" => fields.push("width"),
            "move" => fields.extend(["x", "y", "z"]),
            "setVideo" => fields.extend(["bvid", "page"]),
            "setLive" => fields.push("roomId"),
            "seek" => fields.push("positionMs"),
            "remove" | "snapshot" | "play" | "pause" => (),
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
        if action == "snapshot" {
            self.viewers.watch(&session.peer);
            return Ok(json!({ "screen": self.screen.snapshot(&self.name) }));
        }
        let mut next = self.screen.clone();
        if action == "create" {
            if next.player.is_some() {
                return Err(Fault("screen_exists", "A screen already exists"));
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
            next.player = Some(Player {
                owner: session.peer.clone(),
                placement: placement.clone(),
                bvid: String::new(),
                page: 1,
                live: 0,
                position: 0,
                started: None,
            });
        } else {
            let state = next
                .player
                .as_mut()
                .ok_or(Fault("screen_missing", "No screen exists"))?;
            if state.owner.id != session.peer.id {
                return Err(Fault(
                    "not_screen_owner",
                    "Only the creating connection controls this screen",
                ));
            }
            match action {
                "remove" => next.player = None,
                "move" => {
                    if !move_screen(&mut state.placement, payload)? {
                        // A repeated tap acknowledgement must not generate room traffic.
                        return Ok(json!({ "screen": self.screen.snapshot(&self.name) }));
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
                    state.bvid.clear();
                    state.page = 1;
                    state.live = live;
                    state.position = 0;
                    state.started = Some(Instant::now());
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
                    state.started = state.started.map(|_| Instant::now());
                }
                "play" => {
                    if state.live == 0 && state.bvid.is_empty() {
                        return Err(Fault("screen_no_video", "Set a video or live room first"));
                    }
                    state.started.get_or_insert_with(Instant::now);
                }
                "pause" => {
                    state.position = state.position();
                    state.started = None;
                }
                _ => unreachable!("screen actions validated"),
            }
        }
        next.version += 1;
        let snapshot = next.snapshot(&self.name);
        let line = frame("SCREENMSG", &snapshot);
        if line.len() > LINE {
            return Err(Fault(
                "screen_too_large",
                "Screen response exceeds configured line limit",
            ));
        }
        self.screen = next;
        self.viewers.watch(&session.peer);
        self.viewers.broadcast(&line, &self.bytes);
        Ok(json!({ "screen": snapshot }))
    }
}

/// Clients compute local right/up from yaw. Accept only a short translation
/// and retain all media state (including the monotonic playback clock).
fn move_screen(placement: &mut Value, request: &Value) -> Result<bool, Fault> {
    let mut distance2 = 0.0;
    for axis in ["x", "y", "z"] {
        let Some(value) = request[axis].as_f64().filter(|n| (-100_000.0..=100_000.0).contains(n)) else {
            return Err(Fault("bad_screen", "Expected bounded XYZ coordinates"));
        };
        let old = placement[axis].as_f64().ok_or(Fault("bad_screen", "Missing previous position"))?;
        distance2 += (value - old).powi(2);
    }
    if distance2 > 1.0 {
        return Err(Fault("bad_screen", "Move at most one world unit per adjustment"));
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
