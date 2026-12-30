use super::*;
use of_mod_protocol::extension::{
    ChatReceipt, ErrorCode, Failure, PublicChatKind, PublicChatStream, SendPublicChat,
};
use sha2::{Digest, Sha256};

const FENCE: i32 = 0x4f46_534d;
const WINDOW_MS: i64 = 5 * 60 * 1000;
const FUTURE_MS: i64 = 30 * 1000;
const DELETE_BATCH: i64 = 2000;
const DELETE_BATCHES_PER_SHARD: usize = 16;

pub(super) type Outcome = Result<(ChatReceipt, bool), Failure>;

pub(super) struct ExtensionAppend {
    pub(super) realm: String,
    pub(super) module: String,
    command: [u8; 16],
    issued_ms: i64,
    input: String,
    clean: Option<String>,
    access: i64,
    expected: PublicChatStream,
    scope_current: bool,
    scene: Arc<Scene>,
    result: oneshot::Sender<Result<ChatReceipt, Failure>>,
}

fn command(value: &[u8]) -> Option<([u8; 16], i64)> {
    let bytes: [u8; 16] = value.try_into().ok()?;
    if bytes[6] >> 4 != 7 || bytes[8] >> 6 != 2 {
        return None;
    }
    let mut time = [0; 8];
    time[2..].copy_from_slice(&bytes[..6]);
    Some((bytes, i64::from_be_bytes(time)))
}

fn shard(command: &[u8; 16]) -> i16 {
    i16::from(Sha256::digest(command)[0] & 63)
}

fn rejected(status: i32) -> Failure {
    Failure {
        code: ErrorCode::ChatRejected as i32,
        native_chat_status: Some(status),
        ..Default::default()
    }
}

impl ChatStore {
    pub(crate) fn submit_extension(
        &self,
        scene: Arc<Scene>,
        peer: &Peer,
        consent: u64,
        realm: &str,
        module: &str,
        req: SendPublicChat,
    ) -> Result<oneshot::Receiver<Result<ChatReceipt, Failure>>, Failure> {
        let invalid = || crate::mod_extension::failure(ErrorCode::InvalidArgument);
        let Some(expected) = req.expected_stream else {
            return Err(invalid());
        };
        let (kind, requested) = match PublicChatKind::try_from(expected.kind) {
            Ok(PublicChatKind::Nearby) => (0, PublicChatKind::Nearby),
            Ok(PublicChatKind::World) => (1, PublicChatKind::World),
            _ => return Err(invalid()),
        };
        let Some((command, issued_ms)) = command(&req.command_id) else {
            return Err(invalid());
        };
        let access = i64::try_from(req.expected_access_generation).map_err(|_| invalid())?;
        if expected.channel_id == 0 || access == 0 || req.text.len() > 1024 {
            return Err(invalid());
        }
        if !peer.moderation.sdk_admitted(peer) {
            return Err(crate::mod_extension::failure(ErrorCode::Overloaded));
        }
        let clean = clean(&req.text.replacen("\r\n", "", 1))
            .filter(|s| !s.is_empty() && !s.starts_with('/') && peer.permits_profile_text(s));
        let (result, pending) = oneshot::channel();
        let scene_handle = scene.clone();
        scene.with_mod_role(
            peer,
            consent,
            of_mod_protocol::extension::Capability::ChatPublicSend,
            |role| {
                // The SDK carries a channel and access generation. Bind both to
                // the actual scene while the cursor is locked.
                let current = role
                    .scope(
                        of_mod_protocol::extension::Capability::ChatPublicSend,
                        requested,
                    )
                    .filter(|s| {
                        s.access == req.expected_access_generation
                            && s.key.public_chat().as_ref() == Some(&expected)
                    })
                    .and_then(|s| s.key.chat_stream());
                let scope_current = current.is_some();
                // A retried command may still retrieve a prior receipt after a
                // transfer. transact rejects all new writes for a stale scope.
                let stream = current.unwrap_or(Stream {
                    kind,
                    room: i64::from(expected.channel_id),
                    sub: 0,
                });
                self.lane(stream)
                    .try_send(Command::Extension(Append {
                        stream,
                        peer: peer.clone(),
                        target: 0,
                        message: pb::ChatMsgData {
                            player_id: peer.player.uid,
                            text: clean.clone().unwrap_or_default(),
                            send_time: millis(),
                            ..Default::default()
                        },
                        delivery: Delivery::Extension(ExtensionAppend {
                            realm: realm.into(),
                            module: module.into(),
                            command,
                            issued_ms,
                            input: req.text,
                            clean,
                            access,
                            expected,
                            scope_current,
                            scene: scene_handle,
                            result,
                        }),
                    }))
                    .map_err(|e| {
                        crate::mod_extension::failure(match e {
                            mpsc::error::TrySendError::Full(_) => ErrorCode::Overloaded,
                            mpsc::error::TrySendError::Closed(_) => ErrorCode::Unavailable,
                        })
                    })?;
                Ok(pending)
            },
        )
    }

