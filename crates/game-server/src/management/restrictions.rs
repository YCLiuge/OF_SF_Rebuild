//! Account restrictions and decisions. Account and moderation writes are
//! atomic with the audit trail; session side effects happen after commit.
use super::{
    actions::{audit, only, text},
    Fault,
};
use crate::{moderation, network};
use serde_json::{json, Value};
use sqlx::{PgPool, Row};

static PUBLISH_MUTE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn number(v: &Value, key: &str, max: i64) -> Result<Option<i64>, Fault> {
    v.get(key)
        .map(|n| {
            n.as_i64()
                .filter(|x| (1..=max).contains(x))
                .ok_or(Fault::bad())
        })
        .transpose()
}

fn reason<'a>(v: &'a Value, key: &str) -> Result<&'a str, Fault> {
    let detail = text(v, key, 300)?.trim();
    if detail.is_empty() {
        return Err(Fault::bad());
    }
    Ok(detail)
}

fn table(mute: bool) -> &'static str {
    if mute {
        "of_native_mutes"
    } else {
        "of_native_bans"
    }
}

pub(super) async fn list(db: &PgPool, op: &str, v: &Value) -> Result<Value, Fault> {
    only(v, &["limit", "before"])?;
    let n = number(v, "limit", 200)?.unwrap_or(40);
    let before = number(v, "before", i64::MAX)?.unwrap_or(i64::MAX);
    let mute = op == "accounts.mutes";
    let q=format!(
        "SELECT coalesce(p.public_label,p.uid) AS uid,p.slot,p.username,p.name,
                b.actor,b.reason,b.revision, floor(extract(epoch FROM b.created))::bigint AS created,
                ceil(extract(epoch FROM b.expires))::bigint AS expiry
         FROM {} b JOIN of_native_players p USING(uid)
         WHERE (b.expires IS NULL OR b.expires>now()) AND b.revision<$1
         ORDER BY b.revision DESC LIMIT $2", table(mute));
    let rows = sqlx::query(&q)
        .bind(before)
        .bind(n + 1)
        .fetch_all(db)
        .await?;
    let next = (rows.len() > n as usize).then(|| rows[n as usize - 1].get::<i64, _>("revision"));
    let entries: Vec<_> = rows
        .iter()
        .take(n as usize)
        .map(|r| {
            json!({
                "uid":r.get::<i64,_>("uid"), "account_ref":r.get::<&str,_>("slot"),
                "username":r.get::<&str,_>("username"),"nickname":r.get::<&str,_>("name"),
                "reason":r.get::<&str,_>("reason"),"actor":r.get::<&str,_>("actor"),
                "revision":r.get::<i64,_>("revision"), "created_at":r.get::<i64,_>("created"),
                "expires_at":r.get::<Option<i64>,_>("expiry")
            })
        })
        .collect();
    let mut result = json!({"next_before":next});
    result[if mute { "mutes" } else { "bans" }] = Value::Array(entries);
    Ok(result)
}

pub(super) async fn change(db: &PgPool, actor: &str, op: &str, v: &Value) -> Result<Value, Fault> {
    let mute = matches!(op, "accounts.mute" | "accounts.unmute");
    let apply = matches!(op, "accounts.ban" | "accounts.mute");
    let remove = matches!(op, "accounts.unban" | "accounts.unmute");
    let keys: &[&str] = if apply {
        &["account_ref", "reason", "expires_at", "duration_seconds"]
    } else if remove {
        &["account_ref", "revision"]
    } else {
        &["account_ref"]
    };
    only(v, keys)?;
    let slot = text(v, "account_ref", 64)?;
    let expiry = number(v, "expires_at", 253402300799)?;
    let seconds = number(v, "duration_seconds", 315360000)?;
    if expiry.is_some() && seconds.is_some() {
        return Err(Fault::bad());
    }
    let expected = number(v, "revision", i64::MAX)?;
    let why = if apply { reason(v, "reason")? } else { "" };
    // Serialize only rare index publishers, never readers or ordinary chat.
    let _order = if mute {
        Some(PUBLISH_MUTE.lock().await)
    } else {
        None
    };
    let mut tx = db.begin().await?;
    let (uid,epoch,user,public):(i64,i64,String,i64)=sqlx::query_as(
        "SELECT uid,epoch,username,coalesce(public_label,uid) FROM of_native_players WHERE slot=$1 FOR UPDATE")
        .bind(slot).fetch_optional(&mut *tx).await?.ok_or(Fault(404,"not_found"))?;
    let mut result = json!({"username":user,"account_ref":slot,"uid":public});
    let mut until = None;
    let mut detail = String::new();
    let key = if mute { "muted" } else { "banned" };
    let outcome = if apply {
        if let Some(at) = expiry {
            let future: bool =
                sqlx::query_scalar("SELECT to_timestamp($1::float8)>clock_timestamp()")
                    .bind(at as f64)
                    .fetch_one(&mut *tx)
                    .await?;
            if !future {
                return Err(Fault::bad());
            }
        }
        let q=format!("WITH deadline AS (
              SELECT CASE WHEN $4::bigint IS NOT NULL THEN to_timestamp($4::float8)
                     WHEN $5::bigint IS NOT NULL THEN statement_timestamp()+$5::float8*interval '1 second'
                     END AS expiry)
             INSERT INTO {} AS current_restriction (uid,actor,reason,created,expires)
             SELECT $1,$2,$3,statement_timestamp(),expiry FROM deadline
             WHERE expiry IS NULL OR expiry>statement_timestamp()
             ON CONFLICT(uid) DO UPDATE SET actor=excluded.actor,reason=excluded.reason,
                created=excluded.created,expires=excluded.expires,revision=excluded.revision
             WHERE current_restriction.expires <= statement_timestamp()
             RETURNING revision, floor(extract(epoch FROM expires)*1000)::bigint",table(mute));
        let (revision, ms): (i64, Option<i64>) = sqlx::query_as(&q)
            .bind(uid)
            .bind(actor)
            .bind(why)
            .bind(expiry)
            .bind(seconds)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Fault(409, "restriction_active"))?;
        until = Some(ms.unwrap_or(i64::MAX));
        let end = ms.map(|at| (at + 999) / 1000);
        result[key] = json!(true);
        result["revision"] = json!(revision);
        result["expires_at"] = json!(end);
        detail = json!({"reason":why,"expires_at":end,"revision":revision}).to_string();
        if mute {
            "muted"
        } else {
            "revoked"
        }
    } else if remove {
        let q=format!("DELETE FROM {} WHERE uid=$1 AND ($2::bigint IS NULL OR revision=$2) RETURNING revision",table(mute));
        let prior: Option<i64> = sqlx::query_scalar(&q)
            .bind(uid)
            .bind(expected)
            .fetch_optional(&mut *tx)
            .await?;
        if expected.is_some() && prior.is_none() {
            return Err(Fault(409, "revision_conflict"));
        }
        result[key] = json!(false);
        result["changed"] = json!(prior.is_some());
        detail = json!({"revision":prior}).to_string();
        if prior.is_some() {
            "changed"
        } else {
            "unchanged"
        }
    } else {
        "revoked"
    };
    let disconnect = matches!(op, "accounts.ban" | "accounts.kick");
    if disconnect {
        sqlx::query("UPDATE of_native_players SET reservation_epoch=greatest(epoch,reservation_epoch)+1 WHERE uid=$1")
            .bind(uid).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM of_native_tickets WHERE uid=$1")
            .bind(uid)
            .execute(&mut *tx)
            .await?;
    }
    audit(&mut tx, actor, op, Some(uid), outcome, &detail).await?;
    tx.commit().await?;
    if mute {
        moderation::set_mute(uid as u32, until);
    }
    if disconnect {
        result["kicked"] = json!(network::kick_through(uid as u32, epoch));
    }
    Ok(result)
}

