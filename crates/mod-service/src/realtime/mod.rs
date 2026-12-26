use crate::player_ws::RelayBinding;
use anyhow::Result;
use rand::Rng;
use serde_json::{json, Value};
use std::{
    collections::{hash_map::RandomState, BTreeMap, BTreeSet, HashMap},
    hash::BuildHasher,
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpStream,
    sync::{mpsc, watch, OwnedSemaphorePermit, Semaphore},
    time::{interval_at, timeout, Instant as TokioInstant},
};

mod arcade;
mod game;
mod ride;
mod screen;
mod speech;

const LINE: usize = 256 * 1024;
const TEXT: usize = 50_000;
const QUEUE_BYTES: usize = 1024 * 1024;
const ROOM_BYTES: usize = 32 * 1024 * 1024;
const PROCESS_BYTES: usize = 128 * 1024 * 1024;
const HEARTBEAT: Duration = Duration::from_secs(15);
const IDLE: Duration = Duration::from_secs(45);
const HANDSHAKE: Duration = Duration::from_secs(10);
const MAX_CHANNELS: usize = 32;

type Line = Arc<[u8]>;
type ServiceResult = std::result::Result<Value, Fault>;

fn home_frame(text: &str) -> bool {
    ["LH1:", "LH2:", "LHM1:", "LHMH1:"]
        .iter()
        .any(|prefix| text.starts_with(prefix))
}

#[derive(Debug)]
struct Fault(&'static str, &'static str);

struct Queued {
    line: Line,
    _peer: OwnedSemaphorePermit,
    _process: OwnedSemaphorePermit,
    _room: Option<OwnedSemaphorePermit>,
}

struct Peer {
    id: String,
    nick: String,
    binding: Option<RelayBinding>,
    tx: mpsc::Sender<Queued>,
    congested: watch::Sender<bool>,
    bytes: Arc<Semaphore>,
    process: Arc<Semaphore>,
}

impl Peer {
    fn physical(&self) -> Option<String> {
        self.binding.as_ref().map(|b| b.channel().to_string())
    }

    fn send(&self, line: &Line, room: Option<&Arc<Semaphore>>) -> bool {
        if *self.congested.borrow() || line.len() > LINE {
            return false;
        }
        let count = u32::try_from(line.len()).expect("line capped");
        let send = || {
            let peer = self.bytes.clone().try_acquire_many_owned(count).ok()?;
            let process = self.process.clone().try_acquire_many_owned(count).ok()?;
            let room = match room {
                Some(bytes) => Some(bytes.clone().try_acquire_many_owned(count).ok()?),
                None => None,
            };
            self.tx
                .try_send(Queued {
                    line: line.clone(),
                    _peer: peer,
                    _process: process,
                    _room: room,
                })
                .ok()
        };
        if send().is_some() {
            return true;
        }
        let _ = self.congested.send(true);
        false
    }
}

struct Room {
    name: String,
    members: BTreeMap<String, Arc<Peer>>,
    games: HashMap<String, game::Game>,
    game_members: HashMap<String, String>,
    arcade: arcade::Hall,
    screen: screen::Screen,
    viewers: screen::Viewers,
    rides: ride::Rides,
    home_subscribers: BTreeSet<String>,
    bytes: Arc<Semaphore>,
}

