use rebuild_storage::{Balance, Delta, Error, Store};
use sha2::Digest;
use sqlx::PgPool;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::task::JoinSet;
use url::Url;

// Each explicit integration run owns a new database; the supplied database is used
// only for CREATE/DROP DATABASE. The role must have CREATEDB on a test cluster.
struct TestDb {
    owner: PgPool,
    name: String,
    url: Url,
    pool: PgPool,
    store: Store,
}

impl TestDb {
    async fn open(pool_size: u32) -> Self {
        let base =
            std::env::var("OF_REBUILD_TEST_DATABASE_URL").expect("test database URL required");
        let owner = PgPool::connect(&base).await.unwrap();
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!("ofsf_asset_test_{}_{nonce}", std::process::id());
        sqlx::query(&format!("CREATE DATABASE {name}"))
            .execute(&owner)
            .await
            .unwrap();
        let mut url = Url::parse(&base).unwrap();
        url.set_path(&name);
        let pool = PgPool::connect(url.as_str()).await.unwrap();
        let store = Store::connect(url.as_str(), pool_size).await.unwrap();
        store.migrate().await.unwrap();
        Self {
            owner,
            name,
            url,
            pool,
            store,
        }
    }

    async fn cleanup(self) {
        self.pool.close().await;
        drop(self.store);
        sqlx::query(&format!("DROP DATABASE {} WITH (FORCE)", self.name))
            .execute(&self.owner)
            .await
            .unwrap();
    }
}

#[tokio::test]
#[ignore = "requires OF_REBUILD_TEST_DATABASE_URL and hydrated legacy server"]
async fn stopped_realm_import() {
    let db = TestDb::open(2).await;
    let module = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let server = std::env::var_os("OF_REBUILD_LEGACY_SERVER")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| module.join("../../../OverField-Server"));
    let python = if cfg!(windows) {
        server.join("runtime-win64/python.exe")
    } else {
        "python3".into()
    };
    let result = std::process::Command::new(python)
        .arg("-B")
        .arg(module.join("tests/stopped_backup.py"))
        .arg(server)
        .arg(env!("CARGO_BIN_EXE_ofsf-assets"))
        .env("DATABASE_URL", db.url.as_str())
        .output()
        .unwrap();
    db.cleanup().await;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    println!("{}", String::from_utf8_lossy(&result.stdout));
}

#[tokio::test]
#[ignore = "requires OF_REBUILD_TEST_DATABASE_URL with CREATEDB"]
async fn asset_cli_end_to_end() {
    let db = TestDb::open(1).await;
    let run = |args: &[&str]| {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_ofsf-assets"))
            .env("DATABASE_URL", db.url.as_str())
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    run(&["init"]);
    run(&["create", "4001"]);
    assert_eq!(run(&["epoch", "4001"]).trim(), "1");
    run(&["publish", "winter", "104:12"]);
    let first: serde_json::Value =
        serde_json::from_str(&run(&["claim", "4001", "1", "winter"])).unwrap();
    assert_eq!(first["replayed"], false);
    assert_eq!(first["balances"][0]["quantity"], 12);
    assert_eq!(run(&["transfer", "4001", "1"]).trim(), "2");
    let again: serde_json::Value =
        serde_json::from_str(&run(&["claim", "4001", "2", "winter"])).unwrap();
    assert_eq!(again["replayed"], true);
    run(&["adjust", "4001", "2", "spend-1", "104:-2"]);
    let remaining: serde_json::Value = serde_json::from_str(&run(&["show", "4001"])).unwrap();
    assert_eq!(remaining[0]["quantity"], 10);
    let directory = std::env::temp_dir().join(&db.name);
    std::fs::create_dir(&directory).unwrap();
    let mut digest = sha2::Sha256::new();
    for name in ["roles.tsv", "stacks.tsv"] {
        std::fs::write(directory.join(name), []).unwrap();
        digest.update(name.as_bytes());
    }
    let hash = format!("{:x}", digest.finalize());
    let err = db
        .store
        .snapshot(&directory, &hash, &hash, &hash, false)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        Error::Snapshot("bootstrap requires an empty asset domain")
    ));
    assert_eq!(db.store.balances(4001).await.unwrap()[0].quantity, 10);
    for name in ["roles.tsv", "stacks.tsv"] {
        std::fs::remove_file(directory.join(name)).unwrap();
    }
    std::fs::remove_dir(directory).unwrap();
    db.cleanup().await;
}

