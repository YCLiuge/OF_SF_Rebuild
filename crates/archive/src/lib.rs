//! PostgreSQL-backed native client preferences. The host passes authenticated role slots.
mod decor;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    Connection, PgConnection, PgPool, Postgres, Transaction,
};
use std::ffi::{c_char, CStr, CString};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;
use tokio::sync::{oneshot, Mutex};
use tokio::task::JoinHandle;

struct Lease {
    realm: String,
    nonce: i64,
    backend_pid: i32,
}

struct LeaseKeeper {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl LeaseKeeper {
    fn start(mut conn: PgConnection) -> Self {
        let (stop, mut shutdown) = oneshot::channel();
        let task = tokio::spawn(async move {
            loop {
                if tokio::time::timeout(Duration::from_secs(5), &mut shutdown)
                    .await
                    .is_ok()
                {
                    break;
                }
                let ping = sqlx::query("SELECT 1").execute(&mut conn);
                if !matches!(
                    tokio::time::timeout(Duration::from_secs(5), ping).await,
                    Ok(Ok(_))
                ) {
                    break;
                }
            }
            let _ = tokio::time::timeout(Duration::from_secs(3), conn.close()).await;
        });
        Self { stop, task }
    }
}

pub struct Archive {
    runtime: Runtime,
    pool: PgPool,
    binding: OnceLock<Lease>,
    lease_connection: Mutex<Option<LeaseKeeper>>,
    epoch: AtomicI64,
    reads: AtomicU64,
    writes: AtomicU64,
    failed: AtomicU64,
    durations: [AtomicU64; 8],
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    Decor {
        command: decor::Command,
    },
    Stats,
    RemoveSlot {
        slot: String,
    },
    Bind {
        create: bool,
    },
    Ready,
    Import {
        rows: Vec<(String, String, String)>,
    },
    Get {
        slot: String,
        key: String,
    },
    Put {
        slot: String,
        key: String,
        value: String,
    },
    Export {
        slot: String,
        after: Option<String>,
    },
}

impl Archive {
    async fn bind(&self, realm: &str, create: bool) -> Result<Value, sqlx::Error> {
        let mut holder = self.lease_connection.lock().await;
        if self.binding.get().is_some() {
            return Err(sqlx::Error::Protocol("handle_already_bound".into()));
        }
        // Keep session locks off the application pool. A pool of one still has
        // its entire configured capacity available for ordinary work.
        let options = self.pool.connect_options();
        let mut conn =
            tokio::time::timeout(Duration::from_secs(5), PgConnection::connect_with(&options))
                .await
                .map_err(|_| sqlx::Error::PoolTimedOut)??;
        // Server-side reclamation bounds a partitioned or paused owner's hold
        // even when the operating system has yet to detect the lost peer.
        sqlx::query("SET idle_session_timeout = '30s'")
            .execute(&mut conn)
            .await?;
        let held: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1,3931))")
                .bind(realm)
                .fetch_one(&mut conn)
                .await?;
        if !held {
            return Err(sqlx::Error::Protocol("realm_in_use".into()));
        }
        let (nonce, backend_pid): (i64, i32) = sqlx::query_as(
            "SELECT hashtextextended(gen_random_uuid()::text,3932),pg_backend_pid()",
        )
        .fetch_one(&mut conn)
        .await?;
        let held: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1::bigint)")
            .bind(nonce)
            .fetch_one(&mut conn)
            .await?;
        if !held {
            return Err(sqlx::Error::Protocol("lease_unavailable".into()));
        }
        let mut tx = conn.begin().await?;
        let schema_ready = "SELECT to_regclass('ofsf_preferences.retired_slots') IS NOT NULL";
        if !sqlx::query_scalar::<_, bool>(schema_ready)
            .fetch_one(&mut *tx)
            .await?
        {
            sqlx::query("SELECT pg_advisory_xact_lock(6177445001)")
                .execute(&mut *tx)
                .await?;
            if !sqlx::query_scalar::<_, bool>(schema_ready)
                .fetch_one(&mut *tx)
                .await?
            {
                // Install the complete version atomically, including on a ready
                // realm bound before retirements existed. Subsequent starts
                // need only the regular application table/function privileges.
                sqlx::raw_sql(include_str!("schema.sql"))
                    .execute(&mut *tx)
                    .await?;
            }
        }
        if create {
            sqlx::query(
                "INSERT INTO ofsf_preferences.realms(realm) VALUES ($1) ON CONFLICT DO NOTHING",
            )
            .bind(realm)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,3930))")
            .bind(realm)
            .execute(&mut *tx)
            .await?;
        let (ready, epoch): (bool, i64) = sqlx::query_as(
            "UPDATE ofsf_preferences.realms SET epoch=epoch+1 WHERE realm=$1 RETURNING ready,epoch",
        )
        .bind(realm)
        .fetch_one(&mut *tx)
        .await?;
        if !ready {
            sqlx::query("DELETE FROM ofsf_preferences.entries WHERE realm=$1")
                .bind(realm)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        self.epoch.store(epoch, Ordering::Release);
        *holder = Some(LeaseKeeper::start(conn));
        self.binding
            .set(Lease {
                realm: realm.to_owned(),
                nonce,
                backend_pid,
            })
            .map_err(|_| sqlx::Error::Protocol("handle_already_bound".into()))?;
        Ok(json!(ready))
    }

    // A private, random session lock distinguishes the actual binding even
    // after a database restart or a new owner. If we can acquire its shared
    // counterpart, the dedicated session has disappeared: fail closed.
    async fn check_lease(&self, tx: &mut Transaction<'_, Postgres>) -> Result<(), sqlx::Error> {
        let nonce = self.binding.get().ok_or(sqlx::Error::RowNotFound)?.nonce;
        let lost: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock_shared($1::bigint)")
            .bind(nonce)
            .fetch_one(&mut **tx)
            .await?;
        if lost {
            Err(sqlx::Error::RowNotFound)
        } else {
            Ok(())
        }
    }

    async fn check_active(
        &self,
        realm: &str,
        tx: &mut Transaction<'_, Postgres>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1,3930))")
            .bind(realm)
            .execute(&mut **tx)
            .await?;
        self.check_lease(tx).await?;
        sqlx::query("SELECT 1 FROM ofsf_preferences.realms WHERE realm=$1 AND epoch=$2 AND ready")
            .bind(realm)
            .bind(self.epoch.load(Ordering::Acquire))
            .fetch_one(&mut **tx)
            .await?;
        Ok(())
    }

    async fn execute(&self, realm: &str, request: Request) -> Result<Value, sqlx::Error> {
        if let Request::Bind { create } = request {
            return tokio::time::timeout(Duration::from_secs(20), self.bind(realm, create))
                .await
                .map_err(|_| sqlx::Error::PoolTimedOut)?;
        }
        let lease = self
            .binding
            .get()
            .filter(|lease| lease.realm == realm)
            .ok_or_else(|| sqlx::Error::Protocol("wrong_realm".into()))?;
        let db = &self.pool;
        match request {
            Request::Decor { command } => decor::execute(self, realm, command).await,
            Request::Stats => Ok(json!({
                "reads":self.reads.load(Ordering::Relaxed),"writes":self.writes.load(Ordering::Relaxed),
                "errors":self.failed.load(Ordering::Relaxed),
                "database_latency_bucket_upper_ms":[1,5,10,25,50,100,500,null],
                "database_latency_bucket_counts":self.durations.each_ref().map(|v|v.load(Ordering::Relaxed)),
                "pool_connections":db.size(),"idle_connections":db.num_idle(),"lease_backend_pid":lease.backend_pid
            })),
            Request::RemoveSlot { slot } => {
                let mut tx = db.begin().await?;
                self.check_active(realm, &mut tx).await?;
                sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1 || ':' || $2,3933))")
                    .bind(realm)
                    .bind(&slot)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("INSERT INTO ofsf_preferences.retired_slots VALUES($1,$2) ON CONFLICT DO NOTHING")
                    .bind(realm).bind(&slot).execute(&mut *tx).await?;
                sqlx::query("DELETE FROM ofsf_preferences.entries WHERE realm=$1 AND slot=$2")
                    .bind(realm)
                    .bind(&slot)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("DELETE FROM ofsf_preferences.roles WHERE realm=$1 AND slot=$2")
                    .bind(realm)
                    .bind(slot)
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
                Ok(Value::Null)
            }
            Request::Bind { .. } => unreachable!(),
            Request::Ready => {
                sqlx::query("UPDATE ofsf_preferences.realms SET ready=true WHERE realm=$1 AND epoch=$2 AND NOT pg_try_advisory_xact_lock_shared($3::bigint) RETURNING 1")
                    .bind(realm).bind(self.epoch.load(Ordering::Acquire)).bind(lease.nonce).fetch_one(db).await?;
                Ok(Value::Null)
            }
            Request::Import { rows } => {
                let mut tx = db.begin().await?;
                self.check_lease(&mut tx).await?;
                let ready: bool = sqlx::query_scalar("SELECT ready FROM ofsf_preferences.realms WHERE realm=$1 AND epoch=$2 FOR UPDATE")
                    .bind(realm).bind(self.epoch.load(Ordering::Acquire)).fetch_one(&mut *tx).await?;
                if ready {
                    return Err(sqlx::Error::Protocol("already activated".into()));
                }
                let slots: Vec<_> = rows.iter().map(|(s, _, _)| s.as_str()).collect();
                let keys: Vec<_> = rows.iter().map(|(_, k, _)| k.as_bytes()).collect();
                let values: Vec<_> = rows.iter().map(|(_, _, v)| v.as_bytes()).collect();
                sqlx::query("INSERT INTO ofsf_preferences.roles SELECT DISTINCT $1,s FROM unnest($2::text[]) s ON CONFLICT DO NOTHING")
                    .bind(realm).bind(&slots).execute(&mut *tx).await?;
                sqlx::query("INSERT INTO ofsf_preferences.entries SELECT $1,s,k,v FROM unnest($2::text[], $3::bytea[], $4::bytea[]) t(s,k,v)")
                    .bind(realm).bind(slots).bind(keys).bind(values).execute(&mut *tx).await?;
                tx.commit().await?;
                Ok(Value::Null)
            }
            Request::Get { slot, key } => {
                let value: Option<Vec<u8>> = sqlx::query_scalar("SELECT (SELECT value FROM ofsf_preferences.entries WHERE realm=$1 AND slot=$2 AND key=$3) FROM ofsf_preferences.realms WHERE realm=$1 AND epoch=$4 AND ready AND NOT pg_try_advisory_xact_lock_shared($5::bigint)")
                    .bind(realm).bind(slot).bind(key.as_bytes()).bind(self.epoch.load(Ordering::Acquire)).bind(lease.nonce).fetch_one(db).await?;
                Ok(json!(value.map(String::from_utf8).transpose().map_err(
                    |_| sqlx::Error::Protocol("invalid UTF-8".into())
                )?))
            }
            Request::Put { slot, key, value } => {
                if key.len() > 256 || value.len() > 32768 {
                    return Ok(json!(false));
                }
                let stored: bool =
                    sqlx::query_scalar("SELECT ofsf_preferences.put($1,$2,$3,$4,$5) WHERE NOT pg_try_advisory_xact_lock_shared($6::bigint)")
                        .bind(realm)
                        .bind(self.epoch.load(Ordering::Acquire))
                        .bind(slot)
                        .bind(key.as_bytes())
                        .bind(value.as_bytes())
                        .bind(lease.nonce)
                        .fetch_one(db)
                        .await?;
                Ok(json!(stored))
            }
            Request::Export { slot, after } => {
                let mut tx = db.begin().await?;
                self.check_active(realm, &mut tx).await?;
                let rows: Vec<(Vec<u8>,Vec<u8>)> = sqlx::query_as("SELECT key,value FROM ofsf_preferences.entries WHERE realm=$1 AND slot=$2 AND ($3::bytea IS NULL OR key>$3) ORDER BY key LIMIT 64")
                    .bind(realm).bind(slot).bind(after.as_deref().map(str::as_bytes)).fetch_all(&mut *tx).await?;
                tx.commit().await?;
                let mut out = Vec::with_capacity(rows.len());
                for (k, v) in rows {
                    let decode = |s| {
                        String::from_utf8(s)
                            .map_err(|_| sqlx::Error::Protocol("invalid UTF-8".into()))
                    };
                    out.push((decode(k)?, decode(v)?));
                }
                Ok(json!(out))
            }
        }
    }
}