impl Room {
    fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            members: BTreeMap::new(),
            games: HashMap::new(),
            game_members: HashMap::new(),
            arcade: arcade::Hall::default(),
            screen: screen::Screen::default(),
            viewers: screen::Viewers::default(),
            rides: ride::Rides::default(),
            home_subscribers: BTreeSet::new(),
            bytes: Arc::new(Semaphore::new(ROOM_BYTES)),
        }
    }

    fn cast(&self, frame: &Line, except: Option<&str>) -> usize {
        self.members
            .values()
            .filter(|p| except != Some(p.id.as_str()) && p.send(frame, Some(&self.bytes)))
            .count()
    }

    fn message(&mut self, sender: &Peer, text: &str) -> ServiceResult {
        // The author uses MSG for both chat and LocalHome. Consent belongs
        // to this channel membership and ends at OFF, LEAVE or disconnect.
        // The shard lock covers membership, selection and queue insertion.
        match text {
            "LHP1:on" => {
                self.home_subscribers.insert(sender.id.clone());
                return Ok(json!({"channel":self.name, "delivered":0}));
            }
            "LHP1:off" => {
                self.home_subscribers.remove(&sender.id);
                return Ok(json!({"channel":self.name, "delivered":0}));
            }
            _ => {}
        }
        let home = home_frame(text);
        if home && !self.home_subscribers.contains(&sender.id) {
            return Err(Fault("home_not_subscribed", "Send LHP1:on in this channel first"));
        }
        let line = checked_frame(
            "MSG",
            &json!({ "channel": self.name, "from": sender.nick, "text": text, "ts": timestamp() }),
        )?;
        let delivered = if home {
            self.home_subscribers
                .iter()
                .filter(|id| **id != sender.id)
                .filter_map(|id| self.members.get(id))
                .filter(|peer| peer.send(&line, Some(&self.bytes)))
                .count()
        } else {
            self.cast(&line, Some(&sender.id))
        };
        Ok(json!({ "channel": self.name, "delivered": delivered }))
    }

    fn event(&self, kind: &str, peer: &Peer, reason: Option<&str>) {
        let mut event = json!({
            "type": kind, "channel": self.name, "nick": peer.nick, "ts": timestamp(),
        });
        if let Some(reason) = reason {
            event["reason"] = json!(reason);
        }
        self.cast(&frame("EVENT", &event), Some(&peer.id));
    }

    fn member_list(&self, budget: usize) -> (Vec<&str>, bool) {
        let mut names: Vec<_> = self
            .members
            .values()
            .map(|peer| peer.nick.as_str())
            .collect();
        names.sort_unstable_by_key(|name| folded(name));
        fit(names, budget)
    }
}

struct Budget {
    start: Instant,
    count: usize,
    bytes: usize,
}

impl Budget {
    // LocalHome sends a snapshot as an ordered batch, one acknowledged MSG
    // per item. The author permits 286 mechanism chunks, more than fit in
    // one 256-message interval. Backpressure just this stream, in order.
    async fn accept_home(&mut self, bytes: usize) {
        let interval = Duration::from_secs(1);
        while !self.take(interval, 256, 2 * 1024 * 1024, bytes) {
            tokio::time::sleep(interval.saturating_sub(self.start.elapsed())).await;
        }
    }

    fn new() -> Self {
        Self {
            start: Instant::now(),
            count: 0,
            bytes: 0,
        }
    }

    fn take(
        &mut self,
        interval: Duration,
        max_count: usize,
        max_bytes: usize,
        bytes: usize,
    ) -> bool {
        if self.start.elapsed() >= interval {
            self.start = Instant::now();
            self.count = 0;
            self.bytes = 0;
        }
        if self.count >= max_count || self.bytes + bytes > max_bytes {
            return false;
        }
        self.count += 1;
        self.bytes += bytes;
        true
    }
}

struct Session {
    peer: Arc<Peer>,
    channels: BTreeSet<String>,
    game_channel: Option<String>,
    arcade: arcade::Seat,
    game: Budget,
    screen: Budget,
    ride: Budget,
    emoji: Budget,
    emoji_private: Budget,
    ingress: Budget,
}

// Also remove memberships and release nicknames when the WebSocket binding
// is revoked or the listener's drain deadline cancels this future.
struct Registration<'a>(&'a Server, Session, &'static str);

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        self.0.cleanup(&mut self.1, self.2);
    }
}

type Rooms = Arc<Mutex<HashMap<String, Room>>>;

pub struct Server {
    default: String,
    nicks: Mutex<HashMap<String, Arc<Peer>>>,
    rooms: [Rooms; 64],
    hash: RandomState,
    bytes: Arc<Semaphore>,
}

impl Server {
    pub fn new(default: &str) -> Result<Self> {
        let default = if default.is_empty() {
            String::new()
        } else {
            channel(Some(default))
                .map_err(|f| anyhow::anyhow!("default channel: {}", f.1))?
                .to_owned()
        };
        Ok(Self {
            default,
            nicks: Mutex::default(),
            rooms: std::array::from_fn(|_| Rooms::default()),
            hash: RandomState::new(),
            bytes: Arc::new(Semaphore::new(PROCESS_BYTES)),
        })
    }

