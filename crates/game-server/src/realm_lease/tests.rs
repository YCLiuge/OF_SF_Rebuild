use super::*;
use anyhow::Context;
use sqlx::{postgres::PgConnectOptions, Connection};

async fn operator_admitted(c: &mut PgConnection) -> Result<bool> {
    let mut tx = c.begin().await?;
    let admitted = operator(&mut tx).await.is_ok();
    tx.rollback().await?;
    Ok(admitted)
}

async fn exercise(options: PgConnectOptions) -> Result<()> {
    let mut control = PgConnection::connect_with(&options).await?;
    let mut successor = PgConnection::connect_with(&options).await?;
    assert!(exclusive(&mut control).await?);
    let generation = Generation::start(&mut control, true).await?;
    let pool = generation
        .pool(1, Duration::from_secs(1))
        .connect_with(options.clone())
        .await?;
    let pinned = pool.acquire().await?;
    assert!(!operator_admitted(&mut successor).await?);
    publish_ready(&mut control).await?;
    assert!(operator_admitted(&mut successor).await?);
    withdraw_ready(&mut control).await?;
    assert!(!operator_admitted(&mut successor).await?);
    publish_ready(&mut control).await?;
    let stopped: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1,3000)")
        .bind(generation.pid)
        .fetch_one(&mut successor)
        .await?;
    assert!(stopped);
    assert!(!exclusive(&mut successor).await?);
    assert!(!operator_admitted(&mut successor).await?);

    // Original handle stays open. Only its physical connection goes away.
    pinned.close().await?;
    assert!(exclusive(&mut successor).await?);
    let next = Generation::start(&mut successor, true).await?;
    publish_ready(&mut successor).await?;
    let new_pool = next
        .pool(1, Duration::from_secs(1))
        .connect_with(options.clone())
        .await?;
    let check: i32 = sqlx::query_scalar("SELECT 1").fetch_one(&new_pool).await?;
    assert_eq!(check, 1);
    assert!(matches!(
        pool.acquire().await,
        Err(sqlx::Error::PoolTimedOut)
    ));
    let mut stale = PgConnection::connect_with(&options).await?;
    assert!(matches!(generation.attach(&mut stale).await,
        Err(sqlx::Error::Protocol(message)) if message == "realm generation ended"));
    Ok(())
}

#[tokio::test]
#[ignore = "creates and drops a dedicated disposable database on OFSF_DATABASE_URL"]
async fn physical_reconnect_and_operator_gate() -> Result<()> {
    let options: PgConnectOptions = std::env::var("OFSF_DATABASE_URL")
        .context("set OFSF_DATABASE_URL to a disposable PostgreSQL test cluster")?
        .parse()?;
    let name = format!("ofsf_generation_{:016x}", rand::random::<u64>());
    let mut admin = PgConnection::connect_with(&options).await?;
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&mut admin)
        .await?;
    let result = exercise(options.database(&name)).await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&mut admin)
        .await?;
    result
}
