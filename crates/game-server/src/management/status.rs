use super::Page;
use crate::{network, runtime::Runtime};
use anyhow::Result;
use serde_json::{json, Value};
use sqlx::{PgPool, Row};
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

struct Online {
    uid: u32,
    nickname: String,
    scene: u32,
    channel: u32,
}
struct Snapshot {
    at: Instant,
    online: BTreeMap<u32, Online>,
    online_uids: Vec<i64>,
    pages: Mutex<BTreeMap<(String, i64, i64), Value>>,
    role_count: i64,
    played_count: i64,
    database: Value,
    overview: tokio::sync::OnceCell<super::overview::Overview>,
}

pub(super) struct Manager {
    rt: Arc<Runtime>,
    pub(super) deck: Arc<super::deck::Control>,
    pub(super) db: PgPool,
    pub(super) admission: Arc<rebuild_gateway::Admission>,
    boot: Instant,
    game_threads: usize,
    listeners: (std::net::SocketAddr, std::net::SocketAddr),
    snapshot: Mutex<Option<Arc<Snapshot>>>,
}

impl Manager {
    pub(super) fn home_names(&self) -> crate::housing::HomeNames<'_> {
        self.rt.home_names()
    }

    pub(super) fn partners(&self) -> &crate::scene::partners::Hub {
        &self.rt.scene.partners
    }

    pub(super) async fn warn_update(
        &self,
        db: &PgPool,
        actor: &str,
        v: &Value,
    ) -> Result<Value, super::Fault> {
        super::actions::only(v, &["operation_id"])?;
        let id = super::actions::text(v, "operation_id", 32)?;
        if id.len() != 32
            || !id
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        {
            return Err(super::Fault::bad());
        }
        let mut tx = db.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(6177445128)")
            .execute(&mut *tx)
            .await?;
        let prior:Option<(String,i32,i32)>=sqlx::query_as("SELECT operation_id,recipients,greatest(0,ceil(extract(epoch FROM deadline-clock_timestamp())))::integer
            FROM of_native_update_warning WHERE singleton").fetch_optional(&mut *tx).await?;
        if let Some((op, count, remaining)) = prior {
            if op == id {
                return Ok(json!({"remaining_seconds":remaining,"recipients":count}));
            }
            if remaining > 0 {
                return Err(super::Fault(409, "state_busy"));
            }
        }
        if super::shutdown::stopping() { return Err(super::Fault(409,"state_busy")); }
        let count = self.rt.scene.active_count() as i32;
        let deadline:i64=sqlx::query_scalar("INSERT INTO of_native_update_warning VALUES(true,$1,clock_timestamp()+interval '120 seconds',$2)
            ON CONFLICT(singleton) DO UPDATE SET operation_id=excluded.operation_id,deadline=excluded.deadline,recipients=excluded.recipients
            RETURNING ceil(extract(epoch FROM deadline)*1000)::bigint")
            .bind(id).bind(count).fetch_one(&mut *tx).await?;
        super::actions::audit(&mut tx, actor, "update-warning", None, "issued", id).await?;
        tx.commit().await?;
        // Include peers who completed entry while the audit transaction committed.
        super::shutdown::issue_warning(&self.rt.scene,deadline).await;
        Ok(json!({"remaining_seconds":120,"recipients":count}))
    }
    pub(super) async fn resize(
        &self,
        db: &PgPool,
        actor: &str,
        v: &Value,
    ) -> Result<Value, super::Fault> {
        static ORDER: Mutex<()> = Mutex::const_new(());
        super::actions::only(v, &["limit"])?;
        let limit = v["limit"]
            .as_i64()
            .filter(|n| (1..=1000000).contains(n))
            .ok_or(super::Fault::bad())? as i32;
        let _order = ORDER.lock().await;
        let mut tx = db.begin().await?;
        sqlx::query("INSERT INTO of_native_capacity(singleton,lim) VALUES(true,$1) ON CONFLICT(singleton) DO UPDATE SET lim=excluded.lim")
            .bind(limit).execute(&mut *tx).await?;
        super::actions::audit(
            &mut tx,
            actor,
            "capacity.set",
            None,
            "changed",
            &limit.to_string(),
        )
        .await?;
        tx.commit().await?;
        self.admission.resize(limit as usize);
        Ok(json!({"limit":limit,"used":self.admission.usage().1}))
    }
    pub(super) fn new(
        rt: Arc<Runtime>,
        db: PgPool,
        admission: Arc<rebuild_gateway::Admission>,
        listeners: (std::net::SocketAddr, std::net::SocketAddr),
        game_threads: usize,
    ) -> Self {
        Self {
            deck: Arc::new(super::deck::Control::new(rt.clone())),
            rt,
            db,
            admission,
            boot: Instant::now(),
            game_threads,
            listeners,
            snapshot: Mutex::new(None),
        }
    }
    pub(super) async fn invalidate(&self) {
        self.snapshot.lock().await.take();
    }
    async fn sample(&self) -> Result<Arc<Snapshot>> {
        let mut cache = self.snapshot.lock().await;
        if let Some(s) = cache
            .as_ref()
            .filter(|s| s.at.elapsed() < Duration::from_secs(5))
        {
            return Ok(s.clone());
        }
        let rt = self.rt.clone();
        // Copy room membership off the async I/O workers once per cache interval.
        // Store labels and IDs, releasing all socket and scene references after sampling.
        let world = tokio::task::spawn_blocking(move || {
            let mut active = BTreeMap::new();
            for peer in rt.scene.active_peers() {
                if let Some(((scene, channel), nickname)) = rt.scene.online_summary(&peer) {
                    let uid = peer.player.uid;
                    active.insert(
                        uid,
                        Online {
                            uid,
                            nickname,
                            scene,
                            channel,
                        },
                    );
                }
            }
            active
        });
        let row=sqlx::query("SELECT current_database() AS db, current_setting('server_version') AS version,
            pg_database_size(current_database()) AS bytes,
            (SELECT count(*) FROM of_native_players) AS roles,
            (SELECT count(*) FROM of_native_players WHERE last_join > 0) AS played,
            (SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock') AS lock_waiters,
            (SELECT greatest(0,reltuples::bigint) FROM pg_class WHERE oid='of_native_archive'::regclass) AS archive_estimate,
            (SELECT xact_commit FROM pg_stat_database WHERE datname=current_database()) AS commits,
            (SELECT xact_rollback FROM pg_stat_database WHERE datname=current_database()) AS rollbacks")
            .fetch_one(&self.db).await?;
        let online = world.await?;
        let online_uids = online.keys().map(|&id| i64::from(id)).collect();
        let next = Arc::new(Snapshot {
            at: Instant::now(),
            online,
            online_uids,
            pages: Mutex::new(BTreeMap::new()),
            overview: tokio::sync::OnceCell::new(),
            role_count: row.get("roles"),
            played_count: row.get("played"),
            database: json!({"backend":"postgresql","name":row.get::<String,_>("db"),"version":row.get::<String,_>("version"),
                "total_bytes":row.get::<i64,_>("bytes"),"archive_estimated_rows":row.get::<i64,_>("archive_estimate"),
                "lock_waiters":row.get::<i64,_>("lock_waiters"),"committed_transactions":row.get::<i64,_>("commits"),
                "rolled_back_transactions":row.get::<i64,_>("rollbacks")}),
        });
        *cache = Some(next.clone());
        Ok(next)
    }
    pub(super) async fn run(&self, name: &str, page: Page, show_players: bool) -> Result<Value> {
        let network = network::metrics();
        let (limit, used) = self.admission.usage();
        let capacity = json!({"limit":limit,"used":used});
        if name == "capacity.get" {
            return Ok(capacity);
        }
        let snapshot = self.sample().await?;
        let s = &snapshot;
        let age = s.at.elapsed().as_millis() as u64;
        let status = json!({"state":"postgresql","lifecycle":"running","initialized":true,"accounts":s.role_count,"characters":s.played_count});
        match name {
            "realm.status" => Ok(status),
            "realm.telemetry" => {
                let pool = &self.rt.accounts.pool;
                let (queued, slots) = self.rt.chat.queue_usage();
                let overview = s.overview.get_or_try_init(|| super::overview::read(&self.db)).await?;
                let mut counts = overview.counts.clone();
                counts["accounts"] = json!(s.role_count);
                counts["online"] = json!(s.online.len());
                counts["online_characters"] = json!(s.online.len());
                let recent = if show_players {
                    let mut page = self.directory(s, Page { query: String::new(), offset: 0, limit: 8 }).await?;
                    page["accounts"].take()
                } else { Value::Null };
                Ok(
                    json!({"status":status,"capacity":capacity,"database":s.database,
                    "runtime":{"engine":"rust","backend":"tokio-postgresql","pid":std::process::id(),
                        "registration":if self.rt.accounts.registration_open() {"open"} else {"closed"},
                        "registration_limits":self.rt.accounts.registration_limits(),
                        "fresh_launch_limits":self.rt.accounts.fresh_launch_limits(),
                        "bind":self.listeners.0.ip().to_string(),"http_port":self.listeners.0.port(),"game_port":self.listeners.1.port(),
                        "worker_threads":self.game_threads,
                        "admin_worker_threads":tokio::runtime::Handle::current().metrics().num_workers(),
                        "logical_cpus":std::thread::available_parallelism().map(|n|n.get()).ok(),
                        "password_workers":self.rt.accounts.password_workers(),
                        "uptime_seconds":self.boot.elapsed().as_secs(),"snapshot_age_ms":age,
                        "requests":self.rt.requests(),"unimplemented_requests":self.rt.unimplemented(),"frequent_missing_requests":self.rt.telemetry.busiest_missing()},
                    "storage":{"total_bytes":s.database["total_bytes"],"game_bytes":s.database["total_bytes"]},
                    "counts":counts,"world":overview.world,"recent_players":recent,"plaza_requests":self.rt.telemetry.plaza_activity(),
                    "scene_fanout":crate::telemetry::room_activity(),
                    "garden_cache":crate::scene::garden_stats(),
                    "persistence":{"preference_ack":"after_commit","game_pool_size":pool.size(),
                        "game_pool_idle":pool.num_idle(),"game_pool_limit":pool.options().get_max_connections(),
                        "admin_pool_limit":2,"moderation_write_pool_limit":2,"chat_queued_commands_and_publications":queued,
                        "chat_queue_slots":slots},
                    "network":{"charged_input_bytes":network.charged_input_bytes,"game_connections":network.used,
                        "slow_stages":crate::network::slow_stages(),
                        "performance":crate::network::perf::report(),
                        "tls_connections":network.tls_connections,"tls_admission_rejections":network.tls_admission_rejections,
                        "shared_queued_output_bytes":network.queued_output_bytes,
                        "pressure_closes":network.pressure_closes,"admission_rejections":network.admission_rejections}}),
                )
            }
            "realm.online" => {
                let filter = page.query.to_lowercase();
                let found: Vec<_> = s
                    .online
                    .values()
                    .filter(|o| {
                        filter.is_empty()
                            || o.nickname.to_lowercase().contains(&filter)
                            || crate::identities::public(o.uid)
                                .to_string()
                                .contains(&filter)
                    })
                    .collect();
                let rows:Vec<_>=found.iter().skip(page.offset as usize).take(page.limit as usize)
                    .map(|o|json!({"uid":crate::identities::public(o.uid),"nickname":o.nickname,"scene":o.scene,"channel":crate::identities::public(o.channel)})).collect();
                Ok(json!({"total":found.len(),"players":rows,"snapshot_age_ms":age}))
            }
            "accounts.list" => self.directory(s, page).await,
            _ => unreachable!(),
        }
    }
    async fn directory(&self, s: &Snapshot, page: Page) -> Result<Value> {
        let query = format!("%{}%", page.query);
        let key = (page.query, page.offset, page.limit);
        let mut pages = s.pages.lock().await;
        if let Some(value) = pages.get(&key) {
            let mut page = value.clone();
            page["snapshot_age_ms"] = json!(s.at.elapsed().as_millis() as u64);
            return Ok(page);
        }
        // Both queries run read-only on a dedicated pool. The game never scans
        // its online sockets or waits on an operator's directory query.
        let mut tx = self.db.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await?;
        let total = sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM of_native_players
                WHERE username ILIKE $1 OR name ILIKE $1 OR coalesce(public_label,uid)::text LIKE $1",
        )
        .bind(&query)
        .fetch_one(&mut *tx)
        .await?;
        let mut select = super::directory::summary_query(", online.uid IS NOT NULL AS present");
        select.push(" LEFT JOIN unnest(").push_bind(&s.online_uids)
            .push("::bigint[]) AS online(uid) ON p.uid=online.uid WHERE p.username ILIKE ")
            .push_bind(query)
            .push(" OR p.name ILIKE $2 OR coalesce(p.public_label,p.uid)::text LIKE $2
            ORDER BY present DESC,last_active DESC,lower(p.username),p.uid LIMIT ")
            .push_bind(page.limit).push(" OFFSET ").push_bind(page.offset);
        let rows = select.build().fetch_all(&mut *tx).await?;
        tx.commit().await?;
        let accounts: Vec<_> = rows.iter()
            .map(|row| super::directory::summary(row, row.get("present"))).collect();
        let result = json!({"total":total,"accounts":accounts,"snapshot_age_ms":s.at.elapsed().as_millis() as u64});
        if pages.len() < 32 {
            pages.insert(key, result.clone());
        }
        Ok(result)
    }
}