    fn shard(&self, key: &str) -> &Rooms {
        let hash = self.hash.hash_one(key);
        &self.rooms[hash as usize % self.rooms.len()]
    }

    pub async fn session(&self, socket: TcpStream, stop: watch::Receiver<bool>) -> Result<()> {
        socket.set_nodelay(true)?;
        self.stream(socket, None, stop).await
    }

    pub(crate) async fn stream(
        &self,
        socket: impl AsyncRead + AsyncWrite + Unpin,
        binding: Option<RelayBinding>,
        mut stop: watch::Receiver<bool>,
    ) -> Result<()> {
        let (read, mut write) = tokio::io::split(socket);
        let mut reader = BufReader::new(read);
        let (tx, mut rx) = mpsc::channel::<Queued>(64);
        let (congested, mut slow) = watch::channel(false);
        let peer = Arc::new(Peer {
            id: new_id(),
            nick: String::new(),
            binding,
            tx,
            congested,
            bytes: Arc::new(Semaphore::new(QUEUE_BYTES)),
            process: self.bytes.clone(),
        });
        let writer = async move {
            while let Some(packet) = rx.recv().await {
                timeout(Duration::from_secs(5), write.write_all(&packet.line)).await??;
            }
            Ok::<(), anyhow::Error>(())
        };
        let mut registration = Registration(
            self,
            Session {
                peer,
                channels: BTreeSet::new(),
                game_channel: None,
                arcade: arcade::Seat::new(),
                game: Budget::new(),
                screen: Budget::new(),
                ride: Budget::new(),
                emoji: Budget::new(),
                emoji_private: Budget::new(),
                ingress: Budget::new(),
            },
            "disconnected",
        );
        let connection = &mut registration.1;
        connection.peer.send(
            &frame(
                "WELCOME",
                &json!({
                    "server": "dsh-chat", "version": "1.0", "heartbeat": HEARTBEAT.as_secs(),
                    "timeout": IDLE.as_secs(), "handshakeTimeout": HANDSHAKE.as_secs(),
                    "defaultChannel": connection.peer.physical().as_ref().unwrap_or(&self.default),
                    "maxLine": LINE, "maxText": TEXT,
                }),
            ),
            None,
        );
        tokio::pin!(writer);
        let mut heartbeat = interval_at(TokioInstant::now() + HEARTBEAT, HEARTBEAT);
        let handshake_end = TokioInstant::now() + HANDSHAKE;
        let mut last_seen = Instant::now();
        let mut input = Vec::new();
        let mut home = Budget::new();
        let reason = loop {
            tokio::select! {
                _ = &mut writer => return Ok(()),
                _ = slow.changed() => break "slow_client",
                _ = stop.changed() => {
                    connection.bye("server_shutdown");
                    break "server_shutdown";
                }
                _ = tokio::time::sleep_until(handshake_end), if connection.peer.nick.is_empty() => {
                    connection.bye("handshake_timeout");
                    break "handshake_timeout";
                }
                _ = heartbeat.tick() => {
                    if last_seen.elapsed() >= IDLE {
                        connection.bye("timeout");
                        break "timeout";
                    }
                    connection.peer.send(&frame("PING", &Value::Null), None);
                }
                result = read_line(&mut reader, &mut input) => {
                    match result {
                        Ok(false) => break "disconnected",
                        Ok(true) => {
                            last_seen = Instant::now();
                            let parsed = parse(&input);
                            let is_home = matches!(&parsed, Ok(Some((command, body)))
                                if command == "MSG" && body["text"].as_str().is_some_and(home_frame));
                            if is_home {
                                // No shard lock is held here. Keep serving the socket's
                                // write side and cancellation while a large batch waits.
                                tokio::select! {
                                    _ = &mut writer => return Ok(()),
                                    _ = slow.changed() => break "slow_client",
                                    _ = stop.changed() => break "server_shutdown",
                                    _ = home.accept_home(input.len()) => {}
                                }
                            } else if !connection.ingress.take(Duration::from_secs(1), 256, 2 * 1024 * 1024, input.len()) {
                                connection.bye("rate_limited");
                                break "rate_limited";
                            }
                            match parsed {
                                Ok(Some((command, payload))) => {
                                    if command == "QUIT" {
                                        connection.bye(payload["reason"].as_str().unwrap_or("bye"));
                                        break "quit";
                                    }
                                    // Keep draining the bounded peer queue while speech
                                    // awaits game authorization. Do not reorder reads.
                                    let output = tokio::select! {
                                        _ = &mut writer => return Ok(()),
                                        _ = slow.changed() => break "slow_client",
                                        _ = stop.changed() => break "server_shutdown",
                                        output = self.dispatch(connection, &command, &payload, input.len()) => output,
                                    };
                                    if let Some(output) = output {
                                        connection.reply(&payload, output);
                                    }
                                }
                                Ok(None) => (),
                                Err(error) => connection.reply(&Value::Null, Err(error)),
                            }
                            input.clear();
                        }
                        Err(ref e) if e.kind() == io::ErrorKind::InvalidData => {
                            connection.reply(&Value::Null, Err(Fault("line_too_long", "Input line exceeds 262144 bytes")));
                            break "line_too_long";
                        }
                        Err(_) => break "read_failed",
                    }
                }
            }
        };
        registration.2 = reason;
        drop(registration);
        let _ = timeout(Duration::from_millis(300), &mut writer).await;
        Ok(())
    }

