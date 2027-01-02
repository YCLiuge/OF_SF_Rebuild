//! Sample visits in bounded groups. Only rows confirmed by SQL become clean.
//! A later disconnect still has priority via (pose_epoch, pose_seq).
use super::{Ordering, Runtime};
use crate::{network::perf, scene::Pose};
use prost::Message;
use std::collections::HashMap;
use std::time::Instant;

type Session = (i64, i64); // uid, login epoch
type Pending = (Session, i64, Pose);

#[derive(Default)]
pub(super) struct Checkpoints {
    committed: HashMap<Session, Pose>,
    current: HashMap<Session, Pose>,
    pending: Vec<Pending>,
    resume_after: Option<Session>,
}

impl Checkpoints {
    fn observe(&mut self, session: Session, seq: i64, pose: Pose) {
        if self.committed.get(&session) != Some(&pose) {
            self.pending.push((session, seq, pose));
        }
        self.current.insert(session, pose);
    }

    /// A successful UPDATE can skip rows due to a newer write or a tutorial
    /// departure. RETURNING has no guaranteed order. Each reserved seq is unique.
    fn acknowledge(current: &mut HashMap<Session, Pose>, batch: &[Pending], mut written: Vec<i64>) {
        if batch.len() == written.len() {
            return;
        }
        written.sort_unstable();
        for (key, seq, _) in batch {
            if written.binary_search(seq).is_err() {
                current.remove(key);
            }
        }
    }

    fn finish(&mut self, confirmed: usize) {
        // A failed SQL call may have committed before the connection dropped.
        // Forget its baseline even if the player returns to an earlier position.
        for (key, _, _) in &self.pending[confirmed..] {
            self.current.remove(key);
        }
        self.pending.clear();
        std::mem::swap(&mut self.committed, &mut self.current);
        self.current.clear();
    }

    fn order_pending(&mut self) {
        self.pending.sort_unstable_by_key(|row| row.0);
        // Resume after a failed request without hammering an unavailable DB.
        // Sessions that left since the last tick need no special handling.
        if let Some(key) = self.resume_after.take() {
            let start = self.pending.partition_point(|row| row.0 <= key);
            self.pending.rotate_left(start);
        }
    }

    pub(super) async fn checkpoint_changed(&mut self, rt: &Runtime) {
        let started = Instant::now();
        let peers = rt.scene.active_peers();
        self.current.reserve(peers.len());
        for group in peers.chunks(128) {
            // Reserve the ordering before sampling (also for unchanged visits).
            let first = rt.pose_seq.fetch_add(group.len() as u64, Ordering::Relaxed) as i64;
            for (offset, peer) in group.iter().enumerate() {
                let key = (i64::from(peer.player.uid), peer.player.epoch);
                // A -> explicit write B -> A still needs to persist A. Consume
                // before sampling so later completions are seen next scan.
                if peer.take_checkpoint_dirty() {
                    self.committed.remove(&key);
                }
                if let Some(pose) = rt.scene.pose_sample(peer) {
                    self.observe(key, first + offset as i64, pose);
                }
            }
            tokio::task::yield_now().await;
        }
        drop(peers);
        self.order_pending();
        perf::CHECKPOINT_SCAN.record(started.elapsed());
        self.persist(&rt.accounts.pool).await;
    }

    async fn persist(&mut self, pool: &sqlx::PgPool) {
        // Always process the left subrange first so finish() can discard the
        // unattempted suffix. Only split on data/constraint errors. Eight
        // splits isolate one bad row among 256 with at most 16 extra calls.
        let mut confirmed = 0;
        let mut splits_left = 8;
        let mut end = 0;
        let mut right = Vec::new();
        while confirmed < self.pending.len() {
            if end == confirmed {
                end = right
                    .pop()
                    .unwrap_or_else(|| (confirmed + 256).min(self.pending.len()));
            }
            let batch = &self.pending[confirmed..end];
            let started = Instant::now();
            let result = write_batch(pool, batch).await;
            perf::CHECKPOINT_SQL.record(started.elapsed());
            match result {
                Ok(rows) => Self::acknowledge(&mut self.current, batch, rows),
                Err(error) if row_error(&error) && batch.len() == 1 => {
                    self.current.remove(&batch[0].0);
                    eprintln!("periodic checkpoint deferred an invalid row");
                }
                Err(error) if row_error(&error) && splits_left > 0 => {
                    splits_left -= 1;
                    right.push(end);
                    end = confirmed + batch.len() / 2;
                    continue;
                }
                Err(error) => {
                    // Two bad rows can exhaust the split budget in one tick.
                    // Resume *at* the first unsplit range: skipping past its
                    // end can repeat the same split forever in a full batch.
                    let cursor = if row_error(&error) {
                        self.pending[..confirmed].last()
                    } else {
                        // A failed request (e.g. connectivity) must not pin
                        // the entire realm behind a single batch.
                        batch.last()
                    };
                    self.resume_after = cursor.map(|row| row.0);
                    eprintln!("periodic pose checkpoint failed: {error}");
                    break;
                }
            }
            confirmed = end;
        }
        self.finish(confirmed);
    }
}