pub(super) async fn incidents(db: &PgPool, v: &Value) -> Result<Value, Fault> {
    only(v, &["limit", "before", "state"])?;
    let state = match v.get("state") {
        None => "open",
        Some(Value::String(s))
            if matches!(s.as_str(), "open" | "resolved" | "dismissed" | "all") =>
        {
            s.as_str()
        }
        _ => return Err(Fault::bad()),
    };
    let n = number(v, "limit", 100)?.unwrap_or(40);
    let before = number(v, "before", i64::MAX)?.unwrap_or(i64::MAX);
    let mut tx = db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let open: i64 =
        sqlx::query_scalar("SELECT count(*) FROM of_native_incidents WHERE state='open'")
            .fetch_one(&mut *tx)
            .await?;
    let rows=sqlx::query(
        "SELECT i.id,i.feed_id,coalesce(p.public_label,p.uid) AS uid,p.slot,p.username,p.name,
            i.category,i.packet,i.peak,i.window_ms,i.occurrences,i.kicked,i.state,i.reviewer,i.note,i.revision,
            floor(extract(epoch FROM i.first_at))::bigint AS first,
            floor(extract(epoch FROM i.last_at))::bigint AS last,
            floor(extract(epoch FROM i.reviewed_at))::bigint AS reviewed
         FROM of_native_incidents i JOIN of_native_players p USING(uid)
         WHERE ($1='all' OR i.state=$1) AND i.feed_id<$2 ORDER BY i.feed_id DESC LIMIT $3")
        .bind(state).bind(before).bind(n+1).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    let next = (rows.len() > n as usize).then(|| rows[n as usize - 1].get::<i64, _>("feed_id"));
    let incidents:Vec<_>=rows.iter().take(n as usize).map(|r|json!({
        "id":r.get::<i64,_>("id"),"uid":r.get::<i64,_>("uid"),"username":r.get::<&str,_>("username"),
        "account_ref":r.get::<&str,_>("slot"),"nickname":r.get::<&str,_>("name"),
        "category":r.get::<&str,_>("category"),"packet_id":r.get::<i64,_>("packet"),
        "peak":r.get::<i64,_>("peak"),"window_ms":r.get::<i32,_>("window_ms"),
        "occurrences":r.get::<i64,_>("occurrences"),"kicked":r.get::<bool,_>("kicked"),
        "first_at":r.get::<i64,_>("first"),"last_at":r.get::<i64,_>("last"),
        "state":r.get::<&str,_>("state"),"reviewer":r.get::<&str,_>("reviewer"),
        "reviewed_at":r.get::<Option<i64>,_>("reviewed"),"note":r.get::<&str,_>("note"),
        "revision":r.get::<i64,_>("revision")
    })).collect();
    Ok(
        json!({"open_count":open,"incidents":incidents,"next_before":next,"dropped":moderation::dropped()}),
    )
}

pub(super) async fn review(db: &PgPool, actor: &str, v: &Value) -> Result<Value, Fault> {
    only(v, &["id", "revision", "state", "note"])?;
    let id = number(v, "id", i64::MAX)?.ok_or(Fault::bad())?;
    let revision = number(v, "revision", i64::MAX)?.ok_or(Fault::bad())?;
    let state = text(v, "state", 16)?;
    if !matches!(state, "resolved" | "dismissed") {
        return Err(Fault::bad());
    }
    let note = reason(v, "note")?;
    let mut tx = db.begin().await?;
    let uid: i64 = sqlx::query_scalar(
        "UPDATE of_native_incidents SET state=$1,reviewer=$2,note=$3,reviewed_at=now(),
         feed_id=nextval('of_incident_feed_revision'),revision=revision+1
         WHERE id=$4 AND revision=$5 AND state='open' RETURNING uid",
    )
    .bind(state)
    .bind(actor)
    .bind(note)
    .bind(id)
    .bind(revision)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Fault(409, "revision_conflict"))?;
    let detail = json!({"incident":id,"note":note});
    audit(
        &mut tx,
        actor,
        "incidents.review",
        Some(uid),
        state,
        &detail.to_string(),
    )
    .await?;
    tx.commit().await?;
    Ok(json!({"id":id,"state":state,"revision":revision+1}))
}