    async fn dispatch(
        &self,
        session: &mut Session,
        command: &str,
        payload: &Value,
        size: usize,
    ) -> Option<ServiceResult> {
        match command {
            "PING" => {
                let reply = payload["id"]
                    .as_i64()
                    .map_or(Value::Null, |id| json!({ "id": id }));
                session.peer.send(&frame("PONG", &reply), None);
                return None;
            }
            "PONG" => return None,
            "HELLO" => return Some(self.hello(session, payload)),
            _ => (),
        }
        let registered = matches!(command, "SCREEN" | "EMOJI" | "EMOJIPRIVATE" | "RIDE");
        if !registered
            && !matches!(
                command,
                "JOIN"
                    | "LEAVE"
                    | "LIST"
                    | "MSG"
                    | "BOARD"
                    | "ARCADE"
                    | "GAME_CREATE"
                    | "GAME_JOIN"
                    | "GAME_LEAVE"
                    | "GAME_SEND"
            )
        {
            return Some(Err(Fault("unknown_command", "Unknown command")));
        }
        if session.peer.nick.is_empty() {
            return Some(Err(Fault(
                if registered {
                    "not_registered"
                } else {
                    "not_handshaken"
                },
                "Send HELLO first",
            )));
        }
        Some(match command {
            "JOIN" => {
                channel(payload["channel"].as_str()).and_then(|name| self.join(session, name, true))
            }
            "LEAVE" => channel(payload["channel"].as_str()).and_then(|name| {
                self.leave(session, &folded(name), None, Some(payload))?;
                Ok(Value::Null)
            }),
            "LIST" => Ok(self.list(session)),
            "EMOJIPRIVATE" => self.private_emoji(session, payload).await,
            "GAME_CREATE" | "GAME_JOIN" | "GAME_LEAVE" | "GAME_SEND" => {
                self.game(session, command, payload)
            }
            _ => self.channel_command(session, command, payload, size).await,
        })
        .filter(|reply| !matches!(reply, Ok(Value::Null)))
    }

    fn hello(&self, session: &mut Session, payload: &Value) -> ServiceResult {
        if !session.peer.nick.is_empty() {
            return Err(Fault("already_handshaken", "HELLO already completed"));
        }
        let nick = nickname(payload["nick"].as_str())?;
        let key = folded(nick);
        if session.peer.binding.is_some()
            && (matches!(
                key.as_str(),
                "SYSTEM" | "SERVER" | "GM" | "ADMIN" | "系统" | "管理员" | "官方"
            ) || nick.contains(['<', '>', '[', ']']))
        {
            return Err(Fault(
                "bad_nick",
                "Use a player nickname, not a system label",
            ));
        }
        {
            let mut nicks = self.nicks.lock().unwrap();
            if nicks.contains_key(&key) {
                return Err(Fault("nick_in_use", "Nickname is already registered"));
            }
            Arc::get_mut(&mut session.peer)
                .expect("new peer has no room or nickname index")
                .nick = nick.into();
            nicks.insert(key, session.peer.clone());
        }
        let default = session
            .peer
            .physical()
            .unwrap_or_else(|| self.default.clone());
        if !default.is_empty() {
            self.join(session, &default, false)?;
        }
        Ok(json!({
            "sessionId": session.peer.id, "nick": nick, "server": "dsh-chat",
            "version": "1.0", "channels": session.channels.iter().map(|key| {
                self.shard(key).lock().unwrap().get(key).map(|room| room.name.clone()).unwrap_or_default()
            }).collect::<Vec<_>>(),
        }))
    }

