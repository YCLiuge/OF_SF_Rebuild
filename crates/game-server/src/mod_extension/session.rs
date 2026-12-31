use super::*;
use crate::{
    runtime::Runtime,
    scene::{ModFeed, ModKey, ModScope},
};
use hmac::{Hmac, Mac};
use p::{
    client_frame::Body as Request,
    reply::Result as Reply,
    server_frame::Body as Frame,
    stream_event::{Body as Event, Target},
    PublicChatKind,
};
use sha2::Sha256;
use std::{
    collections::HashSet,
    os::windows::io::{AsRawHandle, RawHandle},
    sync::Arc,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{mpsc, watch},
    task::JoinSet,
    time::timeout,
};

mod private_emoji;

type ResultReply = Result<Reply, Failure>;
const MAX_FRAME: usize = 256 * 1024;
const MAX_REQUESTS: usize = 32;
const MAX_BINDINGS: usize = 16_384;
const MAX_FEEDS: usize = 256;
const MAX_MEMBERS_PER_PART: usize = 12_000;
const MAX_SNAPSHOT_BYTES: usize = 2 * 1024 * 1024;
const MAX_PARTS: usize = 8;

struct Binding {
    ticket: Ticket,
    scopes: Vec<p::PublicChatSendScope>,
}

enum Authorization {
    PublicChat(u64),
    PrivateEmoji(private_emoji::Pair),
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum WatchKind {
    Room,
    Chat(PublicChatKind),
}

impl WatchKind {
    fn capability(self) -> Capability {
        match self {
            Self::Room => Capability::SceneMembersWatch,
            Self::Chat(_) => Capability::ChatPublicWatch,
        }
    }
    fn kind(self) -> PublicChatKind {
        match self {
            Self::Room => PublicChatKind::Unspecified,
            Self::Chat(kind) => kind,
        }
    }
}

#[derive(Clone, Copy)]
struct Watch {
    binding: u64,
    kind: WatchKind,
    scope: ModScope,
}

struct Feed {
    id: u64,
    generation: u64,
    sent: u64,
    watches: HashSet<u64>,
}

struct State<'a, W> {
    runtime: &'a Arc<Runtime>,
    service: &'a Extension,
    output: W,
    next: u64,
    bindings: HashMap<u64, Binding>,
    roles: HashMap<(u32, u64), u64>,
    watches: HashMap<u64, Watch>,
    watch_keys: HashMap<(u64, PublicChatKind), u64>,
    feeds: HashMap<ModKey, Feed>,
    commands: JoinSet<(u64, Authorization, ResultReply)>,
    access_version: u64,
}

struct ReaderGuard(tokio::task::AbortHandle);

impl Drop for ReaderGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn invalid_data() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

async fn receive(r: &mut (impl AsyncRead + Unpin)) -> io::Result<p::ClientFrame> {
    let size = r.read_u32().await? as usize;
    if !(1..=MAX_FRAME).contains(&size) {
        return Err(invalid_data());
    }
    let mut data = vec![0; size];
    r.read_exact(&mut data).await?;
    p::ClientFrame::decode(data.as_slice()).map_err(|_| invalid_data())
}

async fn send(w: &mut (impl AsyncWrite + Unpin), frame: Frame) -> io::Result<()> {
    let content = p::ServerFrame { body: Some(frame) }.encode_to_vec();
    if content.len() > MAX_FRAME {
        return Err(invalid_data());
    }
    let mut packet = Vec::with_capacity(4 + content.len());
    packet.extend_from_slice(&(content.len() as u32).to_be_bytes());
    packet.extend(content);
    timeout(Duration::from_secs(2), w.write_all(&packet))
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}

fn reply(request_id: u64, result: ResultReply) -> Frame {
    Frame::Reply(p::Reply {
        request_id,
        result: Some(result.unwrap_or_else(Reply::Failure)),
    })
}

fn event(target: Target, sequence: u64, body: Event) -> Frame {
    Frame::Event(p::StreamEvent {
        target: Some(target),
        sequence,
        body: Some(body),
    })
}

