use crate::accounts::{self, import, sdk, Accounts, Failure};
use crate::{economy, identities, proto};
use anyhow::{anyhow, ensure, Result};
use prost::Message;
use serde_json::{json, Value};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::PgPool;
use std::{collections::HashSet, env, path::PathBuf, sync::Arc, time::Instant};

fn failed(e: Failure) -> anyhow::Error {
    anyhow!("{} {}", e.0, e.1)
}

async fn isolated() -> Result<PgPool> {
    let user = env::var("OFSF_TEST_LABEL_USER")?;
    let expected = PathBuf::from(env::var("OFSF_TEST_LABEL_ROOT")?).canonicalize()?;
    ensure!(user.starts_with("fixture_") && expected.ends_with("cluster"));
    let options = PgConnectOptions::new()
        .host("127.0.0.1")
        .port(env::var("OFSF_TEST_LABEL_PORT")?.parse()?)
        .username(&user)
        .password(&env::var("OFSF_TEST_LABEL_PASSWORD")?)
        .database("postgres")
        .ssl_mode(PgSslMode::Disable);
    let pool = PgPoolOptions::new()
        .max_connections(12)
        .connect_with(options)
        .await?;
    let (directory, empty): (String, bool) = sqlx::query_as(
        "SELECT current_setting('data_directory'),to_regclass('public.of_native_players') IS NULL",
    )
    .fetch_one(&pool)
    .await?;
    ensure!(PathBuf::from(directory).canonicalize()? == expected && empty);
    for sql in [
        include_str!("../../schema.sql"),
        include_str!("../../schema.sql"),
        include_str!("../../social.sql"),
        include_str!("../../management/policy.sql"),
        include_str!("../import/schema.sql"),
        include_str!("../import/fishing_recovery/schema.sql"),
        include_str!("../../economy/schema.sql"),
    ] {
        sqlx::raw_sql(sql).execute(&pool).await?;
    }
    sdk::migrate(&pool).await?;
    let starter =
        serde_json::from_slice(include_bytes!("../../../content/starter-inventory.json"))?;
    economy::prepare_starter(&pool, &starter).await?;
    identities::reload(&pool).await?;
    Ok(pool)
}

async fn sdk_login(a: &Accounts, identity: &str) -> Result<u32> {
    let p = sdk::test_login(a, identity, true)
        .await
        .map_err(failed)?
        .ok_or_else(|| anyhow!("missing SDK player"))?;
    Ok(p.uid)
}

async fn seed(db: &PgPool, start: i64, end: i64) -> Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(0,3951)")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "WITH receipts AS (
      INSERT INTO of_native_management_audit(actor,operation,uid,outcome,detail)
      SELECT 'fixture','accounts.delete',i,'deleted','reviewed'
      FROM generate_series($1::bigint,$2::bigint) i RETURNING seq,uid)
      INSERT INTO of_native_recovered_labels(label,evidence_sha256,audit_seq)
      SELECT uid,repeat('a',64),seq FROM receipts",
    )
    .bind(start)
    .bind(end)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn issued(db: &PgPool) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM of_native_recovered_labels WHERE claimed_uid IS NOT NULL",
    )
    .fetch_one(db)
    .await?)
}

async fn launch(a: &Accounts, reply: &Value) -> Result<u32> {
    let (_, game) = a
        .request(
            "launch",
            json!({"slot":reply["slot"],"ticket":reply["ticket"]}),
            None,
        )
        .await
        .map_err(failed)?;
    let ticket = game["ticket"].as_str().unwrap();
    let p = a.consume(ticket, reply["slot"].as_str()).await?.unwrap();
    assert!(a.consume(ticket, None).await?.is_none());
    Ok(p.uid)
}

async fn import_denied(db: &PgPool, owner: u32, label: u32) -> Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(0,3951)")
        .execute(&mut *tx)
        .await?;
    assert!(matches!(
        import::test_identity(&mut tx, owner.into(), label.into()).await,
        Err(Failure(409, "import_uid_unavailable"))
    ));
    tx.rollback().await?;
    Ok(())
}

