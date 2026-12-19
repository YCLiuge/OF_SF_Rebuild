use super::*;

pub(super) struct Game {
    name: String,
    instance: String,
    host: Arc<Peer>,
    members: BTreeMap<String, Arc<Peer>>,
}

impl Game {
    fn new(name: &str, host: Arc<Peer>) -> Self {
        Self {
            name: name.into(),
            instance: new_id(),
            members: [(host.id.clone(), host.clone())].into(),
            host,
        }
    }

    fn snapshot(&self, channel: &str) -> Value {
        let members: Vec<_> = self
            .members
            .values()
            .map(|p| json!({"id": p.id, "nick": p.nick}))
            .collect();
        json!({
            "room": self.name, "channel": channel, "instanceId": self.instance,
            "hostId": self.host.id, "hostNick": self.host.nick, "members": members,
        })
    }

    fn notify(&self, room: &Room, kind: &str, peer: &Peer, reason: &str) {
        let event = frame(
            "GAME_EVENT",
            &json!({
                "type": kind, "room": self.snapshot(&room.name), "memberId": peer.id, "reason": reason,
            }),
        );
        for member in self
            .members
            .values()
            .filter(|p| p.id != peer.id && room.members.contains_key(&p.id))
        {
            member.send(&event, Some(&room.bytes));
        }
    }

    fn send(&self, room: &Room, session: &mut Session, payload: &Value) -> ServiceResult {
        let peer = &session.peer;
        if !self.members.contains_key(&peer.id) {
            return Err(Fault("not_in_game", "Join the game first"));
        }
        self.check_instance(payload)?;
        let text = text(payload)?;
        if text.len() > 32768 {
            return Err(Fault(
                "game_msg_too_large",
                "Game text exceeds 32768 UTF-8 bytes",
            ));
        }
        if !session
            .game
            .take(Duration::from_secs(1), 128, 1024 * 1024, text.len())
        {
            return Err(Fault("game_rate_limited", "Game transport budget exceeded"));
        }
        let mut target = payload["toId"].as_str();
        if peer.id != self.host.id {
            if target.is_some_and(|to| !to.is_empty() && to != self.host.id.as_str()) {
                return Err(Fault(
                    "host_only_route",
                    "Participants may send only to the host",
                ));
            }
            target = Some(&self.host.id);
        }
        let line = checked_frame(
            "GAME_MSG",
            &json!({
                "room": self.name, "instanceId": self.instance, "fromId": peer.id,
                "from": peer.nick, "toId": target, "text": text, "ts": timestamp(),
            }),
        )?;
        let delivered = match target.filter(|to| !to.is_empty()) {
            Some(id) => {
                if id == peer.id {
                    return Err(Fault("self_route", "Self delivery is not supported"));
                }
                let member = self
                    .members
                    .get(id)
                    .ok_or(Fault("recipient_not_in_game", "Recipient is not a member"))?;
                usize::from(room.members.contains_key(id) && member.send(&line, Some(&room.bytes)))
            }
            None => self
                .members
                .values()
                .filter(|member| {
                    member.id != peer.id
                        && room.members.contains_key(&member.id)
                        && member.send(&line, Some(&room.bytes))
                })
                .count(),
        };
        Ok(json!({ "delivered": delivered }))
    }

    fn check_instance(&self, payload: &Value) -> std::result::Result<(), Fault> {
        if payload["instanceId"].as_str() != Some(&self.instance) {
            return Err(Fault("stale_game", "Game incarnation changed; join again"));
        }
        Ok(())
    }
}

impl Room {
    pub(super) fn remove_game_peer(&mut self, peer: &Peer, reason: &str) {
        let Some(key) = self.game_members.remove(&peer.id) else {
            return;
        };
        let Some(mut game) = self.games.remove(&key) else {
            return;
        };
        if peer.id == game.host.id {
            game.notify(self, "closed", peer, reason);
            for member in game.members.keys() {
                self.game_members.remove(member);
            }
        } else {
            game.members.remove(&peer.id);
            game.notify(self, "leave", peer, reason);
            self.games.insert(key, game);
        }
    }
}

impl Server {
    pub(super) fn game(
        &self,
        session: &mut Session,
        command: &str,
        payload: &Value,
    ) -> ServiceResult {
        let name = channel(payload["room"].as_str()).map_err(|f| Fault("bad_room", f.1))?;
        let key = folded(name);
        let no_game = Fault("not_in_game", "Join the game first");
        let channel_key = if command == "GAME_LEAVE" {
            session
                .game_channel
                .clone()
                .ok_or(Fault("not_in_game", "Join the game first"))?
        } else {
            if session.channels.len() != 1 {
                return Err(Fault(
                    "single_channel_required",
                    "Game commands require exactly one joined chat channel",
                ));
            }
            session.channels.first().expect("one channel").clone()
        };
        let mut shard = self.shard(&channel_key).lock().unwrap();
        let room = shard
            .get_mut(&channel_key)
            .ok_or(Fault("not_in_channel", "Join the game channel first"))?;
        let current = room.game_members.get(&session.peer.id);
        let already = Fault("already_in_game", "Leave the current game first");
        match command {
            "GAME_CREATE" => {
                if current.is_some() {
                    return Err(already);
                }
                if room.games.contains_key(&key) {
                    return Err(Fault("room_exists", "Room already has a host"));
                }
                let game = Game::new(name, session.peer.clone());
                let snapshot = game.snapshot(&room.name);
                room.games.insert(key.clone(), game);
                room.game_members.insert(session.peer.id.clone(), key);
                session.game_channel = Some(channel_key);
                Ok(json!({"room": snapshot}))
            }
            "GAME_JOIN" => {
                let game = room
                    .games
                    .get_mut(&key)
                    .ok_or(Fault("game_not_found", "Game room does not exist"))?;
                if let Some(joined) = current {
                    if joined != &key {
                        return Err(already);
                    }
                    return Ok(json!({"room": game.snapshot(&room.name)}));
                }
                if game.members.len() == 16 {
                    return Err(Fault("game_full", "Room member limit reached"));
                }
                game.members
                    .insert(session.peer.id.clone(), session.peer.clone());
                let snapshot = game.snapshot(&room.name);
                room.game_members
                    .insert(session.peer.id.clone(), key.clone());
                session.game_channel = Some(channel_key);
                session.reply(payload, Ok(json!({"room": snapshot})));
                room.games[&key].notify(room, "join", &session.peer, "");
                Ok(Value::Null)
            }
            "GAME_LEAVE" => {
                if current != Some(&key) {
                    return Err(no_game);
                }
                let game = room
                    .games
                    .get(&key)
                    .ok_or(Fault("not_in_game", "Join the game first"))?;
                game.check_instance(payload)?;
                session.reply(payload, Ok(json!({"left": game.name})));
                room.remove_game_peer(&session.peer, "left");
                session.game_channel = None;
                Ok(Value::Null)
            }
            _ => room
                .games
                .get(&key)
                .ok_or(Fault("game_not_found", "Game room does not exist"))?
                .send(room, session, payload),
        }
    }
}