    fn join(&self, session: &mut Session, name: &str, event: bool) -> ServiceResult {
        if session
            .peer
            .physical()
            .as_deref()
            .is_some_and(|bound| bound != name)
        {
            return Err(Fault(
                "not_in_channel",
                "Only the bound game channel is available",
            ));
        }
        let key = folded(name);
        let already = session.channels.contains(&key);
        if !already && session.channels.len() >= MAX_CHANNELS {
            return Err(Fault("channel_limit", "Maximum joined channels reached"));
        }
        let mut shard = self.shard(&key).lock().unwrap();
        let room = shard.entry(key.clone()).or_insert_with(|| Room::new(name));
        if !already {
            session.channels.insert(key);
            room.viewers.join(&session.peer);
            room.arcade.join_channel(&session.peer);
            room.members
                .insert(session.peer.id.clone(), session.peer.clone());
            if event {
                room.event("join", &session.peer, None);
            }
        }
        if !event {
            return Ok(Value::Null);
        }
        let (members, cut) = room.member_list(LINE - 4096);
        let mut reply =
            json!({ "channel": room.name, "members": members, "membersTruncated": cut });
        if already {
            reply["alreadyMember"] = json!(true);
        }
        Ok(reply)
    }

    fn leave(
        &self,
        session: &mut Session,
        key: &str,
        reason: Option<&str>,
        request: Option<&Value>,
    ) -> ServiceResult {
        let mut shard = self.shard(key).lock().unwrap();
        let room = shard
            .get_mut(key)
            .filter(|room| room.members.contains_key(&session.peer.id))
            .ok_or(Fault("not_in_channel", "Not a member of this channel"))?;
        if session.game_channel.as_deref() == Some(key) {
            room.remove_game_peer(&session.peer, reason.unwrap_or("channel_left"));
            session.game_channel = None;
        }
        room.leave_arcade(session, reason.is_some());
        room.viewers.leave(&session.peer);
        room.leave_ride(&session.peer);
        room.home_subscribers.remove(&session.peer.id);
        room.clear_screen(&session.peer);
        room.members.remove(&session.peer.id);
        session.channels.remove(key);
        if let Some(request) = request {
            let (members, cut) = room.member_list(LINE - 4096);
            session.reply(
                request,
                Ok(json!({ "channel": room.name, "members": members, "membersTruncated": cut })),
            );
        }
        room.event("leave", &session.peer, reason);
        if room.members.is_empty() {
            shard.remove(key);
        }
        Ok(Value::Null)
    }

    fn cleanup(&self, session: &mut Session, reason: &str) {
        while let Some(key) = session.channels.first().cloned() {
            if self.leave(session, &key, Some(reason), None).is_err() {
                session.channels.remove(&key);
            }
        }
        if !session.peer.nick.is_empty() {
            self.nicks
                .lock()
                .unwrap()
                .remove(&folded(&session.peer.nick));
        }
    }

    fn list(&self, session: &Session) -> Value {
        let mut channels = Vec::new();
        let mut truncated = false;
        let mut members_truncated = false;
        let mut budget = LINE - 12 * 1024;
        let mut joined = Vec::new();
        for key in &session.channels {
            if let Some(room) = self.shard(key).lock().unwrap().get(key) {
                joined.push(room.name.clone());
            }
        }
        let restricted = session.peer.binding.is_some();
        let mut online = if restricted {
            0
        } else {
            self.nicks.lock().unwrap().len()
        };
        for shard in &self.rooms {
            let shard = shard.lock().unwrap();
            for room in shard.values() {
                if restricted {
                    if !room.members.contains_key(&session.peer.id) {
                        continue;
                    }
                    online = room.members.len();
                }
                if budget < 1024 {
                    truncated = true;
                    break;
                }
                let (members, cut) = room.member_list(budget / 2);
                let entry = json!({ "name": room.name, "count": room.members.len(), "members": members, "membersTruncated": cut });
                let cost = entry.to_string().len() + 1;
                if cost > budget {
                    truncated = true;
                    break;
                }
                channels.push(entry);
                members_truncated |= cut;
                budget -= cost;
            }
            if truncated {
                break;
            }
        }
        channels.sort_unstable_by_key(|entry| folded(entry["name"].as_str().unwrap_or_default()));
        json!({ "channels": channels, "online": online, "joined": joined, "truncated": truncated, "membersTruncated": members_truncated })
    }