fn check_packets(uid: u32, label: u32) -> Result<()> {
    use identities::Direction::*;
    assert!(identities::published(uid, uid, label));
    assert_eq!(identities::key_for_public(label), Some(uid));
    assert_eq!(identities::key_for_public(uid), None);
    let raw = proto::PlayerMainDataRsp {
        player_id: uid,
        player_label: uid,
        channel_id: uid,
        channel_label: uid,
        ..Default::default()
    }
    .encode_to_vec();
    let p = proto::PlayerMainDataRsp::decode(identities::packet(1006, raw.into(), Output)?)?;
    assert_eq!(
        (p.player_id, p.player_label, p.channel_id, p.channel_label),
        (uid, label, uid, label)
    );
    for (id, expected) in [(label, u32::MAX), (uid, uid)] {
        let raw = proto::OtherPlayerInfoReq { player_id: id }.encode_to_vec();
        let p = proto::OtherPlayerInfoReq::decode(identities::packet(1965, raw.into(), Input)?)?;
        assert_eq!(p.player_id, expected);
    }
    Ok(())
}

async fn concurrent(a: &Arc<Accounts>, prefix: &str, n: usize, same: bool) -> Result<HashSet<u32>> {
    let mut tasks = tokio::task::JoinSet::new();
    for i in 0..n {
        let subject = if same {
            prefix.to_string()
        } else {
            format!("{prefix}-{i}")
        };
        let a = a.clone();
        tasks.spawn(async move { sdk_login(&a, &subject).await });
    }
    let mut ids = HashSet::new();
    while let Some(result) = tasks.join_next().await {
        ids.insert(result??);
    }
    assert_eq!(ids.len(), if same { 1 } else { n });
    Ok(ids)
}