/// # Safety
/// The DSN must point at a NUL-terminated string for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn archive_open(dsn: *const c_char, size: u32) -> *mut Archive {
    let open = || {
        if dsn.is_null() || !(1..=256).contains(&size) {
            return None;
        }
        let dsn = CStr::from_ptr(dsn).to_str().ok()?;
        let options = dsn
            .parse::<PgConnectOptions>()
            .ok()?
            .options([("statement_timeout", "10000"), ("lock_timeout", "5000")]);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .ok()?;
        let pool = runtime
            .block_on(async {
                PgPoolOptions::new()
                    .max_connections(size)
                    .acquire_timeout(Duration::from_secs(5))
                    .connect_with(options)
                    .await
            })
            .ok()?;
        Some(Box::into_raw(Box::new(Archive {
            runtime,
            pool,
            binding: OnceLock::new(),
            lease_connection: Mutex::new(None),
            epoch: AtomicI64::new(0),
            reads: AtomicU64::new(0),
            writes: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            durations: Default::default(),
        })))
    };
    std::panic::catch_unwind(open)
        .ok()
        .flatten()
        .unwrap_or(std::ptr::null_mut())
}

/// # Safety
/// Handle must remain live throughout all concurrent calls. Inputs are NUL-terminated UTF-8.
#[no_mangle]
pub unsafe extern "C" fn archive_call(
    handle: *const Archive,
    realm: *const c_char,
    body: *const c_char,
) -> *mut c_char {
    let run = || {
        if handle.is_null() || realm.is_null() || body.is_null() {
            return None;
        }
        let store = &*handle;
        let realm = CStr::from_ptr(realm).to_str().ok()?;
        let request = serde_json::from_slice(CStr::from_ptr(body).to_bytes()).ok()?;
        let counter = match &request {
            Request::Get { .. } => Some(&store.reads),
            Request::Put { .. } => Some(&store.writes),
            _ => None,
        };
        let started = Instant::now();
        let reply = store.runtime.block_on(store.execute(realm, request));
        if let Some(counter) = counter {
            counter.fetch_add(1, Ordering::Relaxed);
            let micros = started.elapsed().as_micros();
            let bucket =
                [1000, 5000, 10000, 25000, 50000, 100000, 500000].partition_point(|v| *v < micros);
            store.durations[bucket].fetch_add(1, Ordering::Relaxed);
            if reply.is_err() {
                store.failed.fetch_add(1, Ordering::Relaxed);
            }
        }
        let output = match reply {
            Ok(value) => json!({"value":value}),
            Err(sqlx::Error::RowNotFound) => json!({"error":"55000"}),
            Err(sqlx::Error::Protocol(code))
                if matches!(
                    code.as_str(),
                    "realm_in_use" | "wrong_realm" | "handle_already_bound" | "lease_unavailable"
                ) =>
            {
                json!({"error":code})
            }
            Err(e) => {
                json!({"error":e.as_database_error().and_then(|db|db.code()).as_deref().unwrap_or("storage_unavailable")})
            }
        };
        Some(CString::new(output.to_string()).ok()?.into_raw())
    };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
        .ok()
        .flatten()
        .unwrap_or(std::ptr::null_mut())
}

/// # Safety
/// Takes ownership of exactly one response returned by archive_call.
#[no_mangle]
pub unsafe extern "C" fn archive_free_reply(value: *mut c_char) {
    if !value.is_null() {
        drop(CString::from_raw(value));
    }
}

/// # Safety
/// All clients must have stopped using this handle.
#[no_mangle]
pub unsafe extern "C" fn archive_close(handle: *mut Archive) {
    if !handle.is_null() {
        let store = Box::from_raw(handle);
        store.runtime.block_on(async {
            store.pool.close().await;
            if let Some(keeper) = store.lease_connection.lock().await.take() {
                let _ = keeper.stop.send(());
                let _ = keeper.task.await;
            }
        });
    }
}
