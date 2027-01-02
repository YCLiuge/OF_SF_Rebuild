use super::*;

fn at(channel: u32) -> Pose {
    Pose {
        scene: 9999,
        channel,
        position: Default::default(),
        rotation: Default::default(),
    }
}

#[test]
fn retry_only_unconfirmed_batches_even_after_returning_to_old_pose() {
    let mut poses = Checkpoints::default();
    for uid in 1..=513 {
        poses.observe((uid, 1), uid, at(1));
    }
    poses.finish(513);
    for uid in 1..=513 {
        poses.observe((uid, 1), uid + 513, at(2));
    }
    poses.finish(256); // success, lost receipt, unattempted
    for uid in 1..=513 {
        poses.observe((uid, 1), uid + 1026, at(1));
    }
    assert_eq!(poses.pending.len(), 513);
    poses.finish(513);
    poses.observe((1, 1), 3000, at(1));
    poses.observe((2, 2), 3001, at(1));
    assert_eq!(poses.pending, [((2, 2), 3001, at(1))]);
    poses.finish(1);
    assert_eq!(poses.committed.len(), 2);
    assert!(!poses.committed.contains_key(&(2, 1)));
}

#[test]
fn a_busy_first_batch_does_not_starve_the_rest_of_the_realm() {
    let mut state = Checkpoints::default();
    for uid in (1..=513).rev() {
        state.observe((uid, 1), uid, at(2));
    }
    state.resume_after = Some((256, 1));
    state.order_pending();
    assert_eq!(state.pending[0].0 .0, 257);
    assert_eq!(state.pending[256].0 .0, 513);
    assert_eq!(state.pending[257].0 .0, 1);
    state.order_pending();
    assert_eq!(state.pending[0].0 .0, 1);
}

#[test]
fn only_actual_writes_are_clean_even_with_unordered_returning() {
    let mut state = Checkpoints::default();
    for uid in 1..=4 {
        state.observe((uid, 3), uid + 20, at(4));
    }
    Checkpoints::acknowledge(&mut state.current, &state.pending[..3], vec![23, 21]);
    state.finish(3);
    for uid in 1..=4 {
        state.observe((uid, 3), uid + 24, at(4));
    }
    assert_eq!(state.pending, [((2, 3), 26, at(4)), ((4, 3), 28, at(4))]);
}

#[test]
fn stored_origin_is_distinct_from_an_unset_position() {
    let origin = crate::proto::Vector3::default();
    let wire = origin.encode_to_vec();
    assert!(wire.is_empty());
    let stored = Pose::stored_position(origin);
    assert!(!stored.is_empty());
    assert_eq!(
        crate::proto::Vector3::decode(stored.as_slice()).unwrap(),
        origin
    );
}

#[tokio::test]
async fn final_write_retries_only_transient_errors_and_only_once() {
    use std::future::ready;
    let mut calls = 0;
    write_final(|| {
        calls += 1;
        ready(if calls == 1 {
            Err(sqlx::Error::PoolTimedOut)
        } else {
            Ok(())
        })
    })
    .await
    .unwrap();
    assert_eq!(calls, 2);
    calls = 0;
    assert!(write_final(|| {
        calls += 1;
        ready(Err(sqlx::Error::PoolTimedOut))
    })
    .await
    .is_err());
    assert_eq!(calls, 2);
    calls = 0;
    assert!(write_final(|| {
        calls += 1;
        ready(Err(sqlx::Error::RowNotFound))
    })
    .await
    .is_err());
    assert_eq!(calls, 1);
}

