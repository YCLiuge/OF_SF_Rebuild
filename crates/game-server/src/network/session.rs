//! The login handoff and authenticated request loop share one owner per UID.
use super::*;

pub(super) async fn gameplay<R: GameRuntime, S: AsyncRead + Unpin>(
    runtime: &R,
    server: &Server,
    lane: &SessionGate,
    peer: &mut Peer,
    reader: &mut S,
    mut shutdown: watch::Receiver<bool>,
    login_deadline: Instant,
) -> io::Result<()> {
    let mut close = peer.closed.subscribe();
    let mut logged_in = false;
    let mut prelogin_reads = 0;
    let mut last_heartbeat = None;
    let mut traffic = crate::moderation::Ingress::default();
    loop {
        let deadline = if logged_in {
            Instant::now() + IDLE
        } else {
            login_deadline
        };
        let (mut packet, _memory) = tokio::select! {
            biased;
            _ = stopped(&mut close) => return Ok(()),
            _ = stopped(&mut shutdown) => return Ok(()),
            result = timeout_at(deadline, wire::read(reader, &server.input)) => result??,
        };
        let ready = Instant::now();
        if logged_in && traffic.disconnect(peer.player.uid, packet.msg_id, ready) {
            peer.disconnect();
            return Ok(());
        }
        // An idle old socket can still acknowledge its own clock while PG is
        // resolving ownership. Pending HUD publication stays on its next normal
        // tick if it remains the owner. No gameplay state crosses this gate.
        let _dispatch = if logged_in && packet.msg_id == 1007 {
            if let Some(previous) = last_heartbeat.replace(ready) {
                delay::ping_interval(ready.saturating_duration_since(previous));
            }
            match lane.try_lock() {
                Ok(guard) => guard,
                Err(_) => {
                    pong(peer, &packet)?;
                    continue;
                }
            }
        } else {
            tokio::select! {
                biased;
                _=stopped(&mut close)=>return Ok(()),
                _=stopped(&mut shutdown)=>return Ok(()),
                permit = async {
                    if logged_in {
                        // Never cancel an in-flight authority transaction.
                        Ok::<_, io::Error>(lane.lock().await)
                    } else {
                        Ok(timeout_at(deadline, lane.lock()).await?)
                    }
                } => permit?,
            }
        };
        if *close.borrow() {
            return Ok(());
        }
        // timeout_at polls a ready future before its timer. A buffered
        // login or archive read must not outlive the handshake deadline.
        if !logged_in && Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        delay::SESSION_GATE.record(packet.msg_id, ready.elapsed());
        packet.body = crate::identities::packet(
            packet.msg_id,
            packet.body,
            crate::identities::Direction::Input,
        )?;
        if logged_in {
            // Finish an already running authority transaction before a new
            // session for this UID is allowed to enter the room.
            let logout = packet.msg_id == 1009;
            let message = packet.msg_id;
            let started = Instant::now();
            let result = async {
                runtime.dispatch(peer, packet).await?;
                if peer.prayer_notices.load(Ordering::Acquire) {
                    runtime.flush_committed(peer).await?;
                }
                Ok::<_, io::Error>(())
            }
            .await;
            delay::DISPATCH.record(message, started.elapsed());
            result?;
            if logout {
                crate::moderation::admission(peer.player.uid, 1009);
                // Logout has revoked this epoch's grant. A blocked final write
                // must not hold the dispatch gate against a fresh login.
                drop(_dispatch);
                // Writer closes only after the ordered 1010 was written, or
                // when its bounded I/O deadline or a socket error is reached.
                timeout(WRITE_TIMEOUT, stopped(&mut close)).await?;
                return Ok(());
            }
        } else if packet.msg_id == auth::LOGIN_REQ {
            let request =
                PlayerLoginReq::decode(packet.body).map_err(|_| io::ErrorKind::InvalidData)?;
            peer.client_version = version_label(request.client_version);
            peer.resource_version = resource_label(request.resource_version, peer.player.explorer);
            peer.recover_initial_roster = recover_initial_roster(&request.os_name);
            let (scene, channel) =
                timeout_at(deadline, runtime.login_location(peer, request.is_reconnect)).await??;
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let profile = Arc::make_mut(&mut peer.player);
            profile.scene = scene;
            profile.channel = channel;
            server.active.lock().expect("owner registry").refresh(peer);
            peer.send(
                auth::LOGIN_RSP,
                packet.packet_id,
                auth::logged_in(&peer.player),
            )?;
            logged_in = true;
        } else if packet.msg_id == auth::ARCHIVE_REQ && prelogin_reads < 32 {
            prelogin_reads += 1;
            timeout_at(deadline, runtime.dispatch(peer, packet)).await??;
        } else {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
}

async fn local_login<R: GameRuntime>(
    runtime: &R,
    socket: crate::accounts::seats::Endpoints,
    req: &VerifyLoginTokenReq,
    deadline: Instant,
) -> io::Result<Option<Player>> {
    let Some(grant) = timeout_at(deadline, runtime.local_launcher(socket, req)).await?? else {
        return Ok(None);
    };
    // timeout_at can return an immediately ready result after its deadline.
    if Instant::now() >= deadline {
        return Err(io::ErrorKind::TimedOut.into());
    }
    // Use the slot from the verified grant, never the client's SDK identifier.
    // Even a late COMMIT must return its epoch to the rejection path below.
    runtime
        .consume_ticket(&grant.ticket, Some(&grant.slot))
        .await
}

pub(super) async fn connection<
    R: GameRuntime,
    S: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
>(
    reader: S,
    w: W,
    public_ticket: Option<(u32, String)>,
    endpoints: Option<crate::accounts::seats::Endpoints>,
    server: Arc<Server>,
    runtime: Arc<R>,
    shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    let login = Login {
        deadline: Instant::now() + HELLO,
        public_ticket,
        launcher: endpoints
            .filter(|_| crate::accounts::seats::enabled() || crate::accounts::sdk::enabled()),
    };
    run(reader, w, login, server, runtime, shutdown).await
}

pub(super) struct Login {
    pub(super) deadline: Instant,
    pub(super) public_ticket: Option<(u32, String)>,
    pub(super) launcher: Option<crate::accounts::seats::Endpoints>,
}

pub(super) async fn run<
    R: GameRuntime,
    S: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
>(
    mut reader: S,
    mut w: W,
    login: Login,
    server: Arc<Server>,
    runtime: Arc<R>,
    mut shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    let auth_deadline = login.deadline;
    if Instant::now() >= auth_deadline {
        return Err(io::ErrorKind::TimedOut.into());
    }
    // Bound the untrusted read, but do not discard a SQL reservation mid-COMMIT.
    // A late reservation still fails the deadline check before promotion below,
    // and now goes through the normal release of its own resume epoch.
    let (packet_id, player, profile_token, channel) = if let Some((id, token)) = login.public_ticket
    {
        let player = runtime.consume_ticket(&token, None).await?;
        (id, player, fingerprint(&token), None)
    } else {
        let (packet, _memory) = tokio::select! {
            biased;
            _ = stopped(&mut shutdown) => return Ok(()),
            result = timeout_at(auth_deadline, wire::read(&mut reader, &server.input)) => result??,
        };
        if packet.msg_id != auth::VERIFY_REQ {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let req =
            VerifyLoginTokenReq::decode(packet.body).map_err(|_| io::ErrorKind::InvalidData)?;
        // A buffered read can finish on the first poll of an expired timer.
        if Instant::now() >= auth_deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let profile = fingerprint(&req.login_token);
        if let Some(socket) = login.launcher.filter(|_| {
            !req.login_token.starts_with("oft_") && !req.login_token.starts_with("ofh_")
        }) {
            let player = local_login(runtime.as_ref(), socket, &req, auth_deadline).await?;
            (
                packet.packet_id,
                player,
                profile,
                Some((req.sdk_uid, req.account_type, req.os)),
            )
        } else {
            let slot = (!req.sdk_uid.is_empty()).then_some(req.sdk_uid.as_str());
            let player = if req.login_token.is_empty()
                || req.login_token.len() > 1024
                || req.sdk_uid.len() > 256
            {
                None
            } else {
                runtime.consume_ticket(&req.login_token, slot).await?
            };
            (
                packet.packet_id,
                player.filter(|p| slot.is_none_or(|s| s == p.slot)),
                profile,
                None,
            )
        }
    };
    async fn reject<W: AsyncWrite + Unpin>(w: &mut W, packet_id: u32) -> io::Result<()> {
        let denied = Packet {
            msg_id: auth::VERIFY_RSP,
            packet_id,
            body: auth::verified(None),
        };
        let mut frame = wire::header(&denied, 0);
        frame.extend_from_slice(&denied.body);
        timeout(HELLO, async {
            w.write_all(&frame).await?;
            w.flush().await
        })
        .await??;
        Ok(())
    }
    let Some(player) = player else {
        return reject(&mut w, packet_id).await;
    };
    let uid = player.uid;
    let generation = server.generation.fetch_add(1, Ordering::Relaxed);
    let (mut peer, outgoing) = Peer::new(player, generation, server.output.clone());
    peer.profile_token = profile_token;
    let lane = server.active.lock().expect("owner registry").reserve(&peer);
    let handoff = if let Some(lane) = &lane {
        tokio::select! {
            _=stopped(&mut shutdown)=>None,
            guard=timeout_at(auth_deadline.min(Instant::now()+HANDOFF),lane.clone().lock_owned())=>guard.ok(),
        }
    } else {
        None
    };
    // Ticket reservation does not disturb a live client. While this guard is
    // held, existing dispatch has finished and the old client's next packet
    // waits. A failed promotion releases it back to the same client.
    let latest = server
        .active
        .lock()
        .expect("owner registry")
        .by_uid
        .get(&uid)
        .is_some_and(|o| o.revision == generation);
    let activated = handoff.is_some()
        && latest
        && !*shutdown.borrow()
        && Instant::now() < auth_deadline
        // Once SQL promotion starts, its transaction result decides ownership.
        // A local timer must not cancel a future whose UPDATE can still commit.
        // The database bounds lock/statement/acquisition time independently.
        && matches!(runtime.activate(&peer.player).await, Ok(true));
    if !activated {
        drop(handoff);
        // Never run world departure for a candidate that did not own the UID.
        let (result, ()) = tokio::join!(
            reject(&mut w, packet_id),
            runtime.release_reservation(&peer.player)
        );
        server
            .active
            .lock()
            .expect("owner registry")
            .forget_idle(uid);
        return result;
    }
    let lane = lane.expect("activated reservation");
    let previous = server
        .active
        .lock()
        .expect("owner registry")
        .by_uid
        .get_mut(&uid)
        .expect("reserved owner")
        .active
        .replace(peer.clone());
    if let Some(old) = &previous {
        old.disconnect();
    }
    let writer_close = peer.closed.clone();
    let writer_authority = peer.mod_authority.clone();
    let close = writer_close.subscribe();
    let pump = tokio::spawn(async move {
        let result = writer(w, outgoing, close, WRITE_TIMEOUT).await;
        if !writer_close.send_replace(true) {
            if let Some(authority) = writer_authority.get() {
                authority.invalidate();
            }
        }
        result
    });
    let verified = peer.send(
        auth::VERIFY_RSP,
        packet_id,
        auth::verified_channel(&peer.player, channel),
    );
    // The successful replacement owns cleanup of the previous session. The
    // retired reader sees a different owner and cannot clean it a second time.
    if let Some(old) = previous {
        runtime.disconnected(&old).await;
    }
    drop(handoff);
    let result = match verified {
        Ok(()) => {
            gameplay(
                runtime.as_ref(),
                &server,
                &lane,
                &mut peer,
                &mut reader,
                shutdown,
                Instant::now() + HELLO,
            )
            .await
        }
        Err(e) => Err(e),
    };
    peer.disconnect();
    let _release = lane.lock().await;
    let owned = {
        let mut registry = server.active.lock().expect("owner registry");
        registry
            .by_uid
            .get_mut(&uid)
            .and_then(|o| {
                if o.active
                    .as_ref()
                    .is_some_and(|p| p.generation == generation)
                {
                    o.active.take()
                } else {
                    None
                }
            })
            .is_some()
    };
    if owned {
        runtime.disconnected(&peer).await;
    }
    server
        .active
        .lock()
        .expect("owner registry")
        .forget_idle(uid);
    drop(_release);
    drop(lane);
    // The writer owns its bounded final batch, never live game authority.
    // Drain it only after cleanup and ticket release have finished.
    let _ = pump.await;
    result
}
