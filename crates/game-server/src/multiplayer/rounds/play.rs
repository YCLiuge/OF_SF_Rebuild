use super::*;
pub(in crate::multiplayer) async fn lock_players(tx: &mut Tx<'_>, id: i64) -> Result<()> {
    sqlx::query("SELECT p.uid FROM of_native_players p JOIN of_native_mp_members m ON m.player=p.uid WHERE m.team=$1 ORDER BY p.uid FOR NO KEY UPDATE OF p").bind(id).fetch_all(&mut **tx).await?;
    Ok(())
}
impl Teams {
    pub(in crate::multiplayer) async fn play(
        &self,
        tx: &mut Tx<'_>,
        p: &Peer,
        q: &Packet,
        t: &Team,
        e: &mut Effects,
    ) -> Result<Bytes> {
        if q.msg_id == 4700 && rules::active().enable_collapse_rooms == 0 {
            return Ok(failure(30));
        }
        let Some(mut r) = get(tx, t.0).await? else {
            return Ok(failure(1628));
        };
        let uid = p.player.uid;
        if !r.active.contains(&uid) {
            return Ok(failure(1628));
        }
        let now = millis();
        match q.msg_id {
            2505 => {
                let req = pb::MpPlayRoomReadyReq::decode(q.body.clone())?;
                if r.start != 0 || r.closed != 0 {
                    return Ok(failure(1647));
                }
                if req.ready {
                    r.ready.insert(uid);
                } else {
                    r.ready.remove(&uid);
                }
                if r.ready.len() == r.active.len() {
                    r.start = now + self.courses.countdown;
                    r.signal(e, 1, r.start);
                    r.signal(e, 2, r.start);
                }
            }
            2517 => {
                pb::MpPlayRoomExitReq::decode(q.body.clone())?;
                self.withdraw(tx, t, &mut r, uid, e).await?;
                return Ok(bytes(pb::MpPlayRoomExitRsp {
                    status: 1,
                    team_id: t.0 as u32,
                }));
            }
            2501 | 4700 => {
                if q.msg_id == 4700 && r.mode != 5 {
                    return Ok(failure(1628));
                }
                if r.start == 0 || r.closed > 0 || now < r.start {
                    return Ok(failure(1627));
                }
                let level = &self.courses.levels[&r.level];
                let events = if q.msg_id == 2501 {
                    let ev = pb::MpPlayRoomEventReq::decode(q.body.clone())?.events;
                    if ev.is_empty()
                        || ev.len() > level.entities as usize
                        || ev.iter().any(|v| {
                            let allowed = if r.mode == 1 {
                                v.event_type == 4
                            } else {
                                (5..=8).contains(&v.event_type)
                            };
                            !allowed
                                || !(1..=level.entities).contains(&v.id)
                                || (v.player_id != 0 && v.player_id != uid)
                                || (v.game_start_time != 0 && v.game_start_time != r.start)
                                || (v.play_mode != 0 && v.play_mode != r.mode)
                        })
                    {
                        return Ok(failure(3));
                    }
                    ev
                } else {
                    pb::CollapseFailReq::decode(q.body.clone())?;
                    vec![]
                };
                if now >= r.start + level.duration {
                    self.settle(tx, t, &mut r, e, now).await?;
                    return Ok(failure(1627));
                }
                match (q.msg_id, r.mode) {
                    (4700, _) => {
                        if r.finish
                            .insert(uid, *r.finish.get(&uid).unwrap_or(&(now - r.start)))
                            .is_none()
                        {
                            e.push((
                                r.active.clone(),
                                4702,
                                bytes(pb::CollapseFailNotice {
                                    status: 1,
                                    player_id: i64::from(uid),
                                }),
                            ));
                        }
                    }
                    (_, 1) => {
                        let mut changes = vec![];
                        for v in events {
                            if let std::collections::btree_map::Entry::Vacant(entry) =
                                r.objects.entry(v.id)
                            {
                                entry.insert(uid);
                                changes.push(pb::MpPlayRoomEvent {
                                    event_type: 4,
                                    id: v.id,
                                    player_id: uid,
                                    play_mode: r.mode,
                                    time: now,
                                    count: r.objects.len() as u32,
                                    ..Default::default()
                                });
                            }
                        }
                        r.event(e, changes);
                    }
                    (_, 2) => {
                        for v in events {
                            if !r.visible.contains(&v.id) || !matches!(v.event_type, 7 | 8) {
                                continue;
                            }
                            let contacts = r.contacts.entry(uid).or_default();
                            if v.event_type == 7 {
                                contacts.insert(v.id);
                                if v.id == level.entities && !r.finish.contains_key(&uid) {
                                    r.finish.insert(uid, now - r.start);
                                    r.event(
                                        e,
                                        vec![pb::MpPlayRoomEvent {
                                            event_type: 3,
                                            id: v.id,
                                            player_id: uid,
                                            time: now,
                                            game_start_time: r.start,
                                            play_mode: r.mode,
                                            ..Default::default()
                                        }],
                                    );
                                }
                            } else {
                                contacts.remove(&v.id);
                            }
                            r.platforms(&self.courses, e, now);
                        }
                    }
                    _ => {}
                }
                if (r.mode == 1 && r.objects.len() == level.entities as usize)
                    || r.active.iter().all(|u| r.finish.contains_key(u))
                {
                    self.settle(tx, t, &mut r, e, now).await?;
                    return Ok(failure(1));
                }
            }
            _ => unreachable!(),
        }
        r.save(tx, t.0, &self.courses).await?;
        Ok(failure(1))
    }