// Epoch 3 missed its final save. Epoch 4 redeemed OFFULLSAVE after 1004
// but before 1005, so its departure is newer than the persisted pose.
async fn departure_before_first_entry(db: &mut sqlx::PgConnection) -> anyhow::Result<()> {
    let mut uid = 6;
    for batched in [false, true] {
        for (epoch, scene, allowed) in [
            (3, 100, false),
            (3, 5, false),
            (3, 9999, false),
            (4, 100, false),
            (4, 5, true),
            (4, 9999, true),
            (5, 100, true),
            (5, 9999, true),
        ] {
            sqlx::query(
                "INSERT INTO pg_temp.of_native_players (uid,pose_epoch,pose_seq,full_departure_epoch)
                 VALUES ($1,3,10,4)",
            )
            .bind(uid)
            .execute(&mut *db)
            .await?;
            let pose = Pose { scene, ..at(7) };
            let seq = uid + 10;
            if batched {
                let written = write_batch(&mut *db, &[((uid, epoch), seq, pose)]).await?;
                if allowed {
                    assert_eq!(written, [seq]);
                } else {
                    assert!(written.is_empty());
                }
            } else {
                write_single(&mut *db, (uid, epoch), seq, pose).await?;
            }
            let row: (i32, i64, i64, i64, Option<i64>, i32) = sqlx::query_as(
                "SELECT scene,channel,pose_epoch,pose_seq,full_departure_epoch,treasure_fields
                 FROM pg_temp.of_native_players WHERE uid=$1",
            )
            .bind(uid)
            .fetch_one(&mut *db)
            .await?;
            let expected = if allowed {
                let fields = if scene == 5 { 2 | 1 << 5 } else { 2 };
                (scene as i32, 7, epoch, seq, None, fields)
            } else {
                (9999, 1, 3, 10, Some(4), 2)
            };
            assert_eq!(
                row, expected,
                "batched={batched} epoch={epoch} scene={scene}"
            );
            uid += 1;
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL cluster on loopback"]
async fn disposable_pose_checkpoint() -> anyhow::Result<()> {
    use anyhow::ensure;
    use sqlx::{
        postgres::{PgConnectOptions, PgConnection, PgSslMode},
        Connection,
    };
    use std::{env, path::PathBuf};
    let user = env::var("OFSF_TEST_LABEL_USER")?;
    let root = PathBuf::from(env::var("OFSF_TEST_LABEL_ROOT")?).canonicalize()?;
    ensure!(user.starts_with("fixture_") && root.ends_with("cluster"));
    let cfg = PgConnectOptions::new()
        .host("127.0.0.1")
        .port(env::var("OFSF_TEST_LABEL_PORT")?.parse()?)
        .username(&user)
        .password(&env::var("OFSF_TEST_LABEL_PASSWORD")?)
        .database("postgres")
        .ssl_mode(PgSslMode::Disable);
    let mut db = PgConnection::connect_with(&cfg).await?;
    let here: String = sqlx::query_scalar("SHOW data_directory")
        .fetch_one(&mut db)
        .await?;
    ensure!(PathBuf::from(here).canonicalize()? == root);
    // Disallow fallback to persistent schemas, even if the fixture fails.
    sqlx::raw_sql(
        "SET search_path = pg_temp;
            CREATE TEMP TABLE of_native_players (
                uid bigint PRIMARY KEY, scene int DEFAULT 9999, channel bigint DEFAULT 1,
                position bytea, rotation bytea, pose_epoch bigint, pose_seq bigint,
                full_departure_epoch bigint, treasure_fields int DEFAULT 2);
            INSERT INTO of_native_players (uid,pose_epoch,pose_seq,full_departure_epoch)
                VALUES (1,3,200,NULL),(2,4,0,NULL),(3,3,0,3),(4,3,0,NULL);
            ",
    )
    .execute(&mut db)
    .await?;
    let batch = [
        ((1, 3), 11, at(1)), // a newer explicit write
        ((2, 3), 12, at(2)), // another session
        (
            (3, 3),
            13,
            Pose {
                scene: 100,
                ..at(3)
            },
        ), // cannot undo departure
        ((4, 3), 14, Pose { scene: 5, ..at(4) }),
        ((5, 3), 15, at(5)), // removed player
    ];
    assert_eq!(write_batch(&mut db, &batch).await?, [14]);
    let row: (i32, i64, Vec<u8>, i32) = sqlx::query_as(
        "SELECT scene,channel,position,treasure_fields FROM of_native_players WHERE uid=4",
    )
    .fetch_one(&mut db)
    .await?;
    assert_eq!((row.0, row.1, row.3), (5, 4, 2 | 1 << 5));
    assert_eq!(row.2, Pose::stored_position(Default::default()));
    assert!(write_batch(&mut db, &batch).await?.is_empty());
    assert_eq!(write_batch(&mut db, &[((3, 3), 32, at(1))]).await?, [32]);
    assert_eq!(write_batch(&mut db, &[((1, 3), 201, at(3))]).await?, [201]);
    let newest: (i64, i64) =
        sqlx::query_as("SELECT channel,pose_seq FROM of_native_players WHERE uid=1")
            .fetch_one(&mut db)
            .await?;
    assert_eq!(newest, (3, 201));
    write_single(&mut db, (1, 3), 202, at(7)).await?;
    // Late duplicate must not overwrite a later successful visit.
    assert_eq!(write_batch(&mut db, &[((1, 3), 203, at(3))]).await?, [203]);
    write_single(&mut db, (1, 3), 202, at(7)).await?;
    let newest: (i64, i64) =
        sqlx::query_as("SELECT channel,pose_seq FROM of_native_players WHERE uid=1")
            .fetch_one(&mut db)
            .await?;
    assert_eq!(newest, (3, 203));
    departure_before_first_entry(&mut db).await?;
    sqlx::query("DROP TABLE pg_temp.of_native_players")
        .execute(&mut db)
        .await?;
    assert!(write_batch(&mut db, &batch).await.is_err());
    // Two independent sessions are needed for a real row-lock conflict.
    // The test schema is unique to this disposable local cluster.
    let schema = format!("fixture_checkpoint_{}", std::process::id());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&mut db)
        .await?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect_with(cfg.options([("search_path", schema.as_str())]))
        .await?;
    sqlx::raw_sql(
        "CREATE TABLE of_native_players (
            uid bigint PRIMARY KEY,scene int,channel bigint CHECK (channel<>777),
            position bytea,rotation bytea,pose_epoch bigint DEFAULT 1,pose_seq bigint DEFAULT 0,
            full_departure_epoch bigint,treasure_fields int DEFAULT 0);
            INSERT INTO of_native_players (uid) SELECT generate_series(1, 258);",
    )
    .execute(&pool)
    .await?;
    let mut blocker = pool.begin().await?;
    sqlx::query("SELECT uid FROM of_native_players WHERE uid=17 FOR UPDATE")
        .execute(&mut *blocker)
        .await?;
    let mut tracker = Checkpoints::default();
    for uid in 1..=258 {
        tracker.observe((uid, 1), uid, at(if uid == 92 { 777 } else { 5 }));
    }
    tokio::time::timeout(std::time::Duration::from_secs(3), tracker.persist(&pool)).await?;
    assert_eq!(tracker.committed.len(), 256);
    assert!(!tracker.committed.contains_key(&(17, 1)));
    assert!(!tracker.committed.contains_key(&(92, 1)));
    blocker.rollback().await?;
    for uid in 1..=258 {
        tracker.observe((uid, 1), uid + 300, at(5));
    }
    assert_eq!(tracker.pending.len(), 2);
    tracker.persist(&pool).await;
    assert_eq!(tracker.committed.len(), 258);
    let saved: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM of_native_players WHERE channel=5")
        .fetch_one(&pool)
        .await?;
    assert_eq!(saved, 258);

    // Each half contains an invalid row. Even if all 256 players keep
    // moving, both halves must make progress under the same split cap.
    for tick in 1..=3 {
        for uid in 1..=256 {
            let channel = if matches!(uid, 1 | 129) {
                777
            } else {
                5 + tick
            };
            tracker.observe((uid, 1), uid + 1000 * i64::from(tick), at(channel));
        }
        tracker.order_pending();
        assert_eq!(tracker.pending.len(), 256);
        assert_eq!(tracker.pending[0].0, (if tick == 2 { 129 } else { 1 }, 1));
        tracker.persist(&pool).await;
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT uid,channel FROM of_native_players WHERE uid IN (1,50,129,200) ORDER BY uid",
        )
        .fetch_all(&pool)
        .await?;
        assert_eq!(rows[0], (1, 5));
        assert_eq!(rows[2], (129, 5));
        let channels = [(6, 5), (6, 7), (8, 7)][tick as usize - 1];
        assert_eq!((rows[1].1, rows[3].1), channels);
    }
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&mut db)
        .await?;
    Ok(())
}

#[test]
fn confirmed_prefix_stays_clean_if_later_batch_fails() {
    let mut poses = Checkpoints::default();
    for uid in 1..=3 {
        poses.observe((uid, 2), uid, at(2));
    }
    poses.finish(1);
    for uid in 1..=3 {
        poses.observe((uid, 2), 4 + uid, at(2));
    }
    assert_eq!(poses.pending, [((2, 2), 6, at(2)), ((3, 2), 7, at(2))]);
}
