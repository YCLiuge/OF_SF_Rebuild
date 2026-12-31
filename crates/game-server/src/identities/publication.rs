use super::Labels;
use sqlx::{PgPool, Postgres, Transaction};
use std::{
    cell::RefCell,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, LazyLock, RwLock,
    },
    time::Duration,
};
use tokio::sync::{watch, Mutex};

struct Snapshot {
    generation: u64,
    labels: Arc<Labels>,
}
static SNAPSHOT: LazyLock<RwLock<Snapshot>> = LazyLock::new(|| {
    RwLock::new(Snapshot {
        generation: 0,
        labels: Arc::default(),
    })
});
static GENERATION: AtomicU64 = AtomicU64::new(0);
static CURSOR: Mutex<i64> = Mutex::const_new(0);
thread_local! { static LOCAL:RefCell<Option<Snapshot>>=const{RefCell::new(None)}; }

// Keep synchronous tests of native and non-protobuf views on the same
// disposable index, without publishing aliases to parallel tests.
#[cfg(test)]
thread_local! { static TEST_ALIASES: RefCell<Option<Labels>> = const { RefCell::new(None) }; }

#[cfg(test)]
pub(crate) fn with_test_aliases(rows: &[(u32, u32, u32)], run: impl FnOnce()) {
    struct Restore(Option<Labels>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_ALIASES.set(self.0.take());
        }
    }
    let mut labels = Labels::default();
    for &(key, wire, label) in rows {
        labels.insert(key, wire, label);
    }
    let _restore = Restore(TEST_ALIASES.replace(Some(labels)));
    run();
}

pub(super) fn with_index<T>(action: impl FnOnce(Option<&Labels>) -> T) -> T {
    #[cfg(test)]
    if TEST_ALIASES.with_borrow(Option::is_some) {
        return TEST_ALIASES.with_borrow(|labels| action(labels.as_ref()));
    }
    let generation = GENERATION.load(Ordering::Acquire);
    if generation & 1 == 0 {
        return action(None);
    }
    LOCAL.with_borrow_mut(|slot| {
        if slot.as_ref().map(|s| s.generation) != Some(generation) {
            let current = SNAPSHOT.read().unwrap_or_else(|e| e.into_inner());
            *slot = Some(Snapshot {
                generation: current.generation,
                labels: current.labels.clone(),
            });
        }
        action(slot.as_ref().map(|s| s.labels.as_ref()))
    })
}

fn publish(labels: Labels) {
    let mut current = SNAPSHOT.write().unwrap_or_else(|e| e.into_inner());
    let generation =
        (current.generation & !1).wrapping_add(2) | u64::from(!labels.by_key.is_empty());
    *current = Snapshot {
        generation,
        labels: Arc::new(labels),
    };
    GENERATION.store(generation, Ordering::Release);
}

/// Startup loads a consistent base and change watermark before accepting connections.
pub(crate) async fn reload(db: &PgPool) -> Result<(), sqlx::Error> {
    let mut watermark = CURSOR.lock().await;
    let mut tx = db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let last =
        sqlx::query_scalar("SELECT coalesce(max(revision),0) FROM of_native_identity_changes")
            .fetch_one(&mut *tx)
            .await?;
    let rows:Vec<(i64,i64,i64)>=sqlx::query_as("SELECT uid,coalesce(wire_id,uid),coalesce(public_label,uid) FROM of_native_players WHERE wire_id IS NOT NULL OR public_label IS NOT NULL").fetch_all(&mut *tx).await?;
    tx.commit().await?;
    let mut labels = Labels::default();
    for (key, wire, label) in rows {
        labels.insert(key as u32, wire as u32, label as u32);
    }
    publish(labels);
    *watermark = last;
    Ok(())
}

pub(crate) async fn refresh(db: &PgPool) -> Result<(), sqlx::Error> {
    let mut watermark = CURSOR.lock().await;
    let rows:Vec<(i64,i64,i64,i64)>=sqlx::query_as("SELECT revision,uid,wire,label FROM of_native_identity_changes WHERE revision>$1 ORDER BY revision").bind(*watermark).fetch_all(db).await?;
    let Some(&(last, ..)) = rows.last() else {
        return Ok(());
    };
    let mut labels = SNAPSHOT
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .labels
        .as_ref()
        .clone();
    // A released alias can be reassigned before a disconnected reader catches up.
    for &(_, key, _, _) in &rows {
        labels.remove(key as u32);
    }
    for (_, key, wire, label) in rows {
        labels.insert(key as u32, wire as u32, label as u32);
    }
    publish(labels);
    *watermark = last;
    Ok(())
}

/// A caller dropping its HTTP connection cannot cancel an accepted commit. The
/// same transaction records the alias change, so a lost DB reply is recoverable.
pub(crate) async fn commit(
    db: &PgPool,
    tx: Transaction<'static, Postgres>,
) -> Result<(), sqlx::Error> {
    let db = db.clone();
    tokio::spawn(async move {
        tx.commit().await?;
        refresh(&db).await
    })
    .await
    .map_err(|error| sqlx::Error::Protocol(error.to_string()))?
}

pub(crate) async fn watch_changes(db: &PgPool, mut stop: watch::Receiver<bool>) {
    loop {
        tokio::select! {
            _=stop.wait_for(|stopping|*stopping)=>return,
            _=tokio::time::sleep(Duration::from_secs(2))=>{}
        }
        if let Err(error) = refresh(db).await {
            eprintln!("identity refresh will retry: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identities::Direction;
    use std::{sync::mpsc, thread};

    #[test]
    #[ignore = "Exercises process-wide publication; run with --ignored --test-threads=1"]
    fn every_worker_sees_published_generation_after_ack() {
        const KEY: u32 = 1_000_029;
        thread::scope(|scope| {
            let (answer, replies) = mpsc::channel();
            let mut workers = Vec::new();
            for _ in 0..4 {
                let (req, inbox) = mpsc::channel();
                workers.push(req);
                let answer = answer.clone();
                scope.spawn(move || {
                    while inbox.recv().is_ok() {
                        let pair = with_index(|cache| {
                            cache.map_or((KEY, KEY), |map| {
                                (
                                    map.number(KEY, false, Direction::Output),
                                    map.number(KEY, true, Direction::Output),
                                )
                            })
                        });
                        if answer.send(pair).is_err() {
                            break;
                        }
                    }
                });
            }
            for (wire, label) in [
                (KEY, KEY),
                (KEY, KEY + 1),
                (KEY + 2, KEY + 3),
                (KEY, KEY),
                (KEY + 4, KEY + 4),
            ] {
                let mut snapshot = Labels::default();
                snapshot.insert(KEY, wire, label);
                publish(snapshot);
                assert_eq!(
                    GENERATION.load(Ordering::Acquire) & 1,
                    u64::from((wire, label) != (KEY, KEY))
                );
                for req in &workers {
                    req.send(()).unwrap();
                }
                for _ in &workers {
                    assert_eq!(
                        replies.recv_timeout(Duration::from_secs(2)).unwrap(),
                        (wire, label)
                    );
                }
            }
        });
        publish(Labels::default());
    }
}
