use super::*;
use sqlx::PgPool;
use tokio::sync::{mpsc, oneshot};
use unicode_normalization::UnicodeNormalization;

mod policy;
mod receipts;
#[cfg(test)]
mod text_tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Stream {
    pub(super) kind: i32,
    pub(super) room: i64,
    pub(super) sub: i64,
}
impl Stream {
    /// Keep the native channel in room. Legacy nearby rows with subroom 0
    /// mixed multiple maps and cannot safely be replayed into any one scene.
    pub(super) fn nearby((scene, channel): Key) -> Self {
        Self {
            kind: 0,
            room: i64::from(channel),
            sub: i64::from(scene),
        }
    }
    pub(super) fn world(channel: u32) -> Self {
        Self {
            kind: 1,
            room: i64::from(channel),
            sub: 0,
        }
    }
}
pub(super) struct Saved {
    pub(super) stream: Stream,
    pub(super) status: i32,
    pub(super) seq: Option<u64>,
    pub(super) message: pb::ChatMsgData,
}
struct Append {
    stream: Stream,
    peer: Peer,
    target: u32,
    message: pb::ChatMsgData,
    delivery: Delivery,
}
enum Delivery {
    Native {
        result: oneshot::Sender<anyhow::Result<Saved>>,
        published: oneshot::Receiver<()>,
    },
    Extension(receipts::ExtensionAppend),
}
enum Command {
    Send(Append),
    Extension(Append),
    Reserve(oneshot::Sender<()>, oneshot::Receiver<()>),
}
enum Publication {
    Message(Append, anyhow::Result<(i32, Option<u64>)>),
    Extension(Append, receipts::Outcome),
    Barrier(
        oneshot::Sender<()>,
        oneshot::Receiver<()>,
        oneshot::Sender<()>,
    ),
}
pub struct ChatStore {
    db: PgPool,
    lanes: Vec<mpsc::Sender<Command>>,
    publishers: Vec<mpsc::Sender<Publication>>,
}

fn clean_native(mut text: String) -> Option<String> {
    // TextMeshPro can insert one submit line ending at the current caret.
    if let Some(at) = text.find(['\r', '\n']) {
        let width = if text[at..].starts_with("\r\n") { 2 } else { 1 };
        text.replace_range(at..at + width, "");
        if text[at..].contains(['\r', '\n']) {
            return None;
        }
    }
    clean(&text)
}

fn clean(s: &str) -> Option<String> {
    let clean = s.trim().replace(['\u{200b}', '\u{feff}'], "");
    let clean: String = clean.nfc().collect();
    let lower = clean.to_ascii_lowercase();
    if clean.encode_utf16().count() > 180
        || clean.chars().any(char::is_control)
        || [
            "ofk_",
            "oft_",
            "ofp_",
            "ofh_",
            "bearer ",
            "authorization:",
            "login_token=",
            "access_token=",
        ]
        .iter()
        .any(|s| lower.contains(*s))
    {
        return None;
    }
    Some(clean.replace('<', "＜").replace('>', "＞"))
}

