use super::{
    actions, codes,
    directory::{self, RewardUse},
    Fault,
};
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
#[cfg(test)]
mod bulk;
mod parts;
#[cfg(test)]
pub(super) use bulk::bulk_regression;

// Bound database transfer as well as the number of JSON values expanded
// by the manager. A page always includes its first complete template.
const PAGE_REWARDS: usize = 15_000;
const PAGE_BYTES: i64 = 768 * 1024;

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
    let mut p: Value =
        serde_json::from_str(r.get("payload")).map_err(|_| Fault(503, "invalid_mail"))?;
    let issued: i64 = r.get("issued");
    let count = parts::count(&p).map_err(|_| Fault(503, "invalid_mail"))?;
    let days = p["days"].as_i64().ok_or(Fault::bad())?;
    p.as_object_mut().ok_or(Fault::bad())?.remove("days");
    p["id"] = json!(r.get::<i64, _>("id"));
    p["request_id"] = json!(r.get::<&str, _>("key"));
    p["issued"] = json!(issued);
    p["expires"] = json!(issued + days * 86400);
    p["recipients_at_issue"] = json!(r.get::<i64, _>("recipients"));
    p["reward_count"] = json!(p["rewards"].as_array().ok_or(Fault::bad())?.len());
    p["mail_count"] = json!(count);
    Ok(p)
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
    let sizes: Vec<(i64, i32)> = sqlx::query_as(
        "SELECT id,octet_length(payload) FROM of_native_mail_batches
         WHERE id<$1 ORDER BY id DESC LIMIT $2",
    )
    .bind(before)
    .bind(limit + 1)
    .fetch_all(db)
    .await?;
    let ids = bounded_ids(&sizes, limit as usize);
    let rows = sqlx::query(
        "SELECT id,request_id::text AS key,issued,recipients,payload
         FROM of_native_mail_batches WHERE id=ANY($1) ORDER BY id DESC",
    )
    .bind(ids)
    .fetch_all(db)
    .await?;
    let mut batches = Vec::new();
    let mut total = 0;
    for row in &rows {
        let batch = description(row)?;
        total += batch["reward_count"].as_u64().ok_or(Fault::bad())? as usize;
        if total > PAGE_REWARDS && !batches.is_empty() {
            break;
        }
        batches.push(batch);
    }
    let more = batches.len() < sizes.len();
    let next = batches
        .last()
        .filter(|_| more)
        .and_then(|batch| batch["id"].as_i64());
    let mut result = json!({"next":next,"has_more":more});
    if v["include_names"] == true {
        let mut names = json!({});
        let mut maxima = json!({});
        for r in &batches {
            for item in r["rewards"].as_array().ok_or(Fault::bad())? {
                let id = item["item"]
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or(Fault::bad())?;
                let row = directory::lookup(id);
                names[id.to_string()] = json!(row.map_or("未命名物品", |r| r.1.as_str()));
                maxima[id.to_string()] = json!(row.map_or(0, |r| RewardUse::Mail.maximum(r)));
            }
        }
        result["item_names"] = names;
        result["item_maximums"] = maxima;
    }
    result["batches"] = Value::Array(batches);
    Ok(result)
}

fn bounded_ids(rows: &[(i64, i32)], limit: usize) -> Vec<i64> {
    let mut bytes = 0;
    let mut ids = Vec::new();
    for &(id, len) in rows.iter().take(limit) {
        bytes += i64::from(len);
        if !ids.is_empty() && bytes > PAGE_BYTES {
            break;
        }
        ids.push(id);
    }
    ids
}