    pub(crate) async fn maintain_receipts(&self, mut stop: tokio::sync::watch::Receiver<bool>) {
        let mut shard = 0;
        loop {
            tokio::select! {
                _ = stop.changed() => return,
                _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
            }
            if let Ok(true) = advance(&self.db, shard, 0).await {
                for _ in 0..DELETE_BATCHES_PER_SHARD {
                    let cleaned = sqlx::query(
                        "DELETE FROM of_mod_chat_receipts WHERE ctid IN (
                        SELECT r.ctid FROM of_mod_chat_receipts r
                        JOIN of_mod_chat_receipt_watermarks w USING(shard)
                        WHERE r.shard=$1 AND r.issued_ms<=w.issued_ms ORDER BY r.issued_ms LIMIT $2)",
                    ).bind(shard).bind(DELETE_BATCH).execute(&self.db).await;
                    if !cleaned.is_ok_and(|rows| rows.rows_affected() == DELETE_BATCH as u64) {
                        break;
                    }
                }
            }
            shard = (shard + 1) % 64;
        }
    }
}

async fn advance(db: &PgPool, shard: i16, floor: i64) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1,$2)")
        .bind(FENCE)
        .bind(i32::from(shard))
        .fetch_one(&mut *tx)
        .await?;
    if !locked {
        return Ok(false);
    }
    sqlx::query("INSERT INTO of_mod_chat_receipt_watermarks(shard,issued_ms)
        VALUES($1,greatest($2,floor(extract(epoch FROM clock_timestamp())*1000)::bigint-$3))
        ON CONFLICT(shard) DO UPDATE SET issued_ms=greatest(of_mod_chat_receipt_watermarks.issued_ms,EXCLUDED.issued_ms)")
        .bind(shard).bind(floor).bind(WINDOW_MS).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(true)
}

pub(super) async fn submit(db: &PgPool, job: &mut Append) -> Outcome {
    match transact(db, job).await {
        Ok(result) => result,
        Err(e) => {
            // Database error details can contain submitted text or command data.
            eprintln!(
                "extension chat transaction failed ({})",
                e.as_database_error()
                    .and_then(|e| e.code())
                    .as_deref()
                    .unwrap_or("connection")
            );
            Err(crate::mod_extension::failure(ErrorCode::Unavailable))
        }
    }
}

