use super::*;

impl Service {
    // Called after a native create/join request, still on that player's
    // ordered lane. A failed native request leaves recruitment unchanged.
    pub(crate) async fn native_party(&self, peer: &Peer, pool: &sqlx::PgPool) {
        let uid = peer.player.uid;
        let session = {
            let h = self.inner.lock().unwrap();
            let Some(c) = h.clients.get(&uid) else { return };
            if !h.roster.contains_key(&uid) || c.actor.generation != peer.generation {
                return;
            }
            c.id
        };
        let joined = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM of_native_mp_members WHERE player=$1)",
            )
            .bind(i64::from(uid))
            .fetch_one(pool),
        )
        .await;
        if matches!(joined, Ok(Ok(true))) {
            let mut h = self.inner.lock().unwrap();
            if h.current(uid, session) {
                h.native_priority(uid);
                h.mark(uid, "已加入原游戏队伍，退出枪战招募");
                self.wake.notify_one();
            }
        }
    }
    pub(crate) fn check_consent(&self, peer: &Peer) {
        let mut h = self.inner.lock().unwrap();
        if h.retire(peer, false) {
            self.wake.notify_one()
        }
    }
    pub(crate) fn logout(&self, peer: &Peer) {
        let mut h = self.inner.lock().unwrap();
        if h.retire(peer, true) {
            self.wake.notify_one()
        }
    }
}

impl Room {
    fn claim(&mut self, i: usize, c: &Link, scene: &Scene, now: Ms) -> Result<(), &'static str> {
        let s = &mut self.seats[i];
        if s.lost.is_some_and(|t| now >= t) {
            return Err("重连时间已过");
        }
        if !s
            .held
            .as_ref()
            .is_some_and(|old| old.matches(&c.actor, c.consent) && old.intact(scene, self.id))
        {
            // A fresh native login may put the same role back at plaza spawn.
            // Only an unexpired seat from this round may skip beacon distance.
            let spot = if s.lost.is_some() {
                if !matches!(self.phase, Phase::Playing | Phase::Result)
                    || self.channel != c.channel
                    || s.uid != c.actor.player.uid
                    || !s.held.as_ref().is_some_and(|old| {
                        old.actor.player.uid == s.uid
                            && old.actor.player.slot == c.actor.player.slot
                            && old.actor.generation < c.actor.generation
                            && !old.actor.mod_session_active()
                    })
                {
                    return Err("原席位已失效");
                }
                c.available(scene)?
            } else {
                c.check(scene, self.xyz, JOIN_DISTANCE)?
            };
            if !scene.enter_deck(
                &c.actor,
                BOOT | self.id,
                self.channel,
                c.consent,
                &self.plaza,
            ) {
                return Err("入场中断");
            }
            s.release(scene, self.id);
            s.team = spot.team;
            s.held = Some(Held {
                actor: c.actor.clone(),
                consent: c.consent,
            });
        }
        s.name = c.name.clone();
        s.loaded = true;
        s.lost = None;
        if let Some(game) = &mut self.game {
            game.fighters[i].link(true);
        }
        Ok(())
    }
}

