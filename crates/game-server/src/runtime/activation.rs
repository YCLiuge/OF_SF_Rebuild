use sqlx::{postgres::PgQueryResult, PgConnection, PgPool};
use std::{io, time::Duration};

type Update = Result<PgQueryResult, sqlx::Error>;

async fn apply(connection: &mut PgConnection, uid: i64, epoch: i64) -> Update {
    sqlx::query("WITH policy AS MATERIALIZED (SELECT set_config('ofsf.fishing_min_level',$3,true))
                UPDATE of_native_players SET epoch=$2, economic_session=reserved_economic_session,
                continued_login=reserved_continued FROM policy WHERE uid=$1 AND reservation_epoch=$2 AND epoch<$2
                AND of_native_admission(uid) IS NULL")
        .bind(uid).bind(epoch).bind(crate::management::rules::active().fishing_min_level.to_string()).execute(connection).await
}

pub(super) async fn activate(pool: &PgPool, uid: i64, epoch: i64) -> io::Result<bool> {
    // Before acquire succeeds no promotion can have reached PostgreSQL.
    // Release this connection before a lost response needs another one.
    let update = {
        let mut connection = pool.acquire().await.map_err(io::Error::other)?;
        apply(&mut connection, uid, epoch).await
    };
    resolve(pool, uid, epoch, update).await
}

async fn resolve(pool: &PgPool, uid: i64, epoch: i64, update: Update) -> io::Result<bool> {
    match update {
        Ok(result) => return Ok(result.rows_affected() == 1),
        Err(sqlx::Error::Database(ref error))
            if error.code().is_some_and(|code| {
                !code.starts_with("08")
                    && !matches!(code.as_ref(), "40003" | "57014" | "57P01" | "57P02")
            }) =>
        {
            return Ok(false)
        }
        Err(error) => eprintln!("reconciling activation uid={uid} epoch={epoch} after {error}"),
    }
    // Holding the UID's dispatch gate, wait for PG to take the same row lock.
    // A committed activation is visible. An activation yet to execute loses
    // its reservation, so its original UPDATE cannot succeed later.
    loop {
        let resolved: Result<Option<bool>, _> = sqlx::query_scalar(
            "UPDATE of_native_players SET reservation_epoch=CASE WHEN reservation_epoch=$2 AND epoch<$2
                THEN reservation_epoch+1 ELSE reservation_epoch END WHERE uid=$1 RETURNING epoch=$2")
            .bind(uid).bind(epoch).fetch_optional(pool).await;
        if let Ok(active) = resolved {
            return Ok(active.unwrap_or(false));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{ensure, Result};
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use std::str::FromStr;

    // Inject only at the SQL response boundary. The actual promotion and
    // reconciliation statements execute on PostgreSQL unmodified.
    fn lost_response() -> Update {
        Err(sqlx::Error::Io(io::Error::new(
            io::ErrorKind::ConnectionReset,
            "fixture: lost PG response",
        )))
    }

    #[tokio::test]
    async fn unavailable_pool_only_rejects_before_the_promotion_is_sent() {
        let pool = PgPoolOptions::new().connect_lazy_with(PgConnectOptions::new());
        pool.close().await;
        let error = tokio::time::timeout(Duration::from_millis(150), activate(&pool, 1, 2))
            .await
            .expect("no statement was sent, so no reconciliation is needed")
            .unwrap_err();
        assert!(matches!(
            error
                .get_ref()
                .and_then(|e| e.downcast_ref::<sqlx::Error>()),
            Some(sqlx::Error::PoolClosed)
        ));
        // Losing the pool after a write was sent cannot establish rollback.
        assert!(tokio::time::timeout(
            Duration::from_millis(20),
            resolve(&pool, 1, 2, lost_response())
        )
        .await
        .is_err());
    }

    async fn exercise(pool: &PgPool) -> Result<()> {
        sqlx::raw_sql(include_str!("../schema.sql"))
            .execute(pool)
            .await?;
        sqlx::raw_sql(include_str!("../management/policy.sql"))
            .execute(pool)
            .await?;
        let uid:i64=sqlx::query_scalar("INSERT INTO of_native_players(slot,username,name,name_key,salt,verifier,epoch,
            reservation_epoch,reserved_economic_session,reserved_continued) VALUES('test','owner','Owner','owner','x','y',10,11,21999,true) RETURNING uid")
            .fetch_one(pool).await?;
        ensure!(
            apply(&mut *pool.acquire().await?, uid, 11)
                .await?
                .rows_affected()
                == 1
        );
        ensure!(
            resolve(pool, uid, 11, lost_response()).await?,
            "a committed promotion was not recovered"
        );
        let first:(i64,i64,i64,bool)=sqlx::query_as("SELECT epoch,reservation_epoch,economic_session,continued_login FROM of_native_players WHERE uid=$1")
            .bind(uid).fetch_one(pool).await?;
        ensure!(
            first == (11, 11, 21999, true),
            "lost response changed committed ownership"
        );

        sqlx::query("UPDATE of_native_players SET reservation_epoch=12,reserved_economic_session=33333,reserved_continued=false WHERE uid=$1")
            .bind(uid).execute(pool).await?;
        let (send, start) = tokio::sync::oneshot::channel();
        let late = pool.clone();
        let delayed = tokio::spawn(async move {
            start.await?;
            Ok::<_, anyhow::Error>(
                apply(&mut *late.acquire().await?, uid, 12)
                    .await?
                    .rows_affected(),
            )
        });
        ensure!(
            !resolve(pool, uid, 12, lost_response()).await?,
            "a never-executed promotion became active"
        );
        send.send(()).expect("waiting delayed update");
        ensure!(
            delayed.await?? == 0,
            "a late promotion used an invalidated reservation"
        );
        let final_owner:(i64,i64,i64,bool)=sqlx::query_as("SELECT epoch,reservation_epoch,economic_session,continued_login FROM of_native_players WHERE uid=$1")
            .bind(uid).fetch_one(pool).await?;
        ensure!(
            final_owner == (11, 13, 21999, true),
            "late statement changed active session"
        );
        Ok(())
    }

    #[tokio::test]
    #[ignore = "Requires OFSF_DATABASE_URL and permission to create a disposable PostgreSQL database"]
    async fn lost_pg_activation_response_after_commit_and_before_delayed_statement() -> Result<()> {
        let dsn = PgConnectOptions::from_str(&std::env::var("OFSF_DATABASE_URL")?)?;
        let base = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(dsn.clone())
            .await?;
        let name = format!("ofnative_lost_ack_{:016x}", rand::random::<u64>());
        sqlx::query(&format!("CREATE DATABASE {name}"))
            .execute(&base)
            .await?;
        let pool = PgPoolOptions::new()
            .max_connections(3)
            .connect_lazy_with(dsn.database(&name));
        let result = tokio::time::timeout(Duration::from_secs(20), exercise(&pool)).await;
        pool.close().await;
        sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
            .execute(&base)
            .await?;
        result??;
        Ok(())
    }
}
