//! Transactional storage for native BaseItem (stackable item) balances.
//! The caller resolves the authenticated player, owner epoch and trusted item catalog.
use serde::Serialize;
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration;

mod player_turn;
mod snapshot;
use player_turn::PlayerTurns;

#[derive(Clone)]
pub struct Store {
    pool: PgPool,
    turns: Arc<PlayerTurns>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid {0}")]
    Invalid(&'static str),
    #[error("unknown player")]
    UnknownPlayer,
    #[error("player ownership has changed")]
    StaleEpoch,
    #[error("operation key conflicts with its previous payload")]
    Conflict,
    #[error("insufficient balance")]
    Insufficient,
    #[error("player is busy; retry with the same operation ID")]
    Busy,
    #[error("balance exceeds the native int64 range")]
    Overflow,
    #[error("unknown campaign")]
    UnknownCampaign,
    #[error("unsupported asset schema revision")]
    Schema,
    #[error("snapshot rejected: {0}")]
    Snapshot(&'static str),
    #[error(transparent)]
    File(#[from] std::io::Error),
    #[error(transparent)]
    Database(sqlx::Error),
}

impl From<sqlx::Error> for Error {
    fn from(err: sqlx::Error) -> Self {
        if let Some(db_err) = err.as_database_error() {
            match db_err.code().as_deref() {
                Some("OF001") => return Self::UnknownPlayer,
                Some("OF002") => return Self::StaleEpoch,
                Some("OF003") => return Self::Conflict,
                Some("OF004") => return Self::Insufficient,
                Some("22003") => return Self::Overflow,
                Some("55P03") => return Self::Busy,
                _ => {}
            }
        }
        Self::Database(err)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Delta {
    pub item_id: i64,
    pub amount: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Balance {
    pub item_id: i64,
    pub quantity: i64,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Receipt {
    pub operation: String,
    pub balances: Vec<Balance>,
    pub replayed: bool,
}

fn validate_uid(uid: i64) -> Result<(), Error> {
    if (1..i64::from(u32::MAX)).contains(&uid) {
        Ok(())
    } else {
        Err(Error::Invalid("player UID"))
    }
}

fn validate_key(key: &str) -> Result<(), Error> {
    if (1..=96).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        Ok(())
    } else {
        Err(Error::Invalid("operation or campaign key"))
    }
}

fn canonical(deltas: &[Delta], grant_only: bool) -> Result<(Vec<i64>, Vec<i64>), Error> {
    if !(1..=128).contains(&deltas.len()) {
        return Err(Error::Invalid("number of item stacks (expected 1..128)"));
    }
    let mut ordered = deltas.to_vec();
    ordered.sort_unstable_by_key(|d| d.item_id);
    if ordered.windows(2).any(|w| w[0].item_id == w[1].item_id) {
        return Err(Error::Invalid("duplicate item id"));
    }
    if ordered.iter().any(|d| {
        !(1..=i64::from(u32::MAX)).contains(&d.item_id)
            || d.amount == 0
            || (grant_only && d.amount < 0)
    }) {
        return Err(Error::Invalid("item id or quantity"));
    }
    Ok(ordered.into_iter().map(|d| (d.item_id, d.amount)).unzip())
}

impl Store {
    pub async fn connect(url: &str, max_connections: u32) -> Result<Self, Error> {
        if max_connections == 0 {
            return Err(Error::Invalid("connection pool size"));
        }
        let pool = PgPoolOptions::new()
            .max_connections(max_connections)
            .test_before_acquire(false)
            .after_connect(|connection, _| {
                Box::pin(async move {
                    sqlx::query("SET lock_timeout='2s'")
                        .execute(connection)
                        .await?;
                    Ok(())
                })
            })
            .acquire_timeout(Duration::from_secs(5))
            .connect(url)
            .await?;
        Ok(Self {
            pool,
            turns: Arc::new(PlayerTurns::default()),
        })
    }

    /// Bootstrap this domain independently of other schemas in the same database.
    pub async fn migrate(&self) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(55013722821486)")
            .execute(&mut *tx)
            .await?;
        let exists: bool =
            sqlx::query_scalar("SELECT to_regclass('ofsf_assets.version') IS NOT NULL")
                .fetch_one(&mut *tx)
                .await?;
        if !exists {
            sqlx::raw_sql(include_str!("../migrations/0001_assets.sql"))
                .execute(&mut *tx)
                .await?;
        }
        let revisions: Vec<i32> = sqlx::query_scalar("SELECT revision FROM ofsf_assets.version")
            .fetch_all(&mut *tx)
            .await?;
        match revisions.as_slice() {
            [1] => {
                sqlx::raw_sql(include_str!("../migrations/0002_legacy_snapshot.sql"))
                    .execute(&mut *tx)
                    .await?;
            }
            [2] => {}
            _ => return Err(Error::Schema),
        }
        tx.commit().await?;
        Ok(())
    }

    /// Idempotent provisioning. Ownership starts at epoch 1.
    pub async fn create_player(&self, uid: i64) -> Result<(), Error> {
        validate_uid(uid)?;
        sqlx::query("INSERT INTO ofsf_assets.player(uid) VALUES($1) ON CONFLICT (uid) DO NOTHING")
            .bind(uid)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn epoch(&self, uid: i64) -> Result<i64, Error> {
        validate_uid(uid)?;
        sqlx::query_scalar("SELECT epoch FROM ofsf_assets.player WHERE uid=$1")
            .bind(uid)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(Error::UnknownPlayer)
    }

    pub async fn claim_epoch(&self, uid: i64, expected_epoch: i64) -> Result<i64, Error> {
        validate_uid(uid)?;
        let mut tx = self.pool.begin().await?;
        let next = sqlx::query_scalar(
            "UPDATE ofsf_assets.player SET epoch=epoch+1 WHERE uid=$1 AND epoch=$2 RETURNING epoch",
        )
        .bind(uid)
        .bind(expected_epoch)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::StaleEpoch)?;
        tx.commit().await?;
        Ok(next)
    }

    /// Trusted operator or gameplay command. Reuse the same operation ID after an unknown commit.
    pub async fn apply(
        &self,
        uid: i64,
        epoch: i64,
        operation_id: &str,
        deltas: &[Delta],
    ) -> Result<Receipt, Error> {
        validate_uid(uid)?;
        validate_key(operation_id)?;
        let (ids, amounts) = canonical(deltas, false)?;
        let key = format!("mutation/{operation_id}");
        let lane = self.turns.reserve(uid)?;
        let _turn = lane.enter().await?;
        // The whole command is one autocommit statement. SQLx's PostgreSQL
        // fetch_one/fetch_optional drains ReadyForQuery, including commit errors.
        let (quantities, replayed): (Vec<i64>, bool) = sqlx::query_as(
            "SELECT quantities,replayed FROM ofsf_assets.apply_stack($1,$2,$3,$4,$5)",
        )
        .bind(uid)
        .bind(epoch)
        .bind(&key)
        .bind(&ids)
        .bind(&amounts)
        .fetch_one(&self.pool)
        .await?;
        Ok(receipt(key, ids, quantities, replayed))
    }

    /// Rewards are immutable once published. A new reward set needs a new campaign ID.
    pub async fn publish_campaign(&self, name: &str, grants: &[Delta]) -> Result<(), Error> {
        validate_key(name)?;
        let (ids, amounts) = canonical(grants, true)?;
        let rows = sqlx::query("INSERT INTO ofsf_assets.campaign(name,item_ids,quantities) VALUES($1,$2,$3)
            ON CONFLICT (name) DO UPDATE SET name=EXCLUDED.name
            WHERE ofsf_assets.campaign.item_ids=EXCLUDED.item_ids AND ofsf_assets.campaign.quantities=EXCLUDED.quantities")
            .bind(name).bind(ids).bind(amounts).execute(&self.pool).await?;
        if rows.rows_affected() == 0 {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    /// The claim carries only the campaign ID. Reward content comes from the authority database.
    pub async fn claim_campaign(&self, uid: i64, epoch: i64, name: &str) -> Result<Receipt, Error> {
        validate_uid(uid)?;
        validate_key(name)?;
        let key = format!("campaign/{name}");
        let lane = self.turns.reserve(uid)?;
        let _turn = lane.enter().await?;
        let (ids, quantities, replayed): (Vec<i64>, Vec<i64>, bool) = sqlx::query_as(
            "SELECT c.item_ids,r.quantities,r.replayed FROM ofsf_assets.campaign c
             CROSS JOIN LATERAL ofsf_assets.apply_stack($1,$2,$3,c.item_ids,c.quantities) r
             WHERE c.name=$4",
        )
        .bind(uid)
        .bind(epoch)
        .bind(&key)
        .bind(name)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(Error::UnknownCampaign)?;
        Ok(receipt(key, ids, quantities, replayed))
    }

    pub async fn balances(&self, uid: i64) -> Result<Vec<Balance>, Error> {
        validate_uid(uid)?;
        let rows: Vec<(Option<i64>, Option<i64>)> = sqlx::query_as(
            "SELECT s.item_id,s.quantity FROM ofsf_assets.player p LEFT JOIN ofsf_assets.stack s USING(uid)
             WHERE p.uid=$1 ORDER BY s.item_id",
        )
        .bind(uid)
        .fetch_all(&self.pool)
        .await?;
        if rows.is_empty() {
            return Err(Error::UnknownPlayer);
        }
        Ok(rows
            .into_iter()
            .filter_map(|(id, count)| id.zip(count))
            .map(|(item_id, quantity)| Balance { item_id, quantity })
            .collect())
    }
}

fn receipt(operation: String, ids: Vec<i64>, quantities: Vec<i64>, replayed: bool) -> Receipt {
    let balances = ids
        .into_iter()
        .zip(quantities)
        .map(|(item_id, quantity)| Balance { item_id, quantity })
        .collect();
    Receipt {
        operation,
        balances,
        replayed,
    }
}