    async fn expire(&self, db: &PgPool, scene: &Scene, id: i64) -> Result<()> {
        let _gate = self.gate(id).await;
        let mut tx = db.begin().await?;
        let Some(team) = self.team(&mut tx, id).await? else {
            return Ok(());
        };
        let Some(mut round) = get(&mut tx, id).await? else {
            return Ok(());
        };
        let now = millis();
        let mut e = Effects::default();
        if round.closed > 0 {
            if now >= round.closed + self.courses.cooldown {
                self.close_round(&mut tx, &team, &mut e).await?;
            }
        } else if round.start == 0 {
            if now >= round.opened + self.courses.timeout {
                self.close_round(&mut tx, &team, &mut e).await?;
            }
        } else if now >= round.start + self.courses.levels[&round.level].duration {
            lock_players(&mut tx, id).await?;
            self.settle(&mut tx, &team, &mut round, &mut e, now).await?;
        } else {
            let due: Vec<_> = round
                .hides
                .iter()
                .filter_map(|(&p, &stamp)| (stamp <= now).then_some(p))
                .collect();
            if !due.is_empty() {
                for p in due {
                    round.hides.remove(&p);
                    round.visible.remove(&p);
                    round.event(
                        &mut e,
                        vec![pb::MpPlayRoomEvent {
                            event_type: 10,
                            id: p,
                            time: now,
                            ..Default::default()
                        }],
                    );
                }
                round.save(&mut tx, id, &self.courses).await?;
            }
        }
        tx.commit().await?;
        e.commit(self, scene);
        Ok(())
    }

    pub async fn maintain(
        &'static self,
        runtime: Arc<crate::runtime::Runtime>,
        mut stop: tokio::sync::watch::Receiver<bool>,
    ) {
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {_=stop.changed()=>return,_=tick.tick()=>{}}
            if self.courses.running.lock().unwrap().is_empty() {
                continue;
            }
            let db = &runtime.accounts.pool;
            let due = match sqlx::query_scalar::<_, i64>(
                "SELECT team FROM of_native_mp_rounds WHERE due<=$1 ORDER BY due LIMIT 32",
            )
            .bind(millis())
            .fetch_all(db)
            .await
            {
                Ok(due) => due,
                Err(e) => {
                    eprintln!("multiplayer deadlines: {e}");
                    continue;
                }
            };
            let mut tasks = tokio::task::JoinSet::new();
            for id in due {
                let r = runtime.clone();
                tasks.spawn(async move {
                    if let Err(e) = self.expire(&r.accounts.pool, &r.scene, id).await {
                        eprintln!("multiplayer deadline team={id}: {e}")
                    }
                });
            }
            while let Some(result) = tasks.join_next().await {
                if let Err(e) = result {
                    eprintln!("multiplayer timer task: {e}");
                }
            }
        }
    }

    pub async fn collapse_command(
        &self,
        db: &PgPool,
        s: &Scene,
        p: &Peer,
        req: &pb::SendChatMsgReq,
        packet: u32,
    ) -> Result<bool> {
        if req.r#type != 0
            || req.expression != 0
            || !matches!(req.text.as_str(), "/collapse" | "/collapse cancel")
        {
            return Ok(false);
        }
        let reply =
            |status, text: String| p.send(1934, packet, bytes(pb::SendChatMsgRsp { status, text }));
        let uid = i64::from(p.player.uid);
        if rules::active().enable_collapse_rooms == 0 {
            reply(30, String::new())?;
            return Ok(true);
        }
        let Some(id) =
            sqlx::query_scalar::<_, i64>("SELECT team FROM of_native_mp_members WHERE player=$1")
                .bind(uid)
                .fetch_optional(db)
                .await?
        else {
            reply(1608, String::new())?;
            return Ok(true);
        };
        let _gate = self.gate(id).await;
        let mut tx = db.begin().await?;
        sqlx::query("SELECT FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE")
            .bind(uid)
            .bind(p.player.epoch)
            .fetch_one(&mut *tx)
            .await?;
        let Some(t) = self.team(&mut tx, id).await? else {
            reply(1608, String::new())?;
            return Ok(true);
        };
        let status = if t.2 != uid {
            1609
        } else if exists(&mut tx, id).await? {
            1647
        } else if beacon::get(&mut tx, id)
            .await?
            .is_some_and(|b| b.status != 1)
        {
            1646
        } else {
            1
        };
        if status != 1 {
            reply(status, String::new())?;
            return Ok(true);
        }
        let cancel = req.text.ends_with(" cancel");
        let result = if cancel {
            sqlx::query("DELETE FROM of_native_mp_collapse WHERE team=$1")
        } else {
            sqlx::query("INSERT INTO of_native_mp_collapse VALUES($1) ON CONFLICT DO NOTHING")
        }
        .bind(id)
        .execute(&mut *tx)
        .await?;
        let msg = if cancel {
            "已恢复队伍原玩法"
        } else {
            "下一局为坍塌地块，可以召集队员"
        };
        let members = if result.rows_affected() > 0 {
            roster::ids(&mut tx, id).await?
        } else {
            vec![]
        };
        tx.commit().await?;
        if !members.is_empty() {
            publish(
                s,
                vec![(
                    members,
                    1722,
                    bytes(pb::GmNotice {
                        status: 1,
                        notice: vec![msg.into()],
                        ..Default::default()
                    }),
                )],
            );
        }
        reply(1, msg.into())?;
        Ok(true)
    }
}
