//! Durable game-wide scrolling notices. A single realm lease owns the dispatcher.
use super::{actions, Fault};
use crate::{proto::GmNotice, runtime::Runtime, scene::Scene};
use prost::{bytes::Bytes, Message};
use serde_json::{json, Value};
use sqlx::{PgPool, Row};
use std::time::Duration;
use tokio::sync::{watch, Notify};

static CHANGED: Notify = Notify::const_new();

pub(super) fn packet(text: &str) -> Bytes {
    GmNotice {
        status: 1,
        notice: vec![text.to_owned()],
        ..Default::default()
    }
    .encode_to_vec()
    .into()
}

const RECORD: &str =
    "jsonb_build_object('id',seq::text,'message',message,'state',state,'actor',actor,
    'submitted',extract(epoch from created)::bigint,'scheduled_for',scheduled_for,
    'finished',extract(epoch from finished)::bigint,'recipients',recipients,'rejected',rejected)";

pub(super) async fn list(db: &PgPool, input: &Value) -> Result<Value, Fault> {
    let before = input.get("before").map(id).transpose()?.unwrap_or(i64::MAX);
    let limit = input
        .get("limit")
        .map_or(Some(30), Value::as_i64)
        .filter(|n| (1..=100).contains(n))
        .ok_or(Fault::bad())?;
    let sql =
        format!("SELECT {RECORD} FROM of_native_banners WHERE seq<$1 ORDER BY seq DESC LIMIT $2");
    let mut rows: Vec<Value> = sqlx::query_scalar(&sql)
        .bind(before)
        .bind(limit + 1)
        .fetch_all(db)
        .await?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    Ok(json!({"banners": rows, "has_more": more}))
}

fn id(v: &Value) -> Result<i64, Fault> {
    v.as_str()
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|n| *n > 0)
        .ok_or(Fault::bad())
}

pub(super) async fn change(
    db: &PgPool,
    actor: &str,
    name: &str,
    input: &Value,
) -> Result<Value, Fault> {
    let mut tx = db.begin().await?;
    let seq = if name == "banner.cancel" {
        actions::only(input, &["id"])?;
        let seq = id(&input["id"])?;
        let prior: String =
            sqlx::query_scalar("SELECT state FROM of_native_banners WHERE seq=$1 FOR UPDATE")
                .bind(seq)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(Fault(404, "not_found"))?;
        match prior.as_str() {
            "pending" => {
                sqlx::query("UPDATE of_native_banners SET state='cancelled',finished=clock_timestamp() WHERE seq=$1")
                    .bind(seq).execute(&mut *tx).await?;
                actions::audit(&mut tx, actor, name, None, "cancelled", &seq.to_string()).await?;
            }
            "cancelled" => {}
            _ => return Err(Fault(409, "already_dispatched")),
        }
        seq
    } else {
        actions::only(input, &["operation_id", "message", "scheduled_for"])?;
        let key = actions::text(input, "operation_id", 32)?;
        if key.len() != 32
            || !key
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(Fault::bad());
        }
        let message = actions::text(input, "message", 240)?.trim();
        if message.is_empty() {
            return Err(Fault::bad());
        }
        let when = input
            .get("scheduled_for")
            .map(|v| {
                v.as_i64()
                    .filter(|n| (1..=253402300799).contains(n))
                    .ok_or(Fault::bad())
            })
            .transpose()?;
        let inserted: Option<i64> = sqlx::query_scalar("INSERT INTO of_native_banners(actor,operation_id,message,scheduled_for,due)
            VALUES ($1,$2,$3,$4,coalesce(to_timestamp($4::bigint::double precision),clock_timestamp()))
            ON CONFLICT (actor,operation_id) DO NOTHING RETURNING seq")
            .bind(actor).bind(key).bind(message).bind(when).fetch_optional(&mut *tx).await?;
        if let Some(seq) = inserted {
            if when.is_some()
                && !sqlx::query_scalar::<_, bool>(
                    "SELECT due>created FROM of_native_banners WHERE seq=$1",
                )
                .bind(seq)
                .fetch_one(&mut *tx)
                .await?
            {
                return Err(Fault(400, "schedule_in_past"));
            }
            actions::audit(&mut tx, actor, name, None, "queued", &seq.to_string()).await?;
            seq
        } else {
            let row = sqlx::query("SELECT seq,message,scheduled_for FROM of_native_banners WHERE actor=$1 AND operation_id=$2")
                .bind(actor).bind(key).fetch_one(&mut *tx).await?;
            if row.get::<String, _>("message") != message
                || row.get::<Option<i64>, _>("scheduled_for") != when
            {
                return Err(Fault(409, "operation_id_conflict"));
            }
            row.get("seq")
        }
    };
    let record: Value = sqlx::query_scalar(&format!(
        "SELECT {RECORD} FROM of_native_banners WHERE seq=$1"
    ))
    .bind(seq)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    CHANGED.notify_one();
    Ok(record)
}