pub(super) async fn run(
    runtime: Arc<Runtime>,
    mut conn: impl AsyncRead + AsyncWrite + AsRawHandle + Unpin + Send + 'static,
    authorize: impl FnOnce(RawHandle) -> io::Result<()> + Send,
    mut stop: watch::Receiver<bool>,
) -> io::Result<()> {
    let service = runtime
        .mod_extension
        .as_ref()
        .expect("extension configured");
    let first = timeout(Duration::from_secs(3), receive(&mut conn))
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
    let mut last = first.request_id;
    let Some(Request::Hello(hello)) = first.body else {
        return Err(invalid_data());
    };
    if last == 0 {
        return Err(invalid_data());
    }
    authorize(conn.as_raw_handle())?;
    let (mut input, mut output) = tokio::io::split(conn);
    let result = if hello.major_version != 1 {
        Err(failure(ErrorCode::VersionUnsupported))
    } else if !valid_id(&hello.expected_realm_id) {
        Err(failure(ErrorCode::InvalidArgument))
    } else if hello.expected_realm_id != service.config.realm {
        Err(failure(ErrorCode::PermissionDenied))
    } else {
        Ok(Reply::Welcome(p::Welcome {
            major_version: 1,
            realm_id: service.config.realm.clone(),
            module_id: service.config.module.clone(),
            allowed: capabilities(service.config.allowed),
        }))
    };
    let refused = result.is_err();
    send(&mut output, reply(last, result)).await?;
    if refused {
        return Ok(());
    }
    let (tx, mut rx) = mpsc::channel(MAX_REQUESTS);
    let reader = tokio::spawn(async move {
        loop {
            let frame = receive(&mut input).await?;
            if frame.request_id <= last {
                return Err(invalid_data());
            }
            last = frame.request_id;
            if tx.send(frame).await.is_err() {
                return Ok(());
            }
        }
    });
    let _reader_guard = ReaderGuard(reader.abort_handle());
    let mut state = State {
        runtime: &runtime,
        service,
        output,
        next: 1,
        bindings: HashMap::new(),
        roles: HashMap::new(),
        watches: HashMap::new(),
        watch_keys: HashMap::new(),
        feeds: HashMap::new(),
        commands: JoinSet::new(),
        access_version: 0,
    };
    // Finish journal drains even if several change notifications were coalesced.
    let mut poll = tokio::time::interval(Duration::from_millis(250));
    // A scan drains pending journal entries, not one unit per timer tick.
    // Do not run a burst of redundant scans when a socket becomes writable.
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let result = async {
        loop {
            tokio::select! {
                _ = stop.changed() => return Ok(()),
                    _ = poll.tick() => {
                        state.prune_access().await?;
                        state.flush().await?;
                    }
                _ = runtime.scene.mod_notification() => state.flush().await?,
                frame = rx.recv() => {
                    let Some(frame) = frame else { return Ok(()) };
                    state.handle(frame).await?;
                }
                Some(finished) = state.commands.join_next(), if !state.commands.is_empty() => {
                    let (id, authorization, result) = finished.map_err(io::Error::other)?;
                    let result = match authorization {
                        Authorization::PublicChat(binding) => state.binding(binding).and_then(|bound| {
                            let ticket = &bound.ticket;
                            runtime.scene.with_mod_role(&ticket.peer, ticket.consent, Capability::ChatPublicSend, |_| result)
                        }),
                        Authorization::PrivateEmoji(pair) => result.and_then(|reply| {
                            pair.recheck(&state)?;
                            Ok(reply)
                        }),
                    };
                    state.write(reply(id, result)).await?;
                }
            }
        }
    }.await;
    reader.abort();
    let _ = reader.await;
    result
}

