//! Every physical realm-data connection holds a session ShareLock for its entire
//! lifetime. Only a new supervisor with an ExclusiveLock can mint a generation.
//! Offline writers take the same exclusive lock. No gameplay request needs to
//! look up the owner, renew a lease, or acquire another lock.
use anyhow::{ensure, Result};
use sqlx::{postgres::PgPoolOptions, PgConnection};
use std::time::Duration;

#[cfg(test)]
mod tests;

pub(crate) const PRIMARY: i64 = 6177445104;
const READY: i64 = 6177445105;
const BUSY: &str = "realm startup or offline maintenance in progress";

pub(crate) async fn exclusive(c: &mut PgConnection) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(PRIMARY)
        .fetch_one(c)
        .await?)
}

/// An online CLI keeps this lock on the very transaction that writes the role.
/// Startup, import and draining workers left behind by a lost supervisor have
/// no READY marker. The checks are separate statements after lock acquisition.
pub(crate) async fn online(c: &mut PgConnection) -> Result<()> {
    let shared: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock_shared($1)")
        .bind(PRIMARY)
        .fetch_one(&mut *c)
        .await?;
    ensure!(shared, "{BUSY}");
    let ready:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM pg_locks r JOIN pg_locks p USING(pid,database)
        WHERE r.database=(SELECT oid FROM pg_database WHERE datname=current_database())
        AND r.locktype='advisory' AND r.objsubid=1 AND r.classid=($1::bigint>>32)::oid AND r.objid=($1::bigint & 4294967295)::oid
        AND r.granted AND r.mode='ExclusiveLock' AND p.locktype='advisory' AND p.objsubid=1
        AND p.classid=($2::bigint>>32)::oid AND p.objid=($2::bigint & 4294967295)::oid AND p.mode='ShareLock' AND p.granted)")
        .bind(READY).bind(PRIMARY).fetch_one(c).await?;
    ensure!(ready, "{BUSY}");
    Ok(())
}

pub(crate) async fn operator(c: &mut PgConnection) -> Result<()> {
    let offline: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
        .bind(PRIMARY)
        .fetch_one(&mut *c)
        .await?;
    if !offline {
        online(c).await?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) struct Generation {
    pid: i32,
    nonce: (i32, i32),
}

impl Generation {
    /// Caller already owns exclusive PRIMARY or an authorized online CLI
    /// transaction share. PostgreSQL permits reentrant lock-mode acquisition.
    pub(crate) async fn start(c: &mut PgConnection, exclusive: bool) -> Result<Self> {
        let nonce: (i32, i32) = rand::random();
        let (pid, marked): (i32, bool) =
            sqlx::query_as("SELECT pg_backend_pid(),pg_try_advisory_lock($1,$2)")
                .bind(nonce.0)
                .bind(nonce.1)
                .fetch_one(&mut *c)
                .await?;
        ensure!(marked, "could not establish a unique realm generation");
        sqlx::query("SELECT pg_advisory_lock_shared($1)")
            .bind(PRIMARY)
            .execute(&mut *c)
            .await?;
        if exclusive {
            let was_held: bool = sqlx::query_scalar("SELECT pg_advisory_unlock($1)")
                .bind(PRIMARY)
                .fetch_one(c)
                .await?;
            ensure!(was_held, "missing exclusive realm lease during startup");
        }
        Ok(Self { pid, nonce })
    }

    async fn attach(self, c: &mut PgConnection) -> Result<(), sqlx::Error> {
        let protected: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock_shared($1)")
            .bind(PRIMARY)
            .fetch_one(&mut *c)
            .await?;
        if !protected {
            return Err(sqlx::Error::Protocol(BUSY.into()));
        }
        // A stale pool can briefly acquire a share of the successor's PRIMARY.
        // Check the original backend *and* its random generation under a new
        // statement snapshot. SQLx closes the connection when after_connect fails.
        let ours:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM pg_locks WHERE locktype='advisory'
            AND database=(SELECT oid FROM pg_database WHERE datname=current_database()) AND pid=$1
            AND objsubid=2 AND classid=$2::integer::oid AND objid=$3::integer::oid AND mode='ExclusiveLock' AND granted)")
            .bind(self.pid).bind(self.nonce.0).bind(self.nonce.1).fetch_one(c).await?;
        if !ours {
            return Err(sqlx::Error::Protocol("realm generation ended".into()));
        }
        Ok(())
    }

    pub(crate) fn pool(self, max: u32, timeout: Duration) -> PgPoolOptions {
        PgPoolOptions::new()
            .max_connections(max)
            .acquire_timeout(timeout)
            .after_connect(move |c, _| Box::pin(self.attach(c)))
    }
}

pub(crate) async fn publish_ready(c: &mut PgConnection) -> Result<()> {
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(READY)
        .execute(c)
        .await?;
    Ok(())
}
pub(crate) async fn withdraw_ready(c: &mut PgConnection) -> Result<()> {
    sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(READY)
        .execute(c)
        .await?;
    Ok(())
}

/// Only used after the import's transient schema-initialization pool has closed.
/// PRIMARY remains continuously held while the same session promotes back to an
/// exclusive lock for the complete atomic snapshot replay.
pub(crate) async fn resume_exclusive(c: &mut PgConnection) -> Result<()> {
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(PRIMARY)
        .execute(&mut *c)
        .await?;
    sqlx::query("SELECT pg_advisory_unlock_shared($1)")
        .bind(PRIMARY)
        .execute(c)
        .await?;
    Ok(())
}