fn row_error(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|e| e.code())
        .is_some_and(|code| code.starts_with("22") || code.starts_with("23") || code == "P0001")
}

/// A disconnect is the last chance to save. Retry one transient failure
/// with exactly the same sequence so a successful first write is idempotent.
pub(super) async fn write_final<F, Fut>(mut write: F) -> Result<(), sqlx::Error>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<(), sqlx::Error>>,
{
    let Err(error) = write().await else {
        return Ok(());
    };
    let transient = match &error {
        sqlx::Error::Io(_) | sqlx::Error::PoolTimedOut => true,
        sqlx::Error::Database(db) => {
            matches!(db.code().as_deref(), Some("55P03" | "40001" | "40P01"))
        }
        _ => false,
    };
    if !transient {
        return Err(error);
    }
    tokio::time::timeout(std::time::Duration::from_millis(750), write())
        .await
        .unwrap_or(Err(error))
}

pub(super) async fn write_single<'a>(
    db: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    (uid, epoch): Session,
    seq: i64,
    pose: Pose,
) -> Result<(), sqlx::Error> {
    // OFFULLSAVE can move a new login to the plaza before its first 1005
    // advances pose_epoch. Older sessions must not clear that departure.
    sqlx::query("UPDATE of_native_players SET scene=$3,channel=$4,position=$5,rotation=$6,pose_epoch=$2,pose_seq=$7,full_departure_epoch=NULL,
        treasure_fields=treasure_fields | (CASE WHEN $3::int BETWEEN 2 AND 5 THEN 1 << $3::int ELSE 0 END)
        WHERE uid=$1 AND (pose_epoch,pose_seq)<($2,$7)
          AND (full_departure_epoch IS NULL OR full_departure_epoch<$2
               OR (full_departure_epoch=$2 AND $3<>100))")
        .bind(uid).bind(epoch).bind(pose.scene as i32).bind(i64::from(pose.channel))
        .bind(Pose::stored_position(pose.position)).bind(pose.rotation.encode_to_vec()).bind(seq)
        .execute(db).await?;
    Ok(())
}

async fn write_batch<'a>(
    db: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    batch: &[Pending],
) -> Result<Vec<i64>, sqlx::Error> {
    let mut uids = Vec::with_capacity(batch.len());
    let mut epochs = Vec::with_capacity(batch.len());
    let mut seqs = Vec::with_capacity(batch.len());
    let mut scenes = Vec::with_capacity(batch.len());
    let mut channels = Vec::with_capacity(batch.len());
    let mut pos = Vec::with_capacity(batch.len());
    let mut rot = Vec::with_capacity(batch.len());
    for &((uid, epoch), seq, pose) in batch {
        uids.push(uid);
        epochs.push(epoch);
        seqs.push(seq);
        scenes.push(pose.scene as i32);
        channels.push(i64::from(pose.channel));
        pos.push(Pose::stored_position(pose.position));
        rot.push(pose.rotation.encode_to_vec());
    }
    // The periodic scan is best effort. It can skip a row held by an
    // interactive transaction. RETURNING leaves that session dirty.
    sqlx::query_scalar(
        "WITH ready AS (
            SELECT v.* FROM unnest($1::bigint[], $2::bigint[], $3::bigint[], $4::int[],
                $5::bigint[], $6::bytea[], $7::bytea[]) v(id,e,q,s,c,p,r)
            JOIN of_native_players owner ON owner.uid=v.id
            WHERE (owner.pose_epoch,owner.pose_seq)<(v.e,v.q)
              AND (owner.full_departure_epoch IS NULL OR owner.full_departure_epoch<v.e
                   OR (owner.full_departure_epoch=v.e AND v.s<>100))
            FOR NO KEY UPDATE OF owner SKIP LOCKED
        )
        UPDATE of_native_players p SET scene=v.s,channel=v.c,position=v.p,rotation=v.r,
            pose_epoch=v.e,pose_seq=v.q,full_departure_epoch=NULL,
            treasure_fields=p.treasure_fields | (CASE WHEN v.s BETWEEN 2 AND 5 THEN 1 << v.s ELSE 0 END)
        FROM ready v WHERE p.uid=v.id
        RETURNING p.pose_seq"
    )
    .bind(uids).bind(epochs).bind(seqs).bind(scenes).bind(channels).bind(pos).bind(rot)
    .fetch_all(db).await
}

#[cfg(test)]
mod tests;