#[cfg(test)]
fn attachments(payload: &Value) -> io::Result<Vec<pb::BaseItem>> {
    let items = codes::amounts(payload, RewardUse::Mail)
        .map_err(|_| io::Error::other("invalid campaign attachments"))?;
    Ok(items
        .into_iter()
        .map(|(item_id, num)| pb::BaseItem { item_id, num })
        .collect())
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
    let rewards: Vec<_> = codes::amounts(v, RewardUse::Mail)?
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
        tx.rollback().await?;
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
    let (consumed, notices) =
        deliver(db, i64::from(peer.player.uid), peer.player.epoch, due, mode).await?;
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

async fn deliver(
    db: &PgPool,
    uid: i64,
    epoch: i64,
    due: i64,
    mode: MailPoll,
) -> io::Result<(i64, Vec<pb::MailBriefData>)> {
    let mut tx = db.begin().await.map_err(io::Error::other)?;
    let owner: Option<i64> = sqlx::query_scalar(
        "SELECT uid FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE",
    )
    .bind(uid)
    .bind(epoch)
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
        let sizes: Vec<(i64, i32)> = sqlx::query_as("SELECT id,octet_length(payload) FROM of_native_mail_batches WHERE id IN
            (SELECT batch FROM of_native_mail_recipients WHERE uid=$1 AND batch>$2 AND batch<=$3 UNION ALL
             SELECT id FROM of_native_mail_batches WHERE scope='ongoing' AND id>$2 AND id<=$3) ORDER BY id LIMIT 33")
            .bind(uid).bind(prior).bind(due).fetch_all(&mut *tx).await.map_err(io::Error::other)?;
        let ids = bounded_ids(&sizes, 32);
        if ids.len() < sizes.len() {
            consumed = *ids
                .last()
                .ok_or_else(|| io::Error::other("missing mail batch"))?;
        }
        let rows = sqlx::query(
            "SELECT id,payload,issued,floor(extract(epoch FROM transaction_timestamp()))::bigint AS now
             FROM of_native_mail_batches WHERE id=ANY($1) ORDER BY id",
        )
        .bind(ids).fetch_all(&mut *tx).await.map_err(io::Error::other)?;
        let mut previous = prior;
        for row in rows {
            let payload: Value = serde_json::from_str(row.get("payload"))?;
            let time: i64 = row.get("issued");
            let days = payload["days"]
                .as_u64()
                .ok_or_else(|| io::Error::other("invalid campaign date"))?
                as u32;
            if row.get::<i64, _>("now") >= time + i64::from(days) * 86400 {
                previous = row.get("id");
                continue;
            }
            let parts = parts::compose(&payload, time, days)?;
            // Never split an immutable campaign across cursor commits. Leave
            // space in the peer's 512-frame queue for other login traffic.
            if !notices.is_empty() && notices.len() + parts.len() > 128 {
                consumed = previous;
                break;
            }
            notices.extend(parts);
            previous = row.get("id");
        }
        parts::insert(&mut tx, uid, &mut notices)
            .await
            .map_err(io::Error::other)?;
        sqlx::query("INSERT INTO of_native_mail_cursor VALUES($1,$2) ON CONFLICT(uid) DO UPDATE SET last_batch=excluded.last_batch").bind(uid).bind(consumed).execute(&mut *tx).await.map_err(io::Error::other)?;
    }
    tx.commit().await.map_err(io::Error::other)?;
    if mode == MailPoll::Inbox {
        notices.clear();
    }
    Ok((consumed, notices))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bulk_campaign_parts_are_complete_even_without_a_running_realm() {
        let mut p = json!({"sender":"测试","body":"🎁".repeat(2000),"title":"大".repeat(100),
            "rewards":[]});
        let plain = parts::compose(&p, 20, 8).unwrap();
        assert_eq!(plain.len(), 1);
        assert!(plain[0].items.is_empty());
        assert_eq!(plain[0].content, p["body"]);
        let rewards = (1u32..=513)
            .map(|i| json!({"item":3_000_000_000u32+i,"quantity":u32::MAX}))
            .collect::<Vec<_>>();
        p["rewards"] = Value::Array(rewards);
        let parts = parts::compose(&p, 20, 8).unwrap();
        assert_eq!(
            parts.iter().map(|m| m.items.len()).collect::<Vec<_>>(),
            [256, 256, 1]
        );
        assert_eq!(parts[0].title.chars().count(), 100);
        assert_eq!(parts[0].content, p["body"]);
        assert_eq!(parts[2].items[0].num, i64::from(u32::MAX));
        assert!(parts[2].title.starts_with("[3/3] "));
        let items = parts.into_iter().flat_map(|m| m.items).collect::<Vec<_>>();
        assert_eq!(items, parts::stored(&p).unwrap());
        p["rewards"][511] = p["rewards"][0].clone();
        assert!(parts::stored(&p).is_err());
        assert_eq!(bounded_ids(&[(3, 900_000), (2, 900_000), (1, 1)], 100), [3]);
        assert_eq!(bounded_ids(&[(3, 1), (2, 1), (1, 1)], 2), [3, 2]);
    }

    fn request(item: u32, quantity: i64) -> Value {
        json!({"rewards":[{"item":item, "quantity":quantity}]})
    }

    #[test]
    fn mail_catalog_and_schema_match_only_for_bulk_mail() {
        for (channel, max) in [("mail", u32::MAX), ("codes", 1_000_000)] {
            let page = directory::rewards(&json!({"channel":channel, "query":"101"}))
                .ok()
                .unwrap();
            assert_eq!(page["items"][0]["maximum"], max);
        }
        for (operation, key, max) in [
            ("mail.send", "rewards", u32::MAX),
            ("accounts.items.mutate", "items", 1_000_000),
            ("codes.issue", "rewards", 1_000_000),
        ] {
            let spec = crate::management::registry::get(operation).unwrap();
            assert_eq!(
                spec.input["properties"][key]["items"]["properties"]["quantity"]["maximum"],
                max
            );
        }
        for usage in [RewardUse::Inventory, RewardUse::Code] {
            assert!(codes::amounts(&request(101, 1_000_000), usage).is_ok());
            assert!(codes::amounts(&request(101, 1_000_001), usage).is_err());
        }
    }

    #[test]
    fn mail_attachments_reject_out_of_range_and_nonstackable_quantities() {
        let max = i64::from(u32::MAX);
        for n in [1, 1_000_001, i64::from(i32::MAX) + 1, max] {
            assert_eq!(attachments(&request(101, n)).unwrap()[0].num, n);
        }
        for n in [-1, 0, max + 1, i64::MAX] {
            assert!(attachments(&request(101, n)).is_err());
        }
        for (id, cap) in [(4_011_012, 1), (10_010, 20)] {
            assert!(attachments(&request(id, cap)).is_ok());
            assert!(attachments(&request(id, cap + 1)).is_err());
            assert!(attachments(&request(id, max)).is_err());
        }
        for id in [118, 101099] {
            assert!(attachments(&request(id, 1)).is_err());
        }
        assert!(attachments(&json!({"rewards":[{"item":101,"quantity":1.5}]})).is_err());
        assert!(attachments(&json!({"rewards":[{"item":max+102,"quantity":1}]})).is_err());
        let duplicate = json!({"rewards":[{"item":101,"quantity":max},{"item":101,"quantity":1}]});
        assert!(attachments(&duplicate).is_err());
        assert!(attachments(&json!({})).unwrap().is_empty());
    }

    #[test]
    fn mail_gold_max_survives_campaign_storage_delivery_and_inbox() {
        let n = i64::from(u32::MAX);
        let stored: Value = serde_json::from_str(&request(101, n).to_string()).unwrap();
        let mail = pb::MailBriefData {
            mail_id: 3,
            items: attachments(&stored).unwrap(),
            ..Default::default()
        };
        let notice = pb::ReceiveMailNotice {
            status: 1,
            mail: Some(mail),
            ..Default::default()
        };
        let notice = pb::ReceiveMailNotice::decode(notice.encode_to_vec().as_slice()).unwrap();
        let inbox = pb::GetMailsRsp {
            status: 1,
            mails: vec![notice.mail.unwrap()],
        };
        let inbox = pb::GetMailsRsp::decode(inbox.encode_to_vec().as_slice()).unwrap();
        assert_eq!(
            inbox.mails[0].items,
            [pb::BaseItem {
                item_id: 101,
                num: n
            }]
        );
    }
}