async fn distribute(scene: &Scene, message: String) -> (i32, i32) {
    let frame = crate::network::Broadcast::from_wire_ids(1722, packet(&message));
    let peers = scene.active_peers();
    let mut sent = 0;
    for group in peers.chunks(128) {
        for peer in group {
            if matches!(frame.try_offer(peer), Ok(true)) {
                sent += 1;
            }
        }
        tokio::task::yield_now().await;
    }
    (sent, peers.len() as i32 - sent)
}

async fn finish(db: &PgPool, last: &mut Option<(i64, i32, i32)>) -> Result<(), sqlx::Error> {
    // Persist a completed fan-out before claiming more work. A retry of this write
    // cannot enqueue another copy onto the same live connections.
    if let Some((seq, sent, rejected)) = *last {
        sqlx::query("UPDATE of_native_banners SET state='sent',finished=clock_timestamp(),recipients=$2,rejected=$3 WHERE seq=$1 AND state='sending'")
            .bind(seq).bind(sent).bind(rejected).execute(db).await?;
        *last = None;
    }
    Ok(())
}

async fn tick(
    db: &PgPool,
    scene: &Scene,
    last: &mut Option<(i64, i32, i32)>,
) -> Result<Duration, sqlx::Error> {
    finish(db, last).await?;
    let next: Option<(i64,String)> = sqlx::query_as("WITH picked AS (SELECT seq FROM of_native_banners
        WHERE state='pending' AND due<=statement_timestamp() ORDER BY due,seq LIMIT 1 FOR UPDATE SKIP LOCKED)
        UPDATE of_native_banners b SET state='sending' FROM picked WHERE b.seq=picked.seq RETURNING b.seq,b.message")
        .fetch_optional(db).await?;
    if let Some((seq, message)) = next {
        let (sent, rejected) = distribute(scene, message).await;
        *last = Some((seq, sent, rejected));
        return Ok(Duration::ZERO);
    }
    let ms: Option<i64> = sqlx::query_scalar(
        "SELECT greatest(0,ceil(extract(epoch from due-clock_timestamp())*1000))::bigint
        FROM of_native_banners WHERE state='pending' ORDER BY due,seq LIMIT 1",
    )
    .fetch_optional(db)
    .await?;
    Ok(Duration::from_millis(
        ms.unwrap_or(30_000).clamp(0, 30_000) as u64
    ))
}

pub(crate) async fn run(rt: &Runtime, mut stop: watch::Receiver<bool>) {
    // One independently bounded, generation-fenced connection. Timer sleeps never hold SQL connections.
    let pool = &rt.accounts.pool;
    let db = pool
        .options()
        .clone()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(2))
        .connect_lazy_with(
            pool.connect_options()
                .as_ref()
                .clone()
                .application_name("ofsf-banners")
                .options([("statement_timeout", "3s"), ("lock_timeout", "1s")]),
        );
    let mut resumed = false;
    let mut last = None;
    loop {
        if *stop.borrow() {
            break;
        }
        let work = async {
            if !resumed {
                // One generation-fenced dispatcher can recover a crashed predecessor or an
                // unacknowledged claim. A finished fan-out kept in last must be recorded first.
                finish(&db, &mut last).await?;
                sqlx::query("UPDATE of_native_banners SET state='pending' WHERE state='sending'")
                    .execute(&db)
                    .await?;
                resumed = true;
            }
            tick(&db, &rt.scene, &mut last).await
        }
        .await;
        let wait = match work {
            Ok(delay) => delay,
            Err(error) => {
                resumed = false;
                eprintln!("banner dispatch database error: {error}");
                Duration::from_secs(2)
            }
        };
        if *stop.borrow() {
            break;
        }
        if wait.is_zero() {
            continue;
        }
        tokio::select! { _=stop.changed()=>{}, _=CHANGED.notified()=>{}, _=tokio::time::sleep(wait)=>{} }
    }
    if let Err(error) = finish(&db, &mut last).await {
        eprintln!("banner dispatch shutdown receipt: {error}");
    }
}
