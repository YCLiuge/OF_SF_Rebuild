use super::*;
use crate::{auth::Player, network::GameRuntime, runtime::Runtime};
use anyhow::{ensure, Context, Result};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use std::{env, path::PathBuf};

#[tokio::test]
#[ignore = "requires a disposable loopback OFSF_TEST_LABEL cluster and OFSF_RESOURCES"]
async fn full_save_before_first_scene() -> Result<()> {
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
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(cfg.clone())
        .await?;
    let here: String = sqlx::query_scalar("SHOW data_directory")
        .fetch_one(&admin)
        .await?;
    ensure!(PathBuf::from(here).canonicalize()? == root);
    let schema = format!("fixture_entry_{:016x}", rand::random::<u64>());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect_with(cfg.options([("search_path", schema.as_str())]))
        .await?;
    let result = Box::pin(exercise(&pool)).await;
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await?;
    result
}

async fn exercise(pool: &PgPool) -> Result<()> {
    let resources = PathBuf::from(env::var("OFSF_RESOURCES")?);
    let runtime = Box::pin(Runtime::open(pool.clone(), &resources)).await?;
    let rules = crate::management::rules::active();
    let channel = rules.public_min.saturating_add(1).min(rules.public_max);
    let old = pb::Vector3 {
        x: 834,
        y: 42,
        ..Default::default()
    };
    let mut tx = pool.begin().await?;
    let uid: i64 = sqlx::query_scalar(
        "INSERT INTO of_native_players(slot,username,name,name_key,salt,verifier,
            epoch,reservation_epoch,scene,channel,position,rotation)
         VALUES('entry','entry','Entry','entry','a','b',11,11,100,$1,$2,$2) RETURNING uid",
    )
    .bind(i64::from(channel))
    .bind(old.encode_to_vec())
    .fetch_one(&mut *tx)
    .await?;
    economy::enroll_starter(&mut tx, uid).await?;
    tx.commit().await?;
    let (peer, mut out) = Peer::for_test(
        Player {
            uid: uid as u32,
            epoch: 11,
            slot: "entry".into(),
            name: "Entry".into(),
            registered_at: 1,
            timezone: 28800,
            scene: 100,
            channel,
            explorer: false,
        },
        1,
    );

    // The same location chosen for 1004 is still valid before the redemption.
    assert_eq!(runtime.login_location(&peer, false).await?, (100, channel));
    assert!(departure_before_entry(pool, &runtime.scene, &peer)
        .await?
        .is_none());
    let code = pb::UseRedemptionCodeReq {
        code: "OFFULLSAVE".into(),
    };
    Box::pin(runtime.dispatch(
        &peer,
        Packet {
            msg_id: 2151,
            packet_id: 2,
            body: code.encode_to_vec().into(),
        },
    ))
    .await?;
    let response = std::iter::from_fn(|| out.try_recv().ok())
        .find(|p| p.msg_id == 2152)
        .context("missing redemption response")?;
    assert_eq!(pb::UseRedemptionCodeRsp::decode(response.body)?.status, 1);
    assert!(runtime.scene.location(&peer).is_none());

    // A repeated 1005 must keep the live room. Only the first may correct 1004.
    for packet_id in [3, 4] {
        Box::pin(runtime.dispatch(
            &peer,
            Packet {
                msg_id: 1005,
                packet_id,
                body: Bytes::new(),
            },
        ))
        .await?;
        let mut frames = std::iter::from_fn(|| out.try_recv().ok());
        let main = frames
            .find(|p| p.msg_id == 1006)
            .context("missing main data")?;
        let main = pb::PlayerMainDataRsp::decode(main.body)?;
        assert_eq!((main.scene_id, main.channel_id), (9999, channel));
        let notice = frames.find(|p| p.msg_id == 1016).context("missing scene")?;
        let data = pb::SceneDataNotice::decode(notice.body)?
            .data
            .context("empty scene")?;
        assert_eq!((data.scene_id, data.channel_id), (9999, channel));
        assert!(data.scene_garden_data.is_some());
        let pose = runtime
            .scene
            .pose_sample(&peer)
            .context("missing plaza pose")?;
        assert_eq!((pose.scene, pose.channel), (9999, channel));
        assert_ne!(pose.position, old);
        assert_ne!(pose.rotation, old);
        assert!(departure_before_entry(pool, &runtime.scene, &peer)
            .await?
            .is_none());
    }
    let saved: (i32, i64, Vec<u8>, Vec<u8>) = sqlx::query_as(
        "SELECT scene,channel,position,rotation FROM of_native_players WHERE uid=$1",
    )
    .bind(uid)
    .fetch_one(pool)
    .await?;
    assert_eq!((saved.0, saved.1), (9999, i64::from(channel)));
    assert!(saved.2.is_empty() && saved.3.is_empty());
    runtime.disconnected(&peer).await;
    let stored: (i32, i64, i64) =
        sqlx::query_as("SELECT scene,channel,pose_seq FROM of_native_players WHERE uid=$1")
            .bind(uid)
            .fetch_one(pool)
            .await?;
    assert_eq!((stored.0, stored.1), (9999, i64::from(channel)));
    assert!(stored.2 > 0);
    Ok(())
}