impl Hub {
    pub(super) fn current(&self, uid: Id, session: u64) -> bool {
        self.clients.get(&uid).is_some_and(|p| p.id == session)
    }
    fn held(&self, uid: Id) -> Option<&Held> {
        let r = self.rooms.get(self.roster.get(&uid)?)?;
        r.seats[r.index(uid)?].held.as_ref()
    }
    fn retire(&mut self, p: &Peer, logout: bool) -> bool {
        let uid = p.player.uid;
        let Some((generation, consent)) = self
            .clients
            .get(&uid)
            .map(|c| (c.actor.generation, c.consent))
            .or_else(|| self.held(uid).map(|s| (s.actor.generation, s.consent)))
        else {
            return false;
        };
        if generation != p.generation || (!logout && authorized(&self.scene, p, consent)) {
            return false;
        }
        self.cancel(uid);
        true
    }
    fn cancel(&mut self, uid: Id) {
        if self.clients.remove(&uid).is_some() {
            self.stats.closed += 1
        }
        self.leave(uid, "成员已退出，本局已取消");
    }
    fn mark(&mut self, uid: Id, msg: &'static str) {
        if let Some(c) = self.clients.get_mut(&uid) {
            c.due = 0;
            if !msg.is_empty() {
                c.note = msg;
                c.seq = c.seq.wrapping_add(1)
            }
        }
    }
    fn beacons_changed(&mut self, channel: Id) {
        for (id, c) in &mut self.clients {
            if c.channel == channel && !self.roster.contains_key(id) {
                c.due = 0
            }
        }
    }
    fn changed(&mut self, room: Id, public: bool) {
        if let Some(r) = self.rooms.get(&room) {
            for s in &r.seats {
                if let Some(c) = self.clients.get_mut(&s.uid) {
                    c.due = 0
                }
            }
            if public {
                self.beacons_changed(r.channel)
            }
        }
    }
    pub(super) fn attach(
        &mut self,
        peer: Peer,
        consent: u64,
        output: watch::Sender<Arc<Delivery>>,
        now: Ms,
    ) -> Option<u64> {
        let uid = peer.player.uid;
        if !authorized(&self.scene, &peer, consent) {
            return None;
        }
        let spot = self.scene.deck_spot(&peer)?;
        if let Some(old) = self.clients.get(&uid) {
            if old.actor.generation > peer.generation
                || (old.actor.generation == peer.generation
                    && old.consent == consent
                    && old.channel == spot.channel
                    && !old.output.is_closed())
            {
                return None;
            }
            self.detach(uid, old.id, now);
        }
        if let Some(&id) = self.roster.get(&uid) {
            let r = &self.rooms[&id];
            let s = &r.seats[r.index(uid)?];
            // A fresh login can resume the same character on the same channel.
            // It may not inherit a revoked grant or a different player's slot.
            if r.channel != spot.channel
                || r.plaza != spot.plaza
                || s.lost.is_some_and(|d| now >= d)
                || s.held.as_ref().is_some_and(|h| {
                    h.actor.player.slot != peer.player.slot
                        || (h.actor.generation == peer.generation && h.consent != consent)
                })
            {
                self.close(id, "原对局已结束，请重新招募");
            }
        }
        if self.clients.len() >= CONNECTION_CAP {
            return None;
        }
        self.session += 1;
        let id = self.session;
        self.clients.insert(
            uid,
            Link {
                id,
                actor: peer,
                consent,
                channel: spot.channel,
                verified: false,
                due: 0,
                name: None,
                output,
                note: "",
                seq: 0,
            },
        );
        Some(id)
    }
    pub(super) fn reject(&mut self, uid: Id, reason: &'static str) {
        self.stats.declined += 1;
        self.stats.reason = reason;
        self.mark(uid, reason)
    }
    pub(super) fn native_priority(&mut self, uid: Id) {
        self.leave(uid, "成员已加入原游戏队伍，本局已取消");
    }
    pub(super) fn detach(&mut self, uid: Id, session: u64, now: Ms) {
        if !self.current(uid, session) {
            return;
        }
        let old = self.clients.remove(&uid).unwrap();
        self.stats.closed += 1;
        let Some(&room) = self.roster.get(&uid) else {
            return;
        };
        if old.actor.mod_session_active()
            && (!old.eligible(&self.scene) || old.spot(&self.scene).is_none())
        {
            self.leave(uid, "成员已退出，本局已取消");
            return;
        }
        let r = self.rooms.get_mut(&room).unwrap();
        if r.phase == Phase::Playing {
            let i = r.index(uid).unwrap();
            let s = &mut r.seats[i];
            if s.lost.is_none() {
                self.stats.disconnects += 1;
                s.lost = Some(now + REJOIN)
            }
            s.loaded = false;
            r.game.as_mut().unwrap().fighters[i].link(false);
            self.changed(room, false);
        } else {
            self.leave(uid, "有人离开，本局已取消")
        }
    }
    pub(super) fn close(&mut self, room: Id, reason: &'static str) {
        if let Some(mut r) = self.rooms.remove(&room) {
            for s in &mut r.seats {
                s.release(&self.scene, room);
                self.roster.remove(&s.uid);
                self.mark(s.uid, reason);
            }
            if r.phase == Phase::Lobby {
                self.beacons_changed(r.channel)
            }
        }
    }
    fn leave(&mut self, uid: Id, reason: &'static str) {
        if let Some(room) = self.roster.remove(&uid) {
            let r = self.rooms.get_mut(&room).unwrap();
            if r.phase != Phase::Lobby || r.seats.len() == 1 {
                self.close(room, reason);
            } else {
                r.seats.retain(|s| s.uid != uid);
                r.reset(); // first remaining player becomes the new host
                self.mark(uid, "已退出招募");
                self.changed(room, true);
            }
        }
    }
    pub(super) fn dispatch(&mut self, uid: Id, cmd: Command, now: Ms) -> Result<(), &'static str> {
        let c = self.clients.get(&uid).ok_or("连接已结束")?;
        let assigned = self.roster.get(&uid).copied().unwrap_or(0);
        if !c.verified {
            if !matches!(cmd,Command::Hello{v,ref hash} if v==map::map().v && hash==map::fingerprint())
            {
                return Err("请先更新枪械模块");
            }
            self.clients.get_mut(&uid).unwrap().verified = true;
            self.mark(uid, "");
            return Ok(());
        }
        match cmd {
            Command::Hello { .. } => return Err("无需重复连接"),
            Command::Ping => return Ok(()),
            Command::Create { size, x, z } => {
                if self.opts.mode != 1 {
                    return Err("训练甲板暂停招募");
                }
                if assigned != 0 {
                    return Err("请先离开已有的对局");
                }
                if self.rooms.len() >= self.opts.limit {
                    return Err("对局已满，请稍后再试");
                }
                if self.cool.get(&uid).is_some_and(|&t| t > now) {
                    return Err("连续放置信标需间隔 15 秒");
                }
                if !matches!(size, 2 | 4) || !pad(x, z, self.opts.area) {
                    return Err("请在广场出生点附近的平地放置信标");
                }
                let xyz = [x, -0.01, z];
                let spot = c.check(&self.scene, xyz, 2.9)?;
                if self.rooms.values().any(|r| {
                    r.channel == c.channel && r.phase == Phase::Lobby && distance(r.xyz, xyz) < 2.5
                }) {
                    return Err("离其他信标太近，请移动几步");
                }
                loop {
                    self.next = self.next % 0x3fff_ffff + 1;
                    if !self.rooms.contains_key(&self.next) {
                        break;
                    }
                }
                let id = self.next;
                self.rooms.insert(
                    id,
                    Room {
                        id,
                        channel: c.channel,
                        plaza: spot.plaza.clone(),
                        xyz,
                        count: size as usize,
                        seats: vec![Seat::new(uid, c.name.clone(), 0, spot)],
                        phase: Phase::Lobby,
                        until: now + LOBBY,
                        round: 1,
                        game: None,
                    },
                );
                self.roster.insert(uid, id);
                self.cool.insert(uid, now + COOLDOWN);
                self.changed(id, true);
                return Ok(());
            }
            Command::Join { room } => {
                if self.opts.mode != 1 {
                    return Err("训练甲板暂停招募");
                }
                if assigned != 0 {
                    return Err("你已经有对局了");
                }
                let r = self
                    .rooms
                    .get_mut(&room)
                    .filter(|r| r.channel == c.channel && now < r.until)
                    .ok_or("招募已结束")?;
                let spot = c.check(&self.scene, r.xyz, JOIN_DISTANCE)?;
                r.add(uid, c.name.clone(), spot)?;
                self.roster.insert(uid, room);
                self.changed(room, true);
                return Ok(());
            }
            Command::Leave { room } if room == assigned => {
                self.leave(uid, "已结束对局，返回广场");
                return Ok(());
            }
            Command::Input { room, data } => {
                // A late frame can never target another match or another life.
                if room == assigned {
                    if let Some(r) = self
                        .rooms
                        .get_mut(&room)
                        .filter(|r| r.phase == Phase::Playing)
                    {
                        if let Some(i) = r.index(uid).filter(|&i| r.seats[i].loaded) {
                            r.game.as_mut().unwrap().input(i, data, now);
                        }
                    }
                }
                return Ok(());
            }
            _ => {}
        }
        let r = self
            .rooms
            .get_mut(&assigned)
            .filter(|r| r.channel == c.channel)
            .ok_or("当前没有可操作的对局")?;
        let i = r.index(uid).ok_or("席位已过期")?;
        let was = r.phase;
        match cmd {
            Command::Side { room }
                if room == assigned && r.phase == Phase::Lobby && now < r.until =>
            {
                let target = 1 - r.seats[i].side;
                if r.sides(target) >= r.count / 2 {
                    return Err("另一队已满");
                }
                r.seats[i].side = target;
                r.reset();
            }
            Command::Ready { room, on }
                if room == assigned && r.phase == Phase::Lobby && now < r.until =>
            {
                if on {
                    r.seats[i].team = c.check(&self.scene, r.xyz, JOIN_DISTANCE)?.team;
                    r.seats[i].name = c.name.clone();
                }
                r.seats[i].ready = on;
                if r.ready() {
                    if !r.seats.iter_mut().all(|s| {
                        let Some(p) = self.clients.get(&s.uid).filter(|p| {
                            p.channel == r.channel
                                && !p.output.is_closed()
                                && p.eligible(&self.scene)
                        }) else {
                            return false;
                        };
                        let Ok(spot) = p.check(&self.scene, r.xyz, JOIN_DISTANCE) else {
                            return false;
                        };
                        s.team = spot.team;
                        true
                    }) {
                        r.reset();
                        return Err("请所有成员回到信标旁再准备");
                    }
                    r.phase(Phase::Loading, now + LOADING)
                }
            }
            Command::Loaded { room, round }
                if room == assigned
                    && round == r.round
                    && ((r.phase == Phase::Loading && now < r.until)
                        || (r.phase == Phase::Playing && r.seats[i].lost.is_some())) =>
            {
                if r.seats[i].loaded {
                    return Ok(());
                }
                r.claim(i, c, &self.scene, now)?;
                if r.phase == Phase::Loading && r.seats.iter().all(|p| p.loaded) {
                    if !r.present(&self.scene, &self.clients) {
                        self.close(room, "有人离开，本局已取消");
                        return Ok(());
                    }
                    r.countdown(now)
                }
            }
            Command::Again { room, round }
                if room == assigned
                    && round == r.round
                    && r.phase == Phase::Result
                    && now < r.until =>
            {
                if self.opts.mode != 1 {
                    return Err("训练甲板暂停新局");
                }
                // If the match ended during a reconnect the PC is already
                // on the results screen and will vote without sending Loaded.
                if r.seats[i].lost.is_some() {
                    r.claim(i, c, &self.scene, now)?;
                }
                r.seats[i].again = true;
                if r.seats.iter().all(|p| p.again && p.loaded) {
                    if !r.present(&self.scene, &self.clients) {
                        self.close(room, "有人离开，未开始新局");
                        return Ok(());
                    }
                    for s in &mut r.seats {
                        s.again = false
                    }
                    r.round += 1;
                    r.countdown(now)
                }
            }
            _ => return Err("对局状态已变化，请重试"),
        }
        let hidden = was == Phase::Lobby && r.phase != Phase::Lobby;
        self.changed(assigned, hidden);
        Ok(())
    }
    fn prune(&mut self, now: Ms) {
        self.poll = now + 400;
        self.cool.retain(|_, t| *t > now);
        let mut expired = vec![];
        for (&id, c) in &self.clients {
            if c.output.is_closed() || !c.eligible(&self.scene) || c.spot(&self.scene).is_none() {
                expired.push((id, c.id))
            }
        }
        for (id, session) in expired {
            self.detach(id, session, now)
        }
        let mut left = vec![];
        // Refresh a player who changed their public leader during recruitment
        // as part of the existing proximity check. In-game snapshots stay local.
        for r in self.rooms.values_mut().filter(|r| r.phase == Phase::Lobby) {
            for seat in &mut r.seats {
                match self
                    .clients
                    .get(&seat.uid)
                    .filter(|c| c.channel == r.channel)
                    .and_then(|c| c.check(&self.scene, r.xyz, JOIN_DISTANCE).ok())
                {
                    Some(spot) => seat.team = spot.team,
                    None => left.push(seat.uid),
                }
            }
        }
        for uid in left {
            self.leave(uid, "离开了信标范围，已退出招募")
        }
    }

    pub(super) fn tick(&mut self, now: Ms) {
        if now >= self.poll {
            self.prune(now)
        }
        // Explicit revocation must stop simulation even when the transport
        // closed first. A native disconnect instead preserves rejoin time.
        let mut retired = vec![];
        for r in self.rooms.values() {
            for s in &r.seats {
                let Some(held) = &s.held else { continue };
                if !held.actor.mod_session_active() {
                    if s.lost.is_none() {
                        if let Some(c) = self.clients.get(&s.uid) {
                            retired.push((s.uid, Some(c.id)))
                        }
                    }
                } else if !held.intact(&self.scene, r.id) {
                    retired.push((s.uid, None));
                }
            }
        }
        for (uid, id) in retired {
            if let Some(id) = id {
                self.detach(uid, id, now)
            } else {
                self.cancel(uid)
            }
        }
        self.half = !self.half;
        let mut finished = Vec::new();
        let mut changes = Vec::new();
        for (&id, r) in &mut self.rooms {
            let was = r.phase;
            if r.seats.iter().any(|s| s.lost.is_some_and(|t| t <= now)) {
                finished.push((id, "成员重连超时，本次对局已取消"));
                continue;
            }
            match r.phase {
                Phase::Lobby if now >= r.until => finished.push((id, "招募已到期，信标已收回")),
                Phase::Loading if now >= r.until => finished.push((id, "有人未能加载，已返回广场")),
                Phase::Countdown if now >= r.until => r.phase(Phase::Playing, 0),
                Phase::Playing => {
                    let game = r.game.as_mut().unwrap();
                    if game.step(now) {
                        self.stats.completed += 1;
                        r.phase(Phase::Result, now + RESULTS);
                    }
                }
                Phase::Result if now >= r.until => finished.push((id, "对局结束，已返回广场")),
                _ => {}
            }
            if was != r.phase {
                changes.push(id)
            }
        }
        for id in changes {
            self.changed(id, false)
        }
        for (room, reason) in finished {
            self.close(room, reason)
        }
        self.publish(now);
    }
}