    async fn channel_command(
        &self,
        session: &mut Session,
        command: &str,
        payload: &Value,
        size: usize,
    ) -> ServiceResult {
        let name = channel(payload["channel"].as_str())?;
        if command == "BOARD" && session.channels.len() != 1 {
            return Err(Fault(
                "single_channel_required",
                "Board commands require exactly one joined channel",
            ));
        }
        let key = folded(name);
        const OUTSIDE: Fault = Fault("not_in_channel", "Join the channel first");
        if !session.channels.contains(&key) {
            return Err(OUTSIDE);
        }
        let post = match command {
            "EMOJI" => Some(Post::emoji(session, payload)?),
            "MSG" => Some(Post::Message(text(payload)?)),
            _ => None,
        };
        // Never await IPC while holding the room shard. A denial (including
        // an old game without this check) must not trigger legacy MSG fallback.
        const REFUSED: Fault = Fault("chat_rejected", "Cannot send this message now");
        if let (Some(post), Some(binding)) = (&post, &session.peer.binding) {
            if let Some(hash) = post.fingerprint() {
                if !binding.permits_speech(hash).await {
                    return Err(REFUSED);
                }
            }
        }
        let rooms = self.shard(&key);
        let mut shard = rooms.lock().unwrap();
        let room = shard
            .get_mut(&key)
            .filter(|room| room.members.contains_key(&session.peer.id))
            .ok_or(OUTSIDE)?;
        if let Some(post) = post {
            if session.peer.binding.as_ref().is_some_and(|b| !b.current()) {
                return Err(REFUSED);
            }
            return post.publish(room, &session.peer);
        }
        match command {
            "ARCADE" => room.handle_arcade(session, payload, size, rooms),
            "SCREEN" => room.handle_screen(session, payload, size, rooms),
            "RIDE" => room.handle_ride(session, payload, size),
            "BOARD" => {
                let text = text(payload)?;
                if text.len() > 24_000 {
                    return Err(Fault(
                        "board_msg_too_large",
                        "Board text exceeds 24000 UTF-8 bytes",
                    ));
                }
                let line = checked_frame(
                    "BOARDMSG",
                    &json!({ "channel": room.name, "fromId": session.peer.id, "from": session.peer.nick, "text": text }),
                )?;
                if !session
                    .game
                    .take(Duration::from_secs(1), 128, 1024 * 1024, text.len())
                {
                    return Err(Fault(
                        "board_rate_limited",
                        "Game transport budget exceeded",
                    ));
                }
                Ok(json!({ "delivered": room.cast(&line, Some(&session.peer.id)) }))
            }
            _ => unreachable!("channel command checked by dispatch"),
        }
    }