impl<W: AsyncWrite + Unpin> State<'_, W> {
    fn id(&mut self) -> u64 {
        let id = self.next;
        self.next += 1;
        id
    }

    async fn write(&mut self, message: Frame) -> io::Result<()> {
        send(&mut self.output, message).await
    }

    fn binding(&self, id: u64) -> Result<&Binding, Failure> {
        if id == 0 {
            return Err(failure(ErrorCode::InvalidArgument));
        }
        self.bindings
            .get(&id)
            .ok_or_else(|| failure(ErrorCode::BindRequired))
    }

    fn scope(&self, id: u64, kind: WatchKind) -> Result<ModScope, Failure> {
        let ticket = &self.binding(id)?.ticket;
        self.runtime
            .scene
            .with_mod_role(&ticket.peer, ticket.consent, kind.capability(), |role| {
                role.scope(kind.capability(), kind.kind())
                    .ok_or_else(|| failure(ErrorCode::ScopeChanged))
            })
    }

    fn watch_scope(&self, watch: Watch) -> Result<(), Failure> {
        if self.scope(watch.binding, watch.kind)? != watch.scope {
            return Err(failure(ErrorCode::ScopeChanged));
        }
        Ok(())
    }

    async fn handle(&mut self, frame: p::ClientFrame) -> io::Result<()> {
        let id = frame.request_id;
        let invalid = || Err(failure(ErrorCode::InvalidArgument));
        let response = match frame.body {
            Some(Request::SendPublicChat(req)) => match self.begin_chat(id, req) {
                Ok(()) => return Ok(()),
                Err(e) => Err(e),
            },
            Some(Request::CheckPrivateEmoji(req)) => match self.begin_private_emoji(id, req) {
                Ok(()) => return Ok(()),
                Err(e) => Err(e),
            },
            Some(Request::CheckRelaySpeech(req)) => self.check_relay_speech(req),
            Some(Request::WatchRoom(req)) => {
                return self
                    .watch(id, req.binding_id, WatchKind::Room, req.resume)
                    .await
            }
            Some(Request::WatchPublicChat(req)) => match PublicChatKind::try_from(req.kind) {
                Ok(kind @ (PublicChatKind::Nearby | PublicChatKind::World)) => {
                    return self
                        .watch(id, req.binding_id, WatchKind::Chat(kind), req.resume)
                        .await;
                }
                _ => invalid(),
            },
            Some(Request::BindRole(req)) => self.bind(req).await?,
            Some(Request::CancelWatch(req)) => {
                if self.remove_watch(req.watch_id).is_some() {
                    Ok(Reply::Cancelled(p::Cancelled {}))
                } else {
                    invalid()
                }
            }
            Some(Request::Ping(_)) => Ok(Reply::Pong(p::Pong {})),
            _ => invalid(),
        };
        self.write(reply(id, response)).await
    }

    async fn bind(&mut self, req: p::BindRole) -> io::Result<ResultReply> {
        let (ticket, scopes) = match self.service.bind(&self.runtime.scene, &req.ticket) {
            Ok(binding) => binding,
            Err(e) => return Ok(Err(e)),
        };
        if let Some(old) = self.roles.get(&ticket.role()).copied() {
            self.end_binding(old, failure(ErrorCode::BindRequired))
                .await?;
        }
        if self.bindings.len() >= MAX_BINDINGS {
            return Ok(Err(failure(ErrorCode::StreamLimit)));
        }
        let id = self.id();
        let role_uid = ticket.peer.player.uid;
        let allowed = capabilities(ticket.capabilities);
        let scopes = match self.runtime.scene.with_mod_role(
            &ticket.peer,
            ticket.consent,
            Capability::RoleBind,
            |role| Ok(role.scopes()),
        ) {
            Ok(current) if current != scopes => current,
            Ok(_) => scopes,
            Err(e) => return Ok(Err(e)),
        };
        self.roles.insert(ticket.role(), id);
        self.bindings.insert(
            id,
            Binding {
                ticket,
                scopes: scopes.clone(),
            },
        );
        Ok(Ok(Reply::RoleBinding(p::RoleBinding {
            binding_id: id,
            role_uid,
            wire_uid: crate::identities::wire_id(role_uid),
            allowed,
            public_chat_send_scopes: scopes,
        })))
    }

    fn begin_chat(&mut self, id: u64, req: p::SendPublicChat) -> Result<(), Failure> {
        if self.commands.len() >= MAX_REQUESTS {
            return Err(failure(ErrorCode::Overloaded));
        }
        let binding = req.binding_id;
        let ticket = &self.binding(binding)?.ticket;
        let pending = self.runtime.chat.submit_extension(
            self.runtime.scene.clone(),
            &ticket.peer,
            ticket.consent,
            &self.service.config.realm,
            &self.service.config.module,
            req,
        )?;
        self.commands.spawn(async move {
            let result = pending
                .await
                .unwrap_or_else(|_| Err(failure(ErrorCode::Unavailable)))
                .map(Reply::ChatReceipt);
            (id, Authorization::PublicChat(binding), result)
        });
        Ok(())
    }

    async fn end_binding(&mut self, id: u64, ended: Failure) -> io::Result<()> {
        let Some(binding) = self.bindings.remove(&id) else {
            return Ok(());
        };
        self.roles.remove(&binding.ticket.role());
        self.write(Frame::BindingScopeUpdate(p::BindingScopeUpdate {
            binding_id: id,
            public_chat_send_scopes: Vec::new(),
            ended: Some(ended.clone()),
        }))
        .await?;
        for kind in [
            PublicChatKind::Unspecified,
            PublicChatKind::Nearby,
            PublicChatKind::World,
        ] {
            if let Some(watch) = self.watch_keys.get(&(id, kind)).copied() {
                self.end_watch(watch, ended.clone()).await?;
            }
        }
        Ok(())
    }

    fn remove_watch(&mut self, id: u64) -> Option<Watch> {
        let watch = self.watches.remove(&id)?;
        self.watch_keys.remove(&(watch.binding, watch.kind.kind()));
        if let Some(feed) = self.feeds.get_mut(&watch.scope.key) {
            feed.watches.remove(&id);
            if feed.watches.is_empty() {
                self.feeds.remove(&watch.scope.key);
            }
        }
        Some(watch)
    }

    async fn end_watch(&mut self, id: u64, ended: Failure) -> io::Result<()> {
        if self.remove_watch(id).is_some() {
            self.write(event(Target::WatchId(id), 0, Event::Ended(ended)))
                .await?;
        }
        Ok(())
    }

    async fn end_feed(&mut self, key: ModKey, ended: Failure) -> io::Result<()> {
        if let Some(feed) = self.feeds.remove(&key) {
            for id in feed.watches {
                self.remove_watch(id);
            }
            self.write(event(Target::FeedId(feed.id), 0, Event::Ended(ended)))
                .await?;
        }
        Ok(())
    }

    async fn prune(&mut self) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let version = self.runtime.scene.mod_access_version();
            if self.access_version == version {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.prune_access().await?;
            self.access_version = version;
        }
    }

    async fn prune_access(&mut self) -> io::Result<()> {
        let ids: Vec<_> = self.bindings.keys().copied().collect();
        for id in ids {
            let binding = &self.bindings[&id];
            let ticket = &binding.ticket;
            match self.runtime.scene.with_mod_role(
                &ticket.peer,
                ticket.consent,
                Capability::RoleBind,
                |role| Ok(role.scopes()),
            ) {
                Ok(scopes) if scopes == binding.scopes => {}
                Ok(scopes) => {
                    self.bindings.get_mut(&id).expect("live binding").scopes = scopes.clone();
                    self.write(Frame::BindingScopeUpdate(p::BindingScopeUpdate {
                        binding_id: id,
                        public_chat_send_scopes: scopes,
                        ended: None,
                    }))
                    .await?;
                }
                Err(e) => self.end_binding(id, e).await?,
            }
        }
        let stale: Vec<_> = self
            .watches
            .iter()
            .filter_map(|(&id, &watch)| self.watch_scope(watch).err().map(|e| (id, e)))
            .collect();
        for (id, e) in stale {
            self.end_watch(id, e).await?;
        }
        Ok(())
    }

    fn journal(&self, watch: Watch, after: Option<(u64, u64)>) -> Result<ModFeed, Failure> {
        let ticket = &self.binding(watch.binding)?.ticket;
        match watch.kind {
            WatchKind::Room => self
                .runtime
                .scene
                .mod_room_feed(&ticket.peer, ticket.consent, watch.scope, after, false)
                .map(|(feed, _)| feed),
            WatchKind::Chat(_) => {
                self.runtime
                    .scene
                    .mod_chat_feed(&ticket.peer, ticket.consent, watch.scope, after)
            }
        }
    }

    async fn flush_feed(&mut self, key: ModKey) -> io::Result<()> {
        for _ in 0..MAX_PARTS {
            let Some(feed) = self.feeds.get(&key) else {
                return Ok(());
            };
            let id = feed.id;
            let after = (feed.generation, feed.sent);
            let Some(&watch_id) = feed.watches.iter().next() else {
                return Ok(());
            };
            let journal = match self.journal(self.watches[&watch_id], Some(after)) {
                Ok(value) => value,
                Err(e)
                    if matches!(
                        ErrorCode::try_from(e.code),
                        Ok(ErrorCode::BindRequired | ErrorCode::ScopeChanged)
                    ) =>
                {
                    self.end_watch(watch_id, e).await?;
                    continue;
                }
                Err(e) => return self.end_feed(key, e).await,
            };
            if journal.updates.is_empty() {
                return Ok(());
            }
            for (sequence, item) in journal.updates {
                // Recheck subscriptions at the handoff to the pipe, after any
                // previous pipe write that could have blocked on the host.
                self.prune().await?;
                if self.feeds.get(&key).is_none_or(|f| f.id != id) {
                    return Ok(());
                }
                self.write(event(Target::FeedId(id), sequence, item))
                    .await?;
                self.feeds.get_mut(&key).expect("live feed").sent = sequence;
            }
        }
        Ok(())
    }

    async fn flush(&mut self) -> io::Result<()> {
        self.prune().await?;
        let keys: Vec<_> = self.feeds.keys().copied().collect();
        for key in keys {
            self.flush_feed(key).await?;
        }
        Ok(())
    }

    fn grant(&self, ticket: &Ticket, scope: ModScope, generation: u64) -> Vec<u8> {
        let mut signer =
            Hmac::<Sha256>::new_from_slice(&self.service.resume_key).expect("valid key");
        signer.update(self.service.config.realm.as_bytes());
        signer.update(b"\0");
        signer.update(self.service.config.module.as_bytes());
        signer.update(b"\0");
        signer.update(&ticket.peer.player.uid.to_be_bytes());
        signer.update(&ticket.peer.generation.to_be_bytes());
        signer.update(&ticket.peer.player.epoch.to_be_bytes());
        signer.update(&ticket.consent.to_be_bytes());
        signer.update(&scope.access.to_be_bytes());
        signer.update(&generation.to_be_bytes());
        match scope.key {
            ModKey::Room(scene, channel) => {
                signer.update(&[1]);
                signer.update(&scene.to_be_bytes());
                signer.update(&channel.to_be_bytes());
            }
            ModKey::Nearby(scene, id) => {
                signer.update(&[2]);
                signer.update(&scene.to_be_bytes());
                signer.update(&id.to_be_bytes());
            }
            ModKey::World(id) => {
                signer.update(&[3]);
                signer.update(&id.to_be_bytes());
            }
        }
        signer.finalize().into_bytes().to_vec()
    }

    fn resume(
        &self,
        watch: Watch,
        resume: Option<p::Resume>,
    ) -> Result<Option<(u64, u64)>, Failure> {
        let Some(resume) = resume else {
            return Ok(None);
        };
        if resume.grant.is_empty() || resume.grant.len() > 256 || resume.stream_generation == 0 {
            return Err(failure(ErrorCode::InvalidArgument));
        }
        let ticket = &self.binding(watch.binding)?.ticket;
        let expected = self.grant(ticket, watch.scope, resume.stream_generation);
        if expected.len() != resume.grant.len()
            || !bool::from(subtle::ConstantTimeEq::ct_eq(
                expected.as_slice(),
                resume.grant.as_slice(),
            ))
        {
            return Err(failure(ErrorCode::ResumeRequired));
        }
        Ok(Some((resume.stream_generation, resume.after_sequence)))
    }

    async fn watch(
        &mut self,
        request: u64,
        binding: u64,
        kind: WatchKind,
        resume: Option<p::Resume>,
    ) -> io::Result<()> {
        let scope = match self.scope(binding, kind) {
            Ok(scope) => scope,
            Err(e) => return self.write(reply(request, Err(e))).await,
        };
        if self.watch_keys.contains_key(&(binding, kind.kind()))
            || (!self.feeds.contains_key(&scope.key) && self.feeds.len() >= MAX_FEEDS)
        {
            return self
                .write(reply(request, Err(failure(ErrorCode::StreamLimit))))
                .await;
        }
        let watch = Watch {
            binding,
            kind,
            scope,
        };
        let after = match self.resume(watch, resume) {
            Ok(after) => after,
            Err(e) => return self.write(reply(request, Err(e))).await,
        };
        if self.feeds.contains_key(&scope.key) {
            self.flush_feed(scope.key).await?;
        }
        let opening = self.opening(watch, after).await;
        let (feed_id, journal, snapshot) = match opening {
            Ok(opening) => opening,
            Err(e) => return self.write(reply(request, Err(e))).await,
        };
        let checkpoint = p::Resume {
            grant: self.grant(&self.bindings[&binding].ticket, scope, journal.generation),
            after_sequence: after.map_or(journal.sequence, |(_, seq)| seq),
            stream_generation: journal.generation,
        };
        let id = self.id();
        let initial =
            Self::prepare_watch(scope, id, feed_id, checkpoint.clone(), snapshot, request);
        let (started, parts) = match initial {
            Ok(initial) => initial,
            Err(e) => return self.write(reply(request, Err(e))).await,
        };
        if let Err(e) = self.watch_scope(watch) {
            return self.write(reply(request, Err(e))).await;
        }
        self.feeds
            .entry(scope.key)
            .or_insert_with(|| Feed {
                id: feed_id,
                generation: checkpoint.stream_generation,
                sent: checkpoint.after_sequence,
                watches: HashSet::new(),
            })
            .watches
            .insert(id);
        self.watch_keys.insert((binding, kind.kind()), id);
        self.watches.insert(id, watch);
        self.write(reply(request, Ok(started))).await?;
        let snapshot_deadline = Instant::now() + Duration::from_secs(10);
        for part in parts {
            if Instant::now() >= snapshot_deadline {
                return self
                    .end_feed(scope.key, failure(ErrorCode::ResumeRequired))
                    .await;
            }
            if let Err(e) = self.watch_scope(watch) {
                return self.end_watch(id, e).await;
            }
            self.write(event(
                Target::FeedId(feed_id),
                0,
                Event::RoomSnapshotPart(part),
            ))
            .await?;
        }
        self.flush_feed(scope.key).await
    }

    async fn opening(
        &mut self,
        watch: Watch,
        after: Option<(u64, u64)>,
    ) -> Result<(u64, ModFeed, Snapshot), Failure> {
        if let Some(feed) = self.feeds.get(&watch.scope.key) {
            let mut journal = self.journal(watch, Some((feed.generation, feed.sent)))?;
            if after.is_some_and(|cursor| cursor != (feed.generation, feed.sent)) {
                return Err(failure(ErrorCode::ResumeRequired));
            }
            journal.sequence = feed.sent;
            return Ok((feed.id, journal, Snapshot::None));
        }
        let id = self.id();
        let ticket = &self.binding(watch.binding)?.ticket;
        let (feed, snapshot) = match (watch.kind, after) {
            (WatchKind::Room, _) => {
                let (journal, members) = self.runtime.scene.mod_room_feed(
                    &ticket.peer,
                    ticket.consent,
                    watch.scope,
                    after,
                    after.is_none(),
                )?;
                (journal, members.map_or(Snapshot::None, Snapshot::Room))
            }
            (WatchKind::Chat(_), Some(_)) => (self.journal(watch, after)?, Snapshot::None),
            (WatchKind::Chat(_), None) => {
                let (journal, messages) = timeout(
                    Duration::from_secs(10),
                    self.runtime.chat.mod_chat_history(
                        &self.runtime.scene,
                        &ticket.peer,
                        ticket.consent,
                        watch.scope,
                    ),
                )
                .await
                .map_err(|_| failure(ErrorCode::Unavailable))??;
                (journal, Snapshot::Chat(messages))
            }
        };
        Ok((id, feed, snapshot))
    }

    fn prepare_watch(
        scope: ModScope,
        watch_id: u64,
        feed_id: u64,
        checkpoint: p::Resume,
        snapshot: Snapshot,
        request: u64,
    ) -> Result<(Reply, Vec<p::RoomSnapshotPart>), Failure> {
        let mut parts = Vec::new();
        let size_failure = || failure(ErrorCode::SnapshotTooLarge);
        let result = match scope.key {
            ModKey::Room(scene_id, physical_channel_id) => {
                let mut started = p::RoomWatchStarted {
                    room: Some(p::RoomKey {
                        scene_id,
                        physical_channel_id,
                    }),
                    watch_id,
                    feed_id,
                    access_generation: scope.access,
                    checkpoint: Some(checkpoint),
                    ..Default::default()
                };
                if let Snapshot::Room(members) = snapshot {
                    started.snapshot = Some(p::RoomSnapshot { members });
                    let whole = p::ServerFrame {
                        body: Some(reply(request, Ok(Reply::RoomWatchStarted(started.clone())))),
                    }
                    .encoded_len();
                    if whole > MAX_FRAME {
                        let members = started.snapshot.take().expect("room snapshot").members;
                        started.snapshot_member_count = members.len() as u32;
                        // A member's largest possible encoded fields take fewer than 20 bytes.
                        for (ordinal, chunk) in members.chunks(MAX_MEMBERS_PER_PART).enumerate() {
                            parts.push(p::RoomSnapshotPart {
                                ordinal: ordinal as u32 + 1,
                                members: chunk.to_vec(),
                            });
                        }
                        if parts.len() > MAX_PARTS
                            || parts.iter().map(Message::encoded_len).sum::<usize>()
                                + started.encoded_len()
                                > MAX_SNAPSHOT_BYTES
                        {
                            return Err(size_failure());
                        }
                        started.snapshot_parts = parts.len() as u32;
                    }
                }
                Reply::RoomWatchStarted(started)
            }
            ModKey::Nearby(..) | ModKey::World(_) => Reply::ChatWatchStarted(p::ChatWatchStarted {
                watch_id,
                stream: scope.key.public_chat(),
                access_generation: scope.access,
                checkpoint: Some(checkpoint),
                feed_id,
                snapshot: match snapshot {
                    Snapshot::Chat(messages) => Some(p::PublicChatSnapshot { messages }),
                    _ => None,
                },
            }),
        };
        Ok((result, parts))
    }
}