impl ChatStore {
    pub async fn open(db: PgPool) -> anyhow::Result<Self> {
        sqlx::raw_sql(include_str!("chat.sql")).execute(&db).await?;
        let mut lanes = Vec::new();
        let mut publishers = Vec::new();
        // Stream hashing preserves channel order. Database work and ordered
        // fanout have separate bounded queues; neither holds a room lock over I/O.
        for _ in 0..64 {
            let (tx, rx) = mpsc::channel::<Command>(128);
            let (publish, out) = mpsc::channel::<Publication>(128);
            publishers.push(publish.clone());
            tokio::spawn(Self::writer(db.clone(), rx, publish));
            tokio::spawn(Self::publisher(out));
            lanes.push(tx);
        }
        Ok(Self {
            db,
            lanes,
            publishers,
        })
    }
    pub fn queue_usage(&self) -> (usize, usize) {
        let input = self
            .lanes
            .iter()
            .map(|q| (q.max_capacity() - q.capacity(), q.max_capacity()));
        let output = self
            .publishers
            .iter()
            .map(|q| (q.max_capacity() - q.capacity(), q.max_capacity()));
        input
            .chain(output)
            .fold((0, 0), |(used, limit), (n, c)| (used + n, limit + c))
    }
    async fn publisher(mut incoming: mpsc::Receiver<Publication>) {
        while let Some(item) = incoming.recv().await {
            match item {
                Publication::Message(job, status) => {
                    let Delivery::Native { result, published } = job.delivery else { unreachable!() };
                    let _ = result.send(status.map(|(status, seq)| Saved {
                        stream: job.stream,
                        status,
                        seq,
                        message: job.message,
                    }));
                    let _ = published.await;
                }
                Publication::Extension(job, outcome) => {
                    receipts::publish(job, outcome);
                }
                Publication::Barrier(ready, finished, release) => {
                    let _ = ready.send(());
                    let _ = finished.await;
                    let _ = release.send(());
                }
            }
        }
    }
    async fn writer(db: PgPool, mut rx: mpsc::Receiver<Command>, out: mpsc::Sender<Publication>) {
        let mut pending = None;
        loop {
            let cmd = match pending.take() {
                Some(cmd) => cmd,
                None => match rx.recv().await {
                    Some(cmd) => cmd,
                    None => break,
                },
            };
            match cmd {
                Command::Reserve(ready, finished) => {
                    let (release, done) = oneshot::channel();
                    if out
                        .send(Publication::Barrier(ready, finished, release))
                        .await
                        .is_err()
                    {
                        break;
                    }
                    let _ = done.await;
                }
                Command::Extension(mut job) => {
                    let result = receipts::submit(&db, &mut job).await;
                    if out.send(Publication::Extension(job, result)).await.is_err() {
                        return;
                    }
                }
                Command::Send(first) => {
                    let mut jobs = vec![first];
                    // Take only already queued work. A lone message never pays a batch timer.
                    while jobs.len() < 32 {
                        match rx.try_recv() {
                            Ok(Command::Send(job)) => jobs.push(job),
                            Ok(barrier) => {
                                pending = Some(barrier);
                                break;
                            }
                            Err(_) => break,
                        }
                    }
                    let statuses = match Self::batch(&db, &mut jobs).await {
                        Ok(codes) => codes.into_iter().map(Ok).collect::<Vec<_>>(),
                        Err(e) => (0..jobs.len())
                            .map(|_| Err(anyhow::anyhow!("{e:#}")))
                            .collect(),
                    };
                    for (job, status) in jobs.into_iter().zip(statuses) {
                        if out.send(Publication::Message(job, status)).await.is_err() {
                            return;
                        }
                    }
                }
            }
        }
    }
    async fn batch(db: &PgPool, jobs: &mut [Append]) -> anyhow::Result<Vec<(i32, Option<u64>)>> {
        let mut tx = db.begin().await?;
        let authors = jobs
            .iter()
            .map(|j| i64::from(j.peer.player.uid))
            .collect::<Vec<_>>();
        // A role may also be active in another stripe. Acquire all author rows
        // in a common order before checking credentials and per-author cooldowns.
        let rows=sqlx::query_as::<_,(i64,i64,String,i64)>("SELECT uid,epoch,name,head FROM of_native_players WHERE uid=ANY($1) ORDER BY uid FOR NO KEY UPDATE")
            .bind(authors).fetch_all(&mut *tx).await?;
        let authors: HashMap<_, _> = rows
            .into_iter()
            .map(|(uid, epoch, name, head)| ((uid, epoch), (name, head)))
            .collect();
        let mut statuses = Vec::with_capacity(jobs.len());
        for job in jobs {
            if let Some((name, head)) =
                authors.get(&(i64::from(job.peer.player.uid), job.peer.player.epoch))
            {
                job.message.name.clone_from(name);
                job.message.head = *head as u32;
                let status=Self::append(&mut tx, job).await?;
                if status.0==1 && job.message.expression!=0{
                    let frames=crate::economy::prayer::record_one(&mut tx,i64::from(job.peer.player.uid),74,&[],1,Some(522001)).await?;
                    crate::economy::prayer::queue(&mut tx,&job.peer,frames).await?;
                }
                statuses.push(status);
            } else {
                statuses.push((2, None))
            }
        }
        tx.commit().await?;
        Ok(statuses)
    }
    async fn append(tx: &mut sqlx::PgConnection, job: &Append) -> sqlx::Result<(i32, Option<u64>)> {
        let uid = i64::from(job.peer.player.uid);
        let expression = job.message.expression;
        if expression != 0 && !emotes::unlocked(tx, uid, expression).await? {
            return Ok((pb::StatusCode::CfgNotFound as i32, None));
        }
        let st = job.stream;
        if st.kind == 2 {
            let found =
                sqlx::query_scalar::<_, i32>("SELECT 1 FROM of_native_players WHERE uid=$1")
                    .bind(i64::from(job.target))
                    .fetch_optional(&mut *tx)
                    .await?;
            if found.is_none() || uid == i64::from(job.target) {
                return Ok((11, None));
            }
            let blocked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_friends WHERE status=3 AND ((owner=$1 AND other_uid=$2) OR (owner=$2 AND other_uid=$1)))")
                .bind(uid).bind(i64::from(job.target)).fetch_one(&mut *tx).await?;
            if blocked {
                return Ok((790, None));
            }
        }
        let now = job.message.send_time;
        if let Some(status) = policy::check(tx,job).await? {
            return Ok((status,None));
        }
        let origin = match &job.delivery {
            Delivery::Native { .. } => "",
            Delivery::Extension(data) => data.module.as_str(),
        };
        let seq:i64=sqlx::query_scalar("INSERT INTO of_native_messages(kind,room,subroom,sender,sent,body,content,expression,origin_module) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) RETURNING seq")
            .bind(st.kind).bind(st.room).bind(st.sub).bind(uid).bind(now).bind(job.message.encode_to_vec())
            .bind(&job.message.text).bind(i64::from(expression)).bind(origin).fetch_one(&mut *tx).await?;
        if st.kind == 2 {
            for (a, b, seen) in [
                (uid, i64::from(job.target), seq),
                (i64::from(job.target), uid, 0),
            ] {
                sqlx::query("INSERT INTO of_native_chat_contacts VALUES($1,$2,$3,$4) ON CONFLICT(owner_uid,peer_uid) DO UPDATE SET latest=greatest(of_native_chat_contacts.latest,EXCLUDED.latest),seen=greatest(of_native_chat_contacts.seen,EXCLUDED.seen)")
                    .bind(a).bind(b).bind(seq).bind(seen).execute(&mut *tx).await?;
            }
        }
        sqlx::query("DELETE FROM of_native_messages WHERE seq IN (SELECT seq FROM of_native_messages WHERE kind=$1 AND room=$2 AND subroom=$3 ORDER BY seq DESC OFFSET 100)")
            .bind(st.kind).bind(st.room).bind(st.sub).execute(&mut *tx).await?;
        Ok((1, Some(seq as u64)))
    }
    pub(super) fn stream(scene: &Scene, peer: &Peer, kind: i32, target: u32) -> io::Result<Stream> {
        let entry = scene.entry(peer)?;
        let cursor = entry.cursor.lock().unwrap();
        let uid = i64::from(peer.player.uid);
        let target = i64::from(target);
        Ok(match kind {
            0 => Stream::nearby(cursor.location.as_ref().ok_or_else(gone)?.0),
            1 => Stream::world(cursor.world),
            _ => Stream {
                kind,
                room: uid.min(target),
                sub: uid.max(target),
            },
        })
    }
    async fn history(&self, st: Stream) -> anyhow::Result<Vec<(i64, pb::ChatMsgData)>> {
        let rows:Vec<(i64,Vec<u8>)>=sqlx::query_as("SELECT seq,body FROM of_native_messages WHERE kind=$1 AND room=$2 AND subroom=$3 ORDER BY seq DESC LIMIT 100")
            .bind(st.kind).bind(st.room).bind(st.sub).fetch_all(&self.db).await?;
        rows.into_iter()
            .map(|(seq, body)| {
                let mut message = pb::ChatMsgData::decode(body.as_slice())?;
                emotes::display(&mut message);
                Ok((seq, message))
            })
            .collect()
    }
    fn lane(&self, st: Stream) -> &mpsc::Sender<Command> {
        let idx =
            (st.room.wrapping_mul(31) ^ st.sub ^ i64::from(st.kind)) as usize % self.lanes.len();
        &self.lanes[idx]
    }
    pub(super) async fn enqueue(
        &self,
        scene: &Scene,
        peer: &Peer,
        kind: i32,
        target: u32,
        text: String,
        expression: u32,
    ) -> anyhow::Result<(
        oneshot::Receiver<anyhow::Result<Saved>>,
        oneshot::Sender<()>,
    )> {
        let stream = Self::stream(scene, peer, kind, target)?;
        let (reply, pending) = oneshot::channel();
        let (permit, published) = oneshot::channel();
        self.lane(stream)
            .send(Command::Send(Append {
                stream,
                peer: peer.clone(),
                target,
                message: pb::ChatMsgData {
                    player_id: peer.player.uid,
                    text,
                    expression,
                    send_time: millis(),
                    ..Default::default()
                },
                delivery: Delivery::Native { result: reply, published },
            }))
            .await
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok((pending, permit))
    }
    pub async fn sync_public(&self, scene: &Scene, peer: &Peer, kind: i32) -> anyhow::Result<()> {
        let st = Self::stream(scene, peer, kind, 0)?;
        let group = scene.chat_group(st);
        if group.lock().unwrap().restored {
            return Ok(());
        }
        let (ready, turn) = oneshot::channel();
        let (permit, finished) = oneshot::channel();
        self.lane(st)
            .send(Command::Reserve(ready, finished))
            .await
            .map_err(|_| gone())?;
        turn.await?;
        if group.lock().unwrap().restored {
            return Ok(());
        }
        let stored = self
            .history(st)
            .await?
            .into_iter()
            .rev()
            .map(|(_, m)| m)
            .collect();
        group.lock().unwrap().restore_history(kind, stored)?;
        drop(permit);
        Ok(())
    }
    pub(crate) async fn mod_chat_history(
        &self,
        scene: &Scene,
        peer: &Peer,
        consent: u64,
        scope: ModScope,
    ) -> Result<(ModFeed, Vec<of_mod_protocol::extension::PublicChatCommitted>), of_mod_protocol::extension::Failure> {
        use crate::mod_extension::failure;
        use of_mod_protocol::extension::ErrorCode;
        let stream = scope
            .key
            .chat_stream()
            .ok_or_else(|| failure(ErrorCode::InvalidArgument))?;
        let (ready, turn) = oneshot::channel();
        let (_permit, finished) = oneshot::channel();
        self.lane(stream).try_send(Command::Reserve(ready, finished))
            .map_err(|_| failure(ErrorCode::Overloaded))?;
        turn.await.map_err(|_| failure(ErrorCode::Unavailable))?;
        scene.mod_chat_feed(peer, consent, scope, None)?;
        let rows: Vec<(i64, Vec<u8>, String)> = sqlx::query_as(
            "SELECT seq,body,origin_module FROM of_native_messages
            WHERE kind=$1 AND room=$2 AND subroom=$3 ORDER BY seq DESC LIMIT 100",
        ).bind(stream.kind).bind(stream.room).bind(stream.sub).fetch_all(&self.db).await
            .map_err(|_| failure(ErrorCode::Unavailable))?;
        let feed = scene.mod_chat_feed(peer, consent, scope, None)?;
        let rows = rows.into_iter().rev().map(|(seq, bytes, origin)| {
            let mut msg = pb::ChatMsgData::decode(bytes.as_slice()).map_err(|_| failure(ErrorCode::Unavailable))?;
            emotes::display(&mut msg);
            Ok(mod_view::committed(stream, seq as u64, &msg, origin))
        }).collect::<Result<_, _>>()?;
        Ok((feed, rows))
    }
    /// Restore retained transcripts and unread DM indicators after native scene initialization.
    pub async fn sync(&self, scene: &Scene, peer: &Peer) -> anyhow::Result<()> {
        self.sync_public(scene, peer, 0).await?;
        self.sync_public(scene, peer, 1).await?;
        let rows:Vec<(i64,String,i64,bool)>=sqlx::query_as("SELECT p.uid,p.name,p.head,c.latest>c.seen FROM of_native_chat_contacts c JOIN of_native_players p ON p.uid=c.peer_uid WHERE c.owner_uid=$1 ORDER BY c.latest DESC LIMIT 100")
            .bind(i64::from(peer.player.uid)).fetch_all(&self.db).await?;
        if !rows.is_empty() {
            let contacts = rows
                .into_iter()
                .map(|(uid, name, head, is_new_msg)| pb::PrivateChatOffline {
                    player_id: uid as u32,
                    name,
                    head: head as u32,
                    is_new_msg,
                    ..Default::default()
                })
                .collect();
            peer.send(
                2012,
                0,
                wire(pb::PrivateChatOfflineNotice {
                    status: 1,
                    offline_msg: contacts,
                }),
            )?;
        }
        Ok(())
    }
    pub async fn handle(
        &self,
        scene: &Scene,
        peer: &Peer,
        packet: &Packet,
    ) -> anyhow::Result<bool> {
        if packet.msg_id == 1930 {
            let channel = pb::ChangeChatChannelReq::decode(packet.body.clone())?.channel_id;
            if world_channel(channel) {
                scene.entry(peer)?;
                let affected = sqlx::query(
                    "UPDATE of_native_players SET world_chat=$3 WHERE uid=$1 AND epoch=$2",
                )
                .bind(i64::from(peer.player.uid))
                .bind(peer.player.epoch)
                .bind(channel as i32)
                .execute(&self.db)
                .await?;
                if affected.rows_affected() == 0 {
                    return Err(gone().into());
                }
            }
            scene.chat_switch(peer, channel, packet.packet_id)?;
            if world_channel(channel) {
                self.sync_public(scene, peer, 1).await?
            }
            return Ok(true);
        }
        if packet.msg_id == 2013 {
            let target = pb::PrivateChatMsgRecordReq::decode(packet.body.clone())?.target_player_id;
            let stream = Self::stream(scene, peer, 2, target)?;
            let exists =
                sqlx::query_scalar::<_, i32>("SELECT 1 FROM of_native_players WHERE uid=$1")
                    .bind(i64::from(target))
                    .fetch_optional(&self.db)
                    .await?
                    .is_some();
            let status = if exists && target != peer.player.uid {
                1
            } else {
                11
            };
            let mut messages = Vec::new();
            if status == 1 {
                let rows = self.history(stream).await?;
                if let Some((latest, _)) = rows.first() {
                    sqlx::query("UPDATE of_native_chat_contacts SET seen=greatest(seen,$3) WHERE owner_uid=$1 AND peer_uid=$2")
                        .bind(i64::from(peer.player.uid)).bind(i64::from(target)).bind(latest).execute(&self.db).await?;
                }
                messages = rows.into_iter().map(|(_, m)| m).collect();
            }
            peer.send(
                2014,
                packet.packet_id,
                wire(pb::PrivateChatMsgRecordRsp {
                    status,
                    msg_record: messages,
                }),
            )?;
            return Ok(true);
        }
        if packet.msg_id != 1933 {
            return Ok(false);
        }
        let req = pb::SendChatMsgReq::decode(packet.body.clone())?;
        if req.text.starts_with("/collapse") && crate::multiplayer::service()?.collapse_command(&self.db,scene,peer,&req,packet.packet_id).await? {return Ok(true)}
        let reject = |status| {
            peer.send(
                1934,
                packet.packet_id,
                wire(pb::SendChatMsgRsp {
                    status,
                    ..Default::default()
                }),
            )
        };
        if !peer.moderation.native_admitted() {
            reject(pb::StatusCode::RequestsTooFrequent as i32)?;
            return Ok(true);
        }
        // A caret line break must not turn ordinary text into an apparent command.
        let was_command = req.text.starts_with("/gm") || req.text.starts_with("/collapse");
        let Some(text) = clean_native(req.text).filter(|text| req.expression != 0 || !text.is_empty()) else {
            reject(3)?;
            return Ok(true);
        };
        if !(0..=2).contains(&req.r#type) ||
            (!was_command &&
             (text.starts_with("/gm") || text.starts_with("/collapse"))) {
            reject(3)?;
            return Ok(true);
        }
        // Capture scope before storage. Only committed native public chat is eligible.
        let share = scene.partners.capture(scene, peer, req.r#type, req.expression, &text);
        let (rx, ack) = self
            .enqueue(scene, peer, req.r#type, req.player_id, text, req.expression)
            .await?;
        let saved = rx.await??;
        if saved.status == 1 {
            let stream = saved.stream;
            scene.publish_saved_chat(peer, packet.packet_id, req.player_id, saved)?;
            if let Some(event) = share {
                scene.partners.committed(event, stream);
            }
        } else {
            reject(saved.status)?;
        }
        let _ = ack.send(());
        Ok(true)
    }
}