    async fn private_emoji(&self, session: &mut Session, payload: &Value) -> ServiceResult {
        const OFFLINE: Fault = Fault("target_offline", "Target nickname is not online");
        if !only_fields(payload, &["id", "to", "hash"])
            || payload.get("id").is_some_and(|id| id.as_i64().is_none())
        {
            return Err(Fault("bad_emoji", "Only id, to and hash are supported"));
        }
        let exact = payload["to"].as_str().unwrap_or_default();
        let _ = nickname(Some(exact))
            .ok()
            .filter(|valid| *valid == exact)
            .ok_or(Fault("bad_target", "Expected an exact valid nickname"))?;
        let hash = emoji_hash(payload)?;
        if !session
            .emoji_private
            .take(Duration::from_secs(60), 240, usize::MAX, 0)
        {
            return Err(Fault(
                "rate_limited",
                "Private emoji minute budget exceeded",
            ));
        }
        let target = self
            .nicks
            .lock()
            .unwrap()
            .get(&folded(exact))
            .cloned()
            .ok_or(OFFLINE)?;
        if session.peer.binding.is_none() && target.id == session.peer.id {
            return Err(Fault(
                "self_target",
                "Cannot send a private emoji to yourself",
            ));
        }
        let line = frame(
            "EMOJIPRIVATEMSG",
            &json!({ "from": session.peer.nick, "to": target.nick, "hash": hash }),
        );
        let delivered = match (&session.peer.binding, &target.binding) {
            (None, None) => target.send(&line, None),
            (Some(sender), Some(recipient)) => {
                // Only the game service knows the current characters, friendships
                // and block lists. Same-room requests must go through it as well.
                if !sender
                    .permits_private(&session.peer.nick, recipient, &target.nick)
                    .await
                    || target.id == session.peer.id
                    || !session.channels.contains(&sender.channel().to_string())
                {
                    return Err(OFFLINE);
                }
                // A nickname can have been released and rebound during IPC.
                // Enqueue to the original recipient only, holding its room lock
                // through the nonblocking send so LEAVE cannot race the check.
                let key = recipient.channel().to_string();
                self.shard(&key)
                    .lock()
                    .unwrap()
                    .get(&key)
                    .is_some_and(|room| {
                        room.members
                            .get(&target.id)
                            .is_some_and(|member| Arc::ptr_eq(member, &target))
                            && sender.current()
                            && recipient.current()
                            && target.send(&line, Some(&room.bytes))
                    })
            }
            _ => false, // No anonymous TCP fallback for either role.
        };
        if !delivered {
            return Err(OFFLINE);
        }
        Ok(json!({ "hash": hash }))
    }
}

enum Post<'a> {
    Message(&'a str),
    Emoji { hash: &'a str, name: &'a str },
}

impl<'a> Post<'a> {
    fn emoji(session: &mut Session, payload: &'a Value) -> Result<Self, Fault> {
        if payload["action"] != "send"
            || !only_fields(payload, &["id", "action", "channel", "hash", "name"])
        {
            return Err(Fault(
                "bad_emoji",
                "Only send with channel, hash and name is supported",
            ));
        }
        let hash = emoji_hash(payload)?;
        let name = payload["name"].as_str().unwrap_or_default();
        if name.trim().is_empty()
            || name.encode_utf16().count() > 64
            || name.chars().any(char::is_control)
        {
            return Err(Fault(
                "bad_emoji",
                "Name must contain 1..64 UTF-16 characters, nonblank and without controls",
            ));
        }
        if !session
            .emoji
            .take(Duration::from_secs(60), 240, usize::MAX, 0)
        {
            return Err(Fault(
                "rate_limited",
                "Channel emoji minute budget exceeded",
            ));
        }
        Ok(Self::Emoji { hash, name })
    }

    fn publish(self, room: &mut Room, sender: &Peer) -> ServiceResult {
        let (hash, name) = match self {
            Self::Message(text) => return room.message(sender, text),
            Self::Emoji { hash, name } => (hash, name),
        };
        let mut notice =
            json!({ "channel": room.name, "from": sender.nick, "hash": hash, "name": name });
        if let Some(uid) = sender.binding.as_ref().and_then(RelayBinding::scene_actor) {
            notice["fromUid"] = uid.into();
        }
        let line = frame("EMOJIMSG", &notice);
        room.cast(&line, None);
        Ok(json!({ "hash": hash }))
    }
}

impl Session {
    fn bye(&self, reason: &str) {
        self.peer
            .send(&frame("BYE", &json!({ "reason": reason })), None);
    }

    fn reply(&self, request: &Value, result: ServiceResult) {
        let (command, mut payload) = match result {
            Ok(value) => ("OK", value),
            Err(Fault(code, message)) => ("ERR", json!({ "code": code, "msg": message })),
        };
        if let Some(id) = request["id"].as_i64() {
            payload["id"] = json!(id);
        }
        let reply = frame(command, &payload);
        self.peer.send(&reply, None);
    }
}

fn folded(name: &str) -> String {
    name.chars()
        .map(|ch| {
            let mut upper = ch.to_uppercase();
            let first = upper.next().unwrap_or(ch);
            if upper.next().is_some() {
                ch
            } else {
                first
            }
        })
        .collect()
}