async fn transact(db: &PgPool, job: &mut Append) -> sqlx::Result<Outcome> {
    let Delivery::Extension(data) = &job.delivery else {
        unreachable!()
    };
    let shard = shard(&data.command);
    let fail = |code| Ok(Err(crate::mod_extension::failure(code)));
    let mut tx = db.begin().await?;
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock_shared($1,$2)")
        .bind(FENCE)
        .bind(i32::from(shard))
        .fetch_one(&mut *tx)
        .await?;
    if !locked {
        return fail(ErrorCode::Unavailable);
    }
    let author = i64::from(job.peer.player.uid);
    let who: Option<(String, i64)> = sqlx::query_as(
        "SELECT name,head FROM of_native_players
        WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE",
    )
    .bind(author)
    .bind(job.peer.player.epoch)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((name, head)) = who else {
        return fail(ErrorCode::BindRequired);
    };
    let (now, floor): (i64, i64) = sqlx::query_as(
        "SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint,
        coalesce((SELECT issued_ms FROM of_mod_chat_receipt_watermarks WHERE shard=$1),0)",
    )
    .bind(shard)
    .fetch_one(&mut *tx)
    .await?;
    if data.issued_ms <= floor {
        return fail(ErrorCode::CommandExpired);
    }
    let cutoff = now - WINDOW_MS;
    if data.issued_ms <= cutoff {
        tx.rollback().await?;
        return fail(if advance(db, shard, cutoff).await? {
            ErrorCode::CommandExpired
        } else {
            ErrorCode::Unavailable
        });
    }
    let stored: Option<(i32, i64, i64, Vec<u8>, i32, Option<i64>)> = sqlx::query_as(
        "SELECT kind,channel,access_generation,input,status,message_seq FROM of_mod_chat_receipts
        WHERE realm=$1 AND module=$2 AND author=$3 AND command=$4",
    )
    .bind(&data.realm)
    .bind(&data.module)
    .bind(author)
    .bind(data.command.as_slice())
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((kind, channel, access, input, status, seq)) = stored {
        if (kind, channel, access, input.as_slice())
            != (
                job.stream.kind,
                job.stream.room,
                data.access,
                data.input.as_bytes(),
            )
        {
            return fail(ErrorCode::CommandConflict);
        }
        return Ok(receipt(data, status, seq.map(|s| s as u64), false));
    }
    if data.issued_ms > now + FUTURE_MS {
        return fail(ErrorCode::InvalidArgument);
    }
    if !data.scope_current {
        return fail(ErrorCode::ScopeChanged);
    }
    job.message.name = name;
    job.message.head = head as u32;
    job.message.send_time = now;
    let (status, seq) = if data.clean.is_some() {
        ChatStore::append(&mut tx, job).await?
    } else {
        (3, None)
    };
    sqlx::query("INSERT INTO of_mod_chat_receipts
        (realm,module,author,command,shard,issued_ms,kind,channel,access_generation,input,status,message_seq)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)")
        .bind(&data.realm).bind(&data.module).bind(author).bind(data.command.as_slice()).bind(shard).bind(data.issued_ms)
        .bind(job.stream.kind).bind(job.stream.room).bind(data.access).bind(data.input.as_bytes())
        .bind(status).bind(seq.map(|s| s as i64)).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(receipt(data, status, seq, true))
}

fn receipt(data: &ExtensionAppend, status: i32, seq: Option<u64>, fresh: bool) -> Outcome {
    if let Some(message_id) = seq {
        return Ok((
            ChatReceipt {
                stream: Some(data.expected),
                message_id,
            },
            fresh,
        ));
    }
    Err(rejected(status))
}

pub(super) fn publish(job: Append, outcome: Outcome) {
    let Delivery::Extension(data) = job.delivery else {
        unreachable!()
    };
    if let Ok((receipt, true)) = &outcome {
        let _ = data.scene.publish_public(
            &job.peer,
            job.stream,
            Some(receipt.message_id),
            job.message,
            data.module,
        );
    }
    let _ = data.result.send(outcome.map(|(receipt, _)| receipt));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_commands_require_uuidv7_network_bytes() {
        let mut bytes = [0; 16];
        bytes[..6].copy_from_slice(&[1, 2, 3, 4, 5, 6]);
        bytes[6] = 0x7f;
        bytes[8] = 0x80;
        assert_eq!(command(&bytes).unwrap().1, 0x0102_0304_0506);
        assert!(command(&bytes[..15]).is_none());
        bytes[8] = 0xc0;
        assert!(command(&bytes).is_none());
        assert!(shard(&bytes) < 64);
    }
}
