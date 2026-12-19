//! Only counts, authenticated role IDs, message numbers and timestamps leave
//! the reader. A slow inbox cannot make a room wait for a database connection.
use super::{now_ms, MUTES};
use sqlx::PgPool;
use std::sync::{
    atomic::{AtomicU64, Ordering::Relaxed},
    OnceLock,
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
    time::{self, Duration},
};

static PENDING: OnceLock<mpsc::Sender<Evidence>> = OnceLock::new();
static DROPPED: AtomicU64 = AtomicU64::new(0);
const BATCH: usize = 128;

pub(super) struct Evidence {
    uid: u32,
    category: &'static str,
    packet: u32,
    peak: u32,
    window_ms: i32,
    kicked: bool,
    at: i64,
}

impl Evidence {
    pub(super) fn new(
        uid: u32,
        category: &'static str,
        packet: u32,
        peak: u32,
        window_ms: i32,
        kicked: bool,
    ) -> Self {
        Self {
            uid,
            category,
            packet,
            peak,
            window_ms,
            kicked,
            at: now_ms(),
        }
    }
}

pub(super) fn offer(sample: Evidence) {
    if let Some(sender) = PENDING.get() {
        if sender.try_send(sample).is_err() {
            DROPPED.fetch_add(1, Relaxed);
        }
    }
}
pub(crate) fn dropped() -> u64 {
    DROPPED.load(Relaxed)
}

pub(crate) async fn start(
    db: PgPool,
    stop: watch::Receiver<bool>,
) -> anyhow::Result<JoinHandle<()>> {
    let (revision, config) = super::config::Settings::read(&db).await?;
    config.publish(revision);
    let rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT uid,coalesce(floor(extract(epoch FROM expires)*1000)::bigint,9223372036854775807)
         FROM of_native_mutes WHERE expires IS NULL OR expires>now()",
    )
    .fetch_all(&db)
    .await?;
    *MUTES.write().expect("mute index") = rows
        .into_iter()
        .map(|(uid, end)| (uid as u32, end))
        .collect();
    let (tx, rx) = mpsc::channel(2048);
    PENDING
        .set(tx)
        .map_err(|_| anyhow::anyhow!("inbox already started"))?;
    Ok(tokio::spawn(worker(db, rx, stop)))
}

async fn worker(db: PgPool, mut input: mpsc::Receiver<Evidence>, mut stop: watch::Receiver<bool>) {
    let mut sweep = time::interval(Duration::from_secs(600));
    sweep.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut batch = Vec::with_capacity(BATCH);
    loop {
        tokio::select! {
            biased;
            _ = stop.changed() => break,
            _ = sweep.tick() => {
                super::meter::expire_logins();
                let now=now_ms();
                MUTES.write().expect("mute index").retain(|_,end|*end>now);
                let _ = time::timeout(Duration::from_secs(2),sqlx::query(
                    "DELETE FROM of_native_incidents WHERE id IN
                    (SELECT id FROM of_native_incidents WHERE reviewed_at < now()-interval '30 days'
                    ORDER BY reviewed_at LIMIT 1000)").execute(&db)).await;
            }
            n = input.recv_many(&mut batch,BATCH) => {
                if n == 0 { return; }
                persist(&db,&mut batch).await;
            }
        }
    }
    input.close();
    while input.recv_many(&mut batch, BATCH).await > 0 {
        persist(&db, &mut batch).await;
    }
}

async fn persist(db: &PgPool, batch: &mut Vec<Evidence>) {
    let mut q = sqlx::QueryBuilder::<sqlx::Postgres>::new(
        "WITH sample(uid,category,packet,peak,window_ms,kicked,at_ms) AS (",
    );
    q.push_values(batch.iter(), |mut row, e| {
        row.push_bind(i64::from(e.uid))
            .push_bind(e.category)
            .push_bind(i64::from(e.packet))
            .push_bind(i64::from(e.peak))
            .push_bind(e.window_ms)
            .push_bind(e.kicked)
            .push_bind(e.at);
    });
    // One pending decision per account and category. Re-opening after review
    // allocates a new ID. Keep the sample with the highest rate, not raw count.
    q.push("), grouped AS (
         SELECT s.uid,s.category, min(s.at_ms) AS first_ms, max(s.at_ms) AS last_ms,
                count(*) AS samples, bool_or(s.kicked) AS kicked,
                (array_agg(s.packet ORDER BY s.peak::float8/s.window_ms DESC, s.at_ms DESC))[1] AS packet,
                (array_agg(s.peak ORDER BY s.peak::float8/s.window_ms DESC, s.at_ms DESC))[1] AS peak,
                (array_agg(s.window_ms ORDER BY s.peak::float8/s.window_ms DESC, s.at_ms DESC))[1] AS window_ms
         FROM sample s JOIN of_native_players p ON p.uid=s.uid GROUP BY s.uid,s.category)
         INSERT INTO of_native_incidents AS i(uid,category,packet,peak,window_ms,occurrences,first_at,last_at,kicked)
         SELECT uid,category,packet,peak,window_ms,samples,
                to_timestamp(first_ms/1000.0),to_timestamp(last_ms/1000.0),kicked FROM grouped
         ON CONFLICT(uid,category) WHERE state='open' DO UPDATE SET
            feed_id=excluded.feed_id, occurrences=i.occurrences+excluded.occurrences,
            last_at=greatest(i.last_at,excluded.last_at),kicked=i.kicked OR excluded.kicked,
            (packet,peak,window_ms)=(SELECT p,n,w FROM
                (VALUES (i.packet,i.peak,i.window_ms),(excluded.packet,excluded.peak,excluded.window_ms)) v(p,n,w)
                ORDER BY n::float8/w DESC LIMIT 1),
            revision=i.revision+1");
    let n = batch.len() as u64;
    if !matches!(
        time::timeout(Duration::from_secs(2), q.build().execute(db)).await,
        Ok(Ok(_))
    ) {
        DROPPED.fetch_add(n, Relaxed);
        eprintln!("moderation: could not persist {n} pending observations");
    }
    batch.clear();
}