fn fit<'a>(names: impl IntoIterator<Item = &'a str>, mut budget: usize) -> (Vec<&'a str>, bool) {
    let mut result = Vec::new();
    for name in names {
        let cost = json!(name).to_string().len() + 1;
        if cost > budget {
            return (result, true);
        }
        budget -= cost;
        result.push(name);
    }
    (result, false)
}

fn nickname(raw: Option<&str>) -> std::result::Result<&str, Fault> {
    let name = raw.unwrap_or_default().trim();
    if name.is_empty()
        || name.encode_utf16().count() > 32
        || name.chars().any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(Fault(
            "bad_nick",
            "Nickname must contain 1..32 UTF-16 characters without whitespace or controls",
        ));
    }
    Ok(name)
}

fn channel(raw: Option<&str>) -> std::result::Result<&str, Fault> {
    let name = raw.unwrap_or_default().trim().trim_start_matches('#');
    if name.is_empty()
        || name.encode_utf16().count() > 64
        || name.chars().any(|ch| {
            !((ch.is_alphabetic() || ch.is_numeric()) && ch.len_utf16() == 1 || "_-.#".contains(ch))
        })
    {
        return Err(Fault(
            "bad_channel",
            "Channel must contain 1..64 letters, digits, underscores, hyphens, dots or #",
        ));
    }
    Ok(name)
}

fn text(payload: &Value) -> std::result::Result<&str, Fault> {
    payload["text"]
        .as_str()
        .filter(|text| !text.is_empty() && text.encode_utf16().count() <= TEXT)
        .ok_or(Fault(
            "bad_text",
            "Text must contain 1..50000 UTF-16 characters",
        ))
}

fn lower_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn emoji_hash(payload: &Value) -> std::result::Result<&str, Fault> {
    payload["hash"]
        .as_str()
        .filter(|hash| lower_hash(hash))
        .ok_or(Fault("bad_hash", "Expected lowercase SHA256 hex"))
}

fn only_fields(payload: &Value, allowed: &[&str]) -> bool {
    payload
        .as_object()
        .is_some_and(|map| map.keys().all(|field| allowed.contains(&field.as_str())))
}

fn new_id() -> String {
    hex::encode(rand::thread_rng().gen::<[u8; 16]>())
}

fn timestamp() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .expect("current UTC time can be formatted")
}

fn millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn frame(command: &str, payload: &Value) -> Line {
    let mut line = command.as_bytes().to_vec();
    if !payload.is_null() {
        line.push(b' ');
        serde_json::to_writer(&mut line, payload).expect("JSON value encodes into bytes");
    }
    line.push(b'\n');
    Arc::from(line)
}

fn checked_frame(command: &str, payload: &Value) -> std::result::Result<Line, Fault> {
    let line = frame(command, payload);
    if line.len() > LINE {
        return Err(Fault(
            "msg_too_large",
            "Forwarded message exceeds line limit",
        ));
    }
    Ok(line)
}

fn parse(bytes: &[u8]) -> std::result::Result<Option<(String, Value)>, Fault> {
    let line = std::str::from_utf8(bytes)
        .map_err(|_| Fault("bad_request", "Expected UTF-8"))?
        .trim();
    if line.is_empty() {
        return Ok(None);
    }
    let (command, body) = line.split_once(' ').unwrap_or((line, ""));
    let body = body.trim();
    if command.len() > 32 {
        return Err(Fault("unknown_command", "Unknown command"));
    }
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(body).map_err(|_| Fault("bad_request", "Invalid JSON payload"))?
    };
    Ok(Some((command.to_ascii_uppercase(), value)))
}

#[cfg(test)]
mod tests;

// Preserve partially read input when a heartbeat interrupts this future.
async fn read_line(
    reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
    buffer: &mut Vec<u8>,
) -> io::Result<bool> {
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(!buffer.is_empty());
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let take = newline.map_or(available.len(), |offset| offset + 1);
        if buffer.len() + take > LINE {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "line limit"));
        }
        buffer.extend_from_slice(&available[..take]);
        reader.consume(take);
        if newline.is_some() {
            return Ok(true);
        }
    }
}
