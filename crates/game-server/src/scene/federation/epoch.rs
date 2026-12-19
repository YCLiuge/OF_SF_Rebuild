use anyhow::{ensure, Result};
use serde::Deserialize;
use serde_json::Value;
use sqlx::{PgConnection, PgPool};
use std::time::{SystemTime, UNIX_EPOCH};

const SCHEMA:&str="CREATE TABLE IF NOT EXISTS public.of_native_world_boot(node text PRIMARY KEY, epoch bigint NOT NULL)";

pub(super) async fn next(db: &PgPool, node: &str) -> Result<i64> {
    sqlx::query(SCHEMA).execute(db).await?;
    let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos())?;
    Ok(sqlx::query_scalar(
        "INSERT INTO public.of_native_world_boot VALUES ($1,$2) ON CONFLICT(node)
        DO UPDATE SET epoch=greatest(of_native_world_boot.epoch+1,excluded.epoch) RETURNING epoch",
    )
    .bind(node)
    .bind(now)
    .fetch_one(db)
    .await?)
}

pub(crate) async fn restore(db: &mut PgConnection, raw: &Value) -> Result<()> {
    if raw.is_null() {
        return Ok(());
    }
    let rows = Vec::<(String, i64)>::deserialize(raw)?;
    if rows.is_empty() {
        return Ok(());
    }
    ensure!(
        rows.iter().all(|(_, epoch)| *epoch > 0),
        "invalid archived world generation"
    );
    let (nodes, epochs): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
    sqlx::query(SCHEMA).execute(&mut *db).await?;
    sqlx::query(
        "INSERT INTO public.of_native_world_boot SELECT * FROM unnest($1::text[],$2::bigint[])
        ON CONFLICT(node) DO UPDATE SET epoch=greatest(of_native_world_boot.epoch,excluded.epoch)
        WHERE of_native_world_boot.epoch<excluded.epoch",
    )
    .bind(nodes)
    .bind(epochs)
    .execute(db)
    .await?;
    Ok(())
}
