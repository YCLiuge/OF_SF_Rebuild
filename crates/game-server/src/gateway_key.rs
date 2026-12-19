//! Authentication of account requests forwarded by gateways belonging to this realm.
use anyhow::{anyhow, ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::Value;
use sqlx::{PgConnection, PgPool};

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS public.of_native_gateway_key (
    singleton boolean PRIMARY KEY CHECK (singleton),
    key bytea NOT NULL CHECK (octet_length(key) = 32),
    from_backup boolean NOT NULL
)";

// Both startup and offline import hold the exclusive realm lease.
pub(crate) async fn load(pool: &PgPool) -> Result<[u8; 32]> {
    let mut tx = pool.begin().await?;
    sqlx::query(SCHEMA).execute(&mut *tx).await?;
    let stored: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT key FROM public.of_native_gateway_key WHERE singleton")
            .fetch_optional(&mut *tx)
            .await?;
    let key = match stored {
        Some(bytes) => bytes
            .try_into()
            .map_err(|_| anyhow!("invalid stored gateway key length"))?,
        None => {
            let fresh: [u8; 32] = rand::random();
            sqlx::query("INSERT INTO public.of_native_gateway_key VALUES(true, $1, false)")
                .bind(fresh.as_slice())
                .execute(&mut *tx)
                .await?;
            fresh
        }
    };
    tx.commit().await?;
    Ok(key)
}

pub(crate) async fn restore(db: &mut PgConnection, archived: &Value) -> Result<()> {
    if archived.is_null() {
        return Ok(());
    }
    let encoded = archived
        .as_str()
        .ok_or_else(|| anyhow!("invalid archived gateway key"))?;
    let key = STANDARD
        .decode(encoded)
        .map_err(|_| anyhow!("invalid archived gateway key encoding"))?;
    ensure!(key.len() == 32, "invalid archived gateway key length");
    sqlx::query(SCHEMA).execute(&mut *db).await?;
    let established: Option<bool> = sqlx::query_scalar(
        "SELECT key = $1 FROM public.of_native_gateway_key WHERE singleton AND from_backup",
    )
    .bind(&key)
    .fetch_optional(&mut *db)
    .await?;
    if let Some(matches) = established {
        ensure!(
            matches,
            "gateway key differs from the previously imported key"
        );
        return Ok(());
    }
    // A database first imported by an older build can already have a generated
    // local key. Its original gateway still signs with the key in the cold backup.
    sqlx::query(
        "INSERT INTO public.of_native_gateway_key VALUES(true, $1, true)
                 ON CONFLICT(singleton) DO UPDATE SET key=excluded.key, from_backup=true",
    )
    .bind(key)
    .execute(&mut *db)
    .await?;
    Ok(())
}