enum Snapshot {
    None,
    Room(Vec<p::RoomMember>),
    Chat(Vec<p::PublicChatCommitted>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_room_snapshot_uses_ordered_complete_parts() {
        let scope = ModScope {
            key: ModKey::Room(9999, 1),
            access: 10,
        };
        let members: Vec<_> = (0..16_384)
            .map(|i| p::RoomMember {
                role_uid: u32::MAX - i,
                member_generation: u64::MAX - u64::from(i),
            })
            .collect();
        let (reply, parts) = State::<tokio::io::Sink>::prepare_watch(
            scope,
            10,
            20,
            p::Resume::default(),
            Snapshot::Room(members.clone()),
            1,
        )
        .unwrap();
        let Reply::RoomWatchStarted(started) = reply else {
            panic!("room snapshot reply expected")
        };
        assert_eq!(
            (started.snapshot_parts, started.snapshot_member_count),
            (2, 16_384)
        );
        assert!(started.snapshot.is_none());
        for (i, part) in parts.iter().enumerate() {
            let frame = p::ServerFrame {
                body: Some(event(
                    Target::FeedId(started.feed_id),
                    0,
                    Event::RoomSnapshotPart(part.clone()),
                )),
            };
            assert!(frame.encoded_len() <= MAX_FRAME);
            assert_eq!(part.ordinal, i as u32 + 1);
        }
        assert_eq!(
            parts
                .into_iter()
                .flat_map(|p| p.members)
                .collect::<Vec<_>>(),
            members
        );
    }
}