fn change(item_id: i64, amount: i64) -> Delta {
    Delta { item_id, amount }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires OF_REBUILD_TEST_DATABASE_URL with CREATEDB"]
async fn transactions_fencing_and_replay() {
    let db = TestDb::open(12).await;
    let s = &db.store;
    s.migrate().await.unwrap();
    s.create_player(101).await.unwrap();
    s.create_player(102).await.unwrap();
    let grants = [change(311, 3), change(104, 10)];
    s.publish_campaign("launch", &grants).await.unwrap();
    s.publish_campaign("launch", &[grants[1], grants[0]])
        .await
        .unwrap();
    assert!(matches!(
        s.publish_campaign("launch", &[change(104, 11)]).await,
        Err(Error::Conflict)
    ));

    let mut callers = JoinSet::new();
    for _ in 0..64 {
        let store = s.clone();
        callers.spawn(async move { store.claim_campaign(101, 1, "launch").await.unwrap() });
    }
    let mut committed = 0;
    while let Some(reply) = callers.join_next().await {
        let receipt = reply.unwrap();
        assert_eq!(
            receipt.balances,
            vec![
                Balance {
                    item_id: 104,
                    quantity: 10
                },
                Balance {
                    item_id: 311,
                    quantity: 3
                }
            ]
        );
        committed += usize::from(!receipt.replayed);
    }
    assert_eq!(committed, 1);
    let spend = [change(104, -2), change(311, -2)];
    let first = s.apply(101, 1, "purchase-1", &spend).await.unwrap();
    // Commit can fail after PostgreSQL has emitted the result DataRow.
    // Clients must see the error and no item change, even with one wire round trip.
    sqlx::raw_sql(
        "CREATE FUNCTION ofsf_assets.test_commit_error() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN RAISE EXCEPTION 'commit rejected for integration test'; END $$;
         CREATE CONSTRAINT TRIGGER commit_fault AFTER INSERT ON ofsf_assets.operation
            DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
            WHEN (NEW.operation_key='mutation/fail-on-commit')
            EXECUTE FUNCTION ofsf_assets.test_commit_error()",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    assert!(matches!(
        s.apply(101, 1, "fail-on-commit", &[change(104, 99)]).await,
        Err(Error::Database(_))
    ));
    assert!(matches!(
        s.apply(101, 1, "purchase-1", &[change(104, -1)]).await,
        Err(Error::Conflict)
    ));
    assert!(matches!(
        s.apply(101, 1, "purchase-2", &[change(104, -1), change(311, -2)])
            .await,
        Err(Error::Insufficient)
    ));
    assert_eq!(s.balances(101).await.unwrap(), first.balances);
    assert!(matches!(
        s.apply(101, 1, "overflow", &[change(104, i64::MAX)]).await,
        Err(Error::Overflow)
    ));
    let (a, b) = tokio::join!(s.claim_epoch(101, 1), s.claim_epoch(101, 1));
    assert!(matches!(
        (a, b),
        (Ok(2), Err(Error::StaleEpoch)) | (Err(Error::StaleEpoch), Ok(2))
    ));
    assert!(matches!(
        s.apply(101, 1, "after-transfer", &spend).await,
        Err(Error::StaleEpoch)
    ));
    let replay = s
        .apply(101, 2, "purchase-1", &[spend[1], spend[0]])
        .await
        .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.balances, first.balances);
    assert_eq!(
        s.claim_campaign(101, 2, "launch").await.unwrap().balances[0].quantity,
        10
    );

    // Hold a DB row lock for A, grant B, then permit A to finish.
    let mut blocked = db.pool.begin().await.unwrap();
    sqlx::query("SELECT uid FROM ofsf_assets.player WHERE uid=101 FOR UPDATE")
        .execute(&mut *blocked)
        .await
        .unwrap();
    let mut delayed = JoinSet::new();
    for _ in 0..48 {
        let other = s.clone();
        delayed.spawn(async move {
            other
                .apply(101, 2, "pending", &[change(104, 1)])
                .await
                .unwrap()
        });
    }
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock'"
            ).fetch_one(&db.pool).await.unwrap();
            if waiting > 0 { assert_eq!(waiting, 1); break; }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    let independent =
        tokio::time::timeout(Duration::from_secs(2), s.claim_campaign(102, 1, "launch"))
            .await
            .unwrap()
            .unwrap();
    assert!(!independent.replayed);
    blocked.rollback().await.unwrap();
    let mut new_receipts = 0;
    while let Some(result) = delayed.join_next().await {
        new_receipts += usize::from(!result.unwrap().replayed);
    }
    assert_eq!(new_receipts, 1);
    // Failed and stale commands produced neither mutations nor receipts.
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM ofsf_assets.operation")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(count, 4);
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "explicit 10000-player PostgreSQL burst, requires OF_REBUILD_TEST_DATABASE_URL with CREATEDB"]
async fn simultaneous_campaign_10000() {
    const PLAYERS: i64 = 10_000;
    const POOL: u32 = 32;
    let db = TestDb::open(POOL).await;
    sqlx::query("INSERT INTO ofsf_assets.player(uid) SELECT generate_series(1,$1::bigint)")
        .bind(PLAYERS)
        .execute(&db.pool)
        .await
        .unwrap();
    db.store
        .publish_campaign("burst", &[change(104, 2)])
        .await
        .unwrap();
    let (start_tx, start_rx) = tokio::sync::watch::channel(None::<Instant>);
    let mut tasks = JoinSet::new();
    for uid in 1..=PLAYERS {
        let store = db.store.clone();
        let mut start_rx = start_rx.clone();
        tasks.spawn(async move {
            let scheduled = (*start_rx.wait_for(Option::is_some).await.unwrap()).unwrap();
            let receipt = store.claim_campaign(uid, 1, "burst").await;
            (scheduled.elapsed(), receipt)
        });
    }
    let scheduled = Instant::now();
    start_tx.send(Some(scheduled)).unwrap();
    let mut completed = Vec::new();
    let mut failed = Vec::new();
    while let Some(result) = tasks.join_next().await {
        let (duration, receipt) = result.unwrap();
        match receipt {
            Ok(r) => {
                assert!(!r.replayed);
                assert_eq!(r.balances[0].quantity, 2);
                completed.push(duration);
            }
            Err(e) => failed.push(e.to_string()),
        }
    }
    let elapsed = scheduled.elapsed();
    completed.sort_unstable();
    let percent = |p: usize| {
        completed
            .get((completed.len() * p).div_ceil(100).saturating_sub(1))
            .map(|d| d.as_secs_f64() * 1000.0)
    };
    let (receipts, exact_balances): (i64, i64) = sqlx::query_as(
        "SELECT
        (SELECT count(*) FROM ofsf_assets.operation WHERE operation_key='campaign/burst'),
        (SELECT count(*) FROM ofsf_assets.stack WHERE item_id=104 AND quantity=2)",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let (version, fsync, synchronous_commit): (String,String,String) = sqlx::query_as(
        "SELECT current_setting('server_version'),current_setting('fsync'),current_setting('synchronous_commit')")
        .fetch_one(&db.pool).await.unwrap();
    println!("postgres={version}, fsync={fsync}, synchronous_commit={synchronous_commit}, pool={POOL}, issued={PLAYERS}, completed={}, failures={}, exact_balances={exact_balances}, receipts={receipts}, wall_s={:.3}, committed_per_s={:.1}, common_release_p95_ms={:?}, common_release_p99_ms={:?}",
        completed.len(), failed.len(),elapsed.as_secs_f64(),completed.len() as f64/elapsed.as_secs_f64(),percent(95),percent(99));
    db.cleanup().await;
    assert!(failed.is_empty(), "first error: {:?}", failed.first());
    assert_eq!(receipts, PLAYERS);
    assert_eq!(exact_balances, PLAYERS);
}