async fn conflicts(a: &Arc<Accounts>, old: u32, recovered: u32) -> Result<()> {
    let db = &a.pool;
    seed(db, 1_000_100, 1_000_114).await?;
    // Inject drift *after* approval: identity namespaces, holds, journal,
    // both report columns, wrong operation, additional/mismatched/lost audit.
    sqlx::raw_sql("
        INSERT INTO of_native_players(uid,slot,username,name,name_key,salt,verifier)
          VALUES(1000100,'other','other','other','other','','');
        UPDATE of_native_players SET public_label=1000101,wire_id=1000102,source_local_uid=1000103 WHERE uid=1000100;
        INSERT INTO of_native_import_uid_holds VALUES(1000104,1000100);
        INSERT INTO of_native_identity_changes(uid,wire,label) VALUES(1000105,1000106,1000107);
        INSERT INTO of_native_reports(reporter,target,category,channel,content,reason,photo)
          VALUES(1000108,1000109,1,1,'','',0);
        UPDATE of_native_management_audit SET operation='accounts.edit' WHERE uid=1000110;
        INSERT INTO of_native_management_audit(actor,operation,uid,outcome,detail) VALUES('fixture','changed',1000111,'ok','');
        UPDATE of_native_management_audit SET uid=1019000 WHERE uid=1000112;
        DELETE FROM of_native_management_audit WHERE uid=1000113;
    ").execute(db).await?;
    let mut tx = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(0,3951)")
        .execute(&mut *tx)
        .await?;
    assert!(
        !import::import_state(&mut tx, recovered.into())
            .await
            .map_err(failed)?
            .3
    );
    assert!(
        import::import_state(&mut tx, 1_000_100)
            .await
            .map_err(failed)?
            .3
    );
    assert!(matches!(
        import::test_identity(&mut tx, old.into(), 1_000_114).await,
        Err(Failure(409, "import_uid_unavailable"))
    ));
    let waiter = a.clone();
    let task = tokio::spawn(async move { sdk_login(&waiter, "conflicts").await });
    tx.rollback().await?;
    let uid = task.await??;
    check_packets(uid, 1_000_114)?;
    let fallback = sdk_login(a, "only-conflicts").await?;
    assert!(identities::published(fallback, fallback, fallback));
    let mut tx = db.begin().await?;
    sqlx::query("DELETE FROM of_native_players WHERE uid=$1")
        .bind(i64::from(uid))
        .execute(&mut *tx)
        .await?;
    identities::commit(db, tx).await?;
    for sql in [
        "DELETE FROM of_native_recovered_labels WHERE label=1000114",
        "UPDATE of_native_recovered_labels SET claimed_uid=NULL,claimed_at=NULL,claimed_via=NULL WHERE label=1000114",
        "UPDATE of_native_recovered_labels SET evidence_sha256=repeat('b',64) WHERE label=1000104",
        "INSERT INTO of_native_recovered_labels(label,evidence_sha256,audit_seq) VALUES(1000200,'bad',987654)",
    ] {
        let e=sqlx::query(sql).execute(db).await.unwrap_err();
        assert!(matches!(e.as_database_error().unwrap().code().as_deref(),Some("P0001"|"23514")));
    }
    assert_eq!(
        sqlx::query(
            "INSERT INTO of_native_recovered_labels(label,evidence_sha256,audit_seq)
        SELECT label,evidence_sha256,audit_seq FROM of_native_recovered_labels WHERE label=1000114
        ON CONFLICT(label) DO NOTHING"
        )
        .execute(db)
        .await?
        .rows_affected(),
        0
    );
    import_denied(db, old, 1_000_114).await?;
    import_denied(db, old, uid).await?;
    let mut tx = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(0,3951)")
        .execute(&mut *tx)
        .await?;
    assert_eq!(
        sqlx::query("DELETE FROM of_native_recovered_labels WHERE claimed_uid IS NULL")
            .execute(&mut *tx)
            .await?
            .rows_affected(),
        14
    );
    tx.commit().await?;
    assert_eq!(issued(db).await?, 6);
    identities::reload(db).await?;
    println!(
        "14 conflicts skipped; alias history gate, deletion, immutability and reseeding passed"
    );
    Ok(())
}

async fn cache_lag(a: &Accounts, uid: u32) -> Result<()> {
    for (label, missing) in [(1_000_210_i64, false), (1_000_211_i64, true)] {
        let mut tx = a.pool.begin().await?;
        sqlx::query("UPDATE of_native_players SET public_label=$2 WHERE uid=$1")
            .bind(i64::from(uid))
            .bind(label)
            .execute(&mut *tx)
            .await?;
        if missing {
            sqlx::query("DELETE FROM of_native_identity_changes WHERE uid=$1")
                .bind(i64::from(uid))
                .execute(&mut *tx)
                .await?;
        }
        let ticket = accounts::issue(&mut tx, i64::from(uid), "game", "oft_", 90)
            .await
            .map_err(failed)?;
        // Commit without publication, as a second process would.
        tx.commit().await?;
        assert!(!identities::published(uid, uid, label as u32));
        if missing {
            assert!(a.consume(&ticket, None).await?.is_none());
            identities::reload(&a.pool).await?;
        }
        assert_eq!(a.consume(&ticket, None).await?.unwrap().uid, uid);
        check_packets(uid, label as u32)?;
    }
    println!("cross-process refresh and preserved unconsumed ticket on missing journal passed");
    Ok(())
}

async fn pressure(a: &Arc<Accounts>) -> Result<()> {
    let db = &a.pool;
    seed(db, 1_010_000, 1_018_873).await?;
    sqlx::raw_sql(
        "
        INSERT INTO of_native_players(uid,slot,username,name,name_key,salt,verifier)
          SELECT i,'s'||i,'u'||i,'n'||i,'n'||i,'','' FROM generate_series(1050000,1065999) i;
        ANALYZE of_native_players;
        ANALYZE of_native_recovered_labels;
        ANALYZE of_native_management_audit;
        ANALYZE of_native_identity_changes;
    ",
    )
    .execute(db)
    .await?;
    let start = Instant::now();
    let ids = concurrent(a, "pressure", 256, false).await?;
    let elapsed = start.elapsed();
    let rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT r.label,r.claimed_uid
        FROM of_native_recovered_labels r JOIN of_native_players p ON p.uid=r.claimed_uid
        JOIN of_native_econ_roots e ON p.uid=e.uid JOIN of_native_sdk_bindings b ON p.uid=b.uid
        WHERE r.label BETWEEN 1010000 AND 1018873 AND p.public_label=r.label
        AND p.wire_id IS NULL AND p.source_local_uid IS NULL
        AND r.claimed_via='sdk' AND r.claimed_at IS NOT NULL ORDER BY r.label",
    )
    .fetch_all(db)
    .await?;
    assert_eq!(rows.len(), ids.len());
    for (i, (label, uid)) in rows.into_iter().enumerate() {
        assert_eq!(label as usize, 1_010_000 + i);
        assert!(ids.contains(&(uid as u32)));
        check_packets(uid as u32, label as u32)?;
    }
    assert_eq!(issued(db).await?, 262);
    // Applying the normal schema migration again must not reopen a receipt.
    sqlx::raw_sql(include_str!("../../schema.sql"))
        .execute(db)
        .await?;
    assert_eq!(issued(db).await?, 262);
    identities::reload(db).await?;
    for uid in ids {
        check_packets(uid, identities::public(uid))?;
    }
    println!("8874 approved labels, 16000 background roles, 256 SDK registrations, 12 PG connections: {elapsed:?}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "Use tests/recovered_labels.py with a private loopback PostgreSQL cluster"]
async fn disposable_postgres() -> Result<()> {
    let db = isolated().await?;
    let a = Arc::new(Accounts::new(db.clone())?);
    let old = sdk_login(&a, "existing").await?;
    assert_eq!(old, 1_000_001);
    assert!(identities::published(old, old, old));
    sqlx::raw_sql(
        "
        INSERT INTO of_native_econ_mail(uid,mail_id,payload) VALUES(1000001,4294967295,'old-mail');
        INSERT INTO of_native_econ_achievements VALUES(1000001,707,99);
        INSERT INTO of_native_achievement_dates VALUES(1000001,707,11,12);
        SELECT setval(pg_get_serial_sequence('of_native_players','uid'),1100000);
    ",
    )
    .execute(&db)
    .await?;
    seed(&db, 1_000_002, 1_000_006).await?;
    import_denied(&db, old, 1_000_002).await?;
    assert!(sdk::test_login(&a, "denied", false)
        .await
        .map_err(failed)?
        .is_none());
    assert_eq!(old, sdk_login(&a, "existing").await?);
    let (_, local) = a
        .local_profile(true, json!({}), Value::Null)
        .await
        .map_err(failed)?;
    let (_, login) = a
        .local_profile(false, local, Value::Null)
        .await
        .map_err(failed)?;
    let local = a
        .consume(login["ticket"].as_str().unwrap(), None)
        .await?
        .unwrap()
        .uid;
    assert_eq!(local, 1_100_001);
    assert!(identities::published(local, local, local));
    let user = json!({"username":"testuser","password":"fixture-value","nickname":"new user"});
    let mut invalid = user.clone();
    invalid["first_profile"] = json!({"nickname":"new user","birthday":"invalid"});
    assert!(matches!(
        a.request("register", invalid, None).await,
        Err(Failure(400, "invalid_birthday"))
    ));
    assert_eq!(issued(&db).await?, 0);
    let (status, reply) = a
        .request("register", user.clone(), None)
        .await
        .map_err(failed)?;
    assert_eq!(status, 201);
    let uid = launch(&a, &reply).await?;
    assert_eq!(uid, 1_100_003); // The rolled-back registration consumed only a sequence value.
    check_packets(uid, 1_000_002)?;
    let (_, reply) = a
        .request("login", user.clone(), None)
        .await
        .map_err(failed)?;
    assert_eq!(launch(&a, &reply).await?, uid);
    assert!(matches!(
        a.request("register", user, None).await,
        Err(Failure(409, _))
    ));
    assert_eq!(issued(&db).await?, 1);
    import_denied(&db, old, 1_000_002).await?;
    assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM of_native_econ_mail WHERE mail_id=4294967295 AND uid=1000001 AND payload='old-mail'").fetch_one(&db).await?,1);
    assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM of_native_econ_achievements a JOIN of_native_achievement_dates d USING(uid,achievement) WHERE uid=1000001 AND achievement=707 AND a.count=99 AND d.finished=11").fetch_one(&db).await?,1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM of_native_econ_achievements WHERE uid=$1"
        )
        .bind(i64::from(uid))
        .fetch_one(&db)
        .await?,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM of_native_econ_mail WHERE uid=$1 AND mail_id=4294967295"
        )
        .bind(i64::from(uid))
        .fetch_one(&db)
        .await?,
        0
    );

    // A separately locked candidate is skipped. Once unlocked, the next
    // account gets it. Parallel retries for one SDK subject never get two.
    let mut hold = db.begin().await?;
    sqlx::query("SELECT label FROM of_native_recovered_labels WHERE label=1000003 FOR UPDATE")
        .execute(&mut *hold)
        .await?;
    let second = sdk_login(&a, "second").await?;
    check_packets(second, 1_000_004)?;
    hold.rollback().await?;
    let repeated = concurrent(&a, "one-subject", 16, true).await?;
    check_packets(*repeated.iter().next().unwrap(), 1_000_003)?;
    assert_eq!(issued(&db).await?, 3);
    let ids = concurrent(&a, "tail", 16, false).await?;
    assert_eq!(issued(&db).await?, 5);
    assert_eq!(
        ids.iter()
            .filter(|&&id| identities::public(id) == id)
            .count(),
        14
    );
    let fallback = sdk_login(&a, "fallback").await?;
    assert!(identities::published(fallback, fallback, fallback));
    identities::reload(&db).await?;
    check_packets(uid, 1_000_002)?;
    println!(
        "ordinary registration, rollback, SDK retries, imports, exhaustion and packets passed"
    );
    conflicts(&a, old, uid).await?;
    cache_lag(&a, local).await?;
    pressure(&a).await?;
    db.close().await;
    Ok(())
}
