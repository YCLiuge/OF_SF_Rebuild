use super::{actions, codes, directory, Fault};
use crate::{
    network::{self, Peer},
    proto as pb,
};
use prost::Message;
use serde_json::{json, Value};
use sqlx::{postgres::PgRow, PgPool, Row};
use std::{
    io,
    sync::atomic::{AtomicI64, Ordering},
};
use tokio::sync::Semaphore;

#[derive(Default)]
pub(crate) struct CampaignMail {
    seen: AtomicI64,
    targeted: AtomicI64,
}
static LATEST: AtomicI64 = AtomicI64::new(0);
static BROADCAST: AtomicI64 = AtomicI64::new(0);
static BACKGROUND: Semaphore = Semaphore::const_new(4);

pub(crate) async fn load_mail_batches(db: &PgPool) -> Result<(), sqlx::Error> {
    let (latest,broadcast):(i64,i64)=sqlx::query_as("SELECT coalesce(max(id),0),coalesce(max(id) FILTER(WHERE scope<>'account'),0) FROM of_native_mail_batches").fetch_one(db).await?;
    LATEST.store(latest, Ordering::Release);
    BROADCAST.store(broadcast, Ordering::Release);
    Ok(())
}
fn description(r: &PgRow) -> Result<Value, Fault> {
    let p: Value =
        serde_json::from_str(r.get("payload")).map_err(|_| Fault(503, "invalid_mail"))?;
    let issued: i64 = r.get("issued");
    Ok(
        json!({"id":r.get::<i64,_>("id"),"request_id":r.get::<String,_>("key"),"scope":p["scope"],"username":p["username"],"sender":p["sender"],
        "title":p["title"],"body":p["body"],"rewards":p["rewards"],"issued":issued,"expires":issued+p["days"].as_i64().ok_or(Fault::bad())?*86400,"recipients_at_issue":r.get::<i64,_>("recipients")}),
    )
}
pub(super) async fn list(db: &PgPool, v: &Value) -> Result<Value, Fault> {
    actions::only(v, &["include_names", "before", "limit"])?;
    let before = v
        .get("before")
        .map_or(Some(i64::MAX), Value::as_i64)
        .filter(|n| *n > 0)
        .ok_or(Fault::bad())?;
    let limit = v
        .get("limit")
        .map_or(Some(50), Value::as_i64)
        .filter(|n| (1..=100).contains(n))
        .ok_or(Fault::bad())?;
    let rows=sqlx::query("SELECT *,request_id::text AS key FROM of_native_mail_batches WHERE id<$1 ORDER BY id DESC LIMIT $2").bind(before).bind(limit).fetch_all(db).await?;
    let batches = rows
        .iter()
        .map(description)
        .collect::<Result<Vec<_>, _>>()?;
    let mut result = json!({"batches":batches});
    if v["include_names"] == true {
        let mut names = json!({});
        for r in &batches {
            for item in r["rewards"].as_array().ok_or(Fault::bad())? {
                let id = item["item"].as_u64().ok_or(Fault::bad())? as u32;
                names[id.to_string()] =
                    json!(directory::lookup(id).map_or("未命名物品", |r| r.1.as_str()));
            }
        }
        result["item_names"] = names;
    }
    Ok(result)
}
pub(super) async fn publish(db: &PgPool, actor: &str, v: &Value) -> Result<Value, Fault> {
    actions::only(
        v,
        &[
            "request_id",
            "scope",
            "username",
            "sender",
            "title",
            "body",
            "days",
            "rewards",
        ],
    )?;
    let key = actions::text(v, "request_id", 60)?;
    let field = |k: &str, default: &str, limit: usize| {
        let txt = v
            .get(k)
            .map_or(Some(default), Value::as_str)
            .map(str::trim)
            .ok_or(Fault::bad())?;
        if txt.is_empty() || txt.chars().count() > limit {
            return Err(Fault::bad());
        }
        Ok(txt.to_owned())
    };
    let sender = field("sender", "区服管理", 50)?;
    let title = field("title", "", 100)?;
    let body = field("body", "", 2000)?;
    let scope = actions::text(v, "scope", 10)?;
    let username = v
        .get("username")
        .map_or(Some(""), Value::as_str)
        .ok_or(Fault::bad())?
        .trim()
        .to_lowercase();
    if !matches!(scope, "account" | "existing" | "ongoing")
        || (scope == "account") == username.is_empty()
    {
        return Err(Fault::bad());
    }
    let days = v
        .get("days")
        .map_or(Some(30), Value::as_i64)
        .filter(|n| (1..=365).contains(n))
        .ok_or(Fault::bad())?;
    let rewards: Vec<_> = codes::amounts(v, true)?
        .into_iter()
        .map(|(i, n)| json!({"item":i,"quantity":n}))
        .collect();
    let payload=json!({"scope":scope,"username":username,"sender":sender,"title":title,"body":body,"days":days,"rewards":rewards}).to_string();
    let mut tx = db.begin().await?;
    // Sequence IDs alone don't order commits. This gate only serializes infrequent publications.
    sqlx::query("SELECT pg_advisory_xact_lock(6177445109)")
        .execute(&mut *tx)
        .await?;
    let canonical: Option<String> =
        sqlx::query_scalar("SELECT CASE WHEN pg_input_is_valid($1,'uuid') THEN $1::uuid::text END")
            .bind(key)
            .fetch_one(&mut *tx)
            .await?;
    let key = canonical.ok_or(Fault::bad())?;
    if let Some(row) = sqlx::query(
        "SELECT *,request_id::text AS key FROM of_native_mail_batches WHERE request_id=$1::uuid",
    )
    .bind(&key)
    .fetch_optional(&mut *tx)
    .await?
    {
        if row.get::<String, _>("payload") != payload {
            return Err(Fault(409, "batch_conflict"));
        }
        return description(&row);
    }
    let batch:i64=sqlx::query_scalar("INSERT INTO of_native_mail_batches(request_id,scope,payload) VALUES($1::uuid,$2,$3) RETURNING id")
        .bind(&key).bind(scope).bind(&payload).fetch_one(&mut *tx).await?;
    let mut targeted = None;
    let recipients = match scope {
        "account" => {
            targeted=sqlx::query_scalar::<_,i64>("INSERT INTO of_native_mail_recipients SELECT uid,$1 FROM of_native_players WHERE lower(username)=$2 RETURNING uid")
                .bind(batch).bind(&username).fetch_optional(&mut *tx).await?;
            if targeted.is_none() {
                return Err(Fault(404, "unknown_account"));
            }
            1
        }
        "existing" => sqlx::query(
            "INSERT INTO of_native_mail_recipients SELECT uid,$1 FROM of_native_players",
        )
        .bind(batch)
        .execute(&mut *tx)
        .await?
        .rows_affected() as i64,
        _ => {
            sqlx::query_scalar("SELECT count(*) FROM of_native_players")
                .fetch_one(&mut *tx)
                .await?
        }
    };
    let row=sqlx::query("UPDATE of_native_mail_batches SET recipients=$2 WHERE id=$1 RETURNING *,request_id::text AS key").bind(batch).bind(recipients).fetch_one(&mut *tx).await?;
    actions::audit(&mut tx, actor, "mail.send", targeted, "issued", &key).await?;
    tx.commit().await?;
    LATEST.fetch_max(batch, Ordering::Release);
    if let Some(uid) = targeted {
        if let Some(peer) = network::current_peer(uid as u32) {
            peer.campaign_mail
                .targeted
                .fetch_max(batch, Ordering::Release);
        }
    } else {
        BROADCAST.fetch_max(batch, Ordering::Release);
    }
    description(&row)
}
#[derive(PartialEq, Eq, Clone, Copy)]
pub(crate) enum MailPoll {
    Login,
    Heartbeat,
    Inbox,
}
pub(crate) async fn poll_mail(db: &PgPool, peer: &Peer, mode: MailPoll) -> io::Result<()> {
    let due = if mode != MailPoll::Heartbeat {
        LATEST.load(Ordering::Acquire)
    } else {
        BROADCAST
            .load(Ordering::Acquire)
            .max(peer.campaign_mail.targeted.load(Ordering::Acquire))
    };
    if due <= peer.campaign_mail.seen.load(Ordering::Acquire) {
        return Ok(());
    }
    // Thousands of ongoing recipients don't reserve a DB connection on each heartbeat at once.
    let _background = if mode != MailPoll::Heartbeat {
        None
    } else {
        match BACKGROUND.try_acquire() {
            Ok(p) => Some(p),
            Err(_) => return Ok(()),
        }
    };
    loop {
        let consumed = materialize(db, peer, due, mode).await?;
        peer.campaign_mail
            .seen
            .fetch_max(consumed, Ordering::Release);
        if consumed >= due {
            return Ok(());
        }
        peer.campaign_mail
            .targeted
            .fetch_max(due, Ordering::Release);
        if mode != MailPoll::Inbox {
            return Ok(());
        }
    }
}
async fn materialize(db: &PgPool, peer: &Peer, due: i64, mode: MailPoll) -> io::Result<i64> {
    let uid = i64::from(peer.player.uid);
    let mut tx = db.begin().await.map_err(io::Error::other)?;
    let owner: Option<i64> = sqlx::query_scalar(
        "SELECT uid FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE",
    )
    .bind(uid)
    .bind(peer.player.epoch)
    .fetch_optional(&mut *tx)
    .await
    .map_err(io::Error::other)?;
    if owner.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "session changed",
        ));
    }
    // Re-read the cursor after the player lock is held if the snapshot waited for another delivery.
    let cursor: Option<i64> =
        sqlx::query_scalar("SELECT last_batch FROM of_native_mail_cursor WHERE uid=$1")
            .bind(uid)
            .fetch_optional(&mut *tx)
            .await
            .map_err(io::Error::other)?;
    let prior = cursor.unwrap_or(0);
    let mut consumed = due.max(prior);
    let mut notices = vec![];
    if prior < due {
        let rows=sqlx::query("SELECT id,payload,issued,floor(extract(epoch FROM transaction_timestamp()))::bigint AS now FROM of_native_mail_batches WHERE id IN
            (SELECT batch FROM of_native_mail_recipients WHERE uid=$1 AND batch>$2 AND batch<=$3 UNION ALL
             SELECT id FROM of_native_mail_batches WHERE scope='ongoing' AND id>$2 AND id<=$3) ORDER BY id LIMIT 33")
            .bind(uid).bind(prior).bind(due).fetch_all(&mut *tx).await.map_err(io::Error::other)?;
        if rows.len() == 33 {
            consumed = rows[31].get("id")
        }
        for row in rows.into_iter().take(32) {
            let payload: Value = serde_json::from_str(row.get("payload"))?;
            let time: i64 = row.get("issued");
            let days = payload["days"]
                .as_u64()
                .ok_or_else(|| io::Error::other("invalid campaign date"))?
                as u32;
            if row.get::<i64, _>("now") >= time + i64::from(days) * 86400 {
                continue;
            }
            let text = |k: &str| {
                payload[k]
                    .as_str()
                    .ok_or_else(|| io::Error::other("invalid campaign text"))
            };
            let mut rewards = vec![];
            for item in payload["rewards"]
                .as_array()
                .ok_or_else(|| io::Error::other("invalid attachments"))?
            {
                rewards.push(pb::BaseItem {
                    item_id: item["item"]
                        .as_u64()
                        .ok_or_else(|| io::Error::other("invalid attachment id"))?
                        as u32,
                    num: item["quantity"]
                        .as_i64()
                        .ok_or_else(|| io::Error::other("invalid attachment count"))?,
                })
            }
            let mut mail = crate::economy::letter(
                &mut tx,
                uid,
                text("sender")?,
                text("title")?.into(),
                text("body")?,
                rewards,
                false,
            )
            .await
            .map_err(io::Error::other)?;
            mail.send_time = time;
            mail.overdue_day = days;
            sqlx::query("UPDATE of_native_econ_mail SET payload=$3 WHERE uid=$1 AND mail_id=$2")
                .bind(uid)
                .bind(i64::from(mail.mail_id))
                .bind(mail.encode_to_vec())
                .execute(&mut *tx)
                .await
                .map_err(io::Error::other)?;
            if mode != MailPoll::Inbox {
                notices.push(mail);
            }
        }
        sqlx::query("INSERT INTO of_native_mail_cursor VALUES($1,$2) ON CONFLICT(uid) DO UPDATE SET last_batch=excluded.last_batch").bind(uid).bind(consumed).execute(&mut *tx).await.map_err(io::Error::other)?;
    }
    tx.commit().await.map_err(io::Error::other)?;
    for mail in notices {
        peer.send(
            1128,
            0,
            pb::ReceiveMailNotice {
                status: 1,
                mail: Some(mail),
                ..Default::default()
            }
            .encode_to_vec()
            .into(),
        )?;
    }
    Ok(consumed)
}
