//! Optional national PC issuer authentication. Only a verified HMAC subject is mapped to a realm slot.
use super::{seats::LauncherTicket, Accounts, Result};
#[cfg(test)]
use crate::auth::Player;
use crate::proto::VerifyLoginTokenReq;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use sqlx::{PgPool, Postgres, Transaction};
use std::{future::Future, net::IpAddr, sync::OnceLock};
use tokio::sync::Semaphore;
pub const ISSUER: &str = "sdkapi-of.inutan.com";
#[cfg(any(not(windows), test))]
pub const PATH: &str = "/webapi/checkUserInfo";
const URL: &str = "https://sdkapi-of.inutan.com/webapi/checkUserInfo";
pub(super) const DDL:&str="CREATE TABLE IF NOT EXISTS of_native_sdk_salt(singleton boolean PRIMARY KEY CHECK(singleton),salt bytea NOT NULL CHECK(octet_length(salt)=32));CREATE TABLE IF NOT EXISTS of_native_sdk_bindings(subject bytea PRIMARY KEY CHECK(octet_length(subject)=32),uid bigint NOT NULL UNIQUE REFERENCES of_native_players ON DELETE CASCADE);";
struct Config {
    salt: Vec<u8>,
    create: bool,
}
static SETTINGS: OnceLock<Config> = OnceLock::new();
static REQUESTS: Semaphore = Semaphore::const_new(8);
#[cfg(any(not(windows), test))]
mod issuer;
pub(crate) async fn migrate(db: &PgPool) -> std::result::Result<(), sqlx::Error> {
    sqlx::raw_sql(DDL).execute(db).await?;
    Ok(())
}
fn validate_config(bind: IpAddr, url: &str, create: &str) -> anyhow::Result<Option<bool>> {
    if url.trim().is_empty() {
        return Ok(None);
    }
    anyhow::ensure!(
        url.trim() == URL,
        "QuickSDK requires the national PC product's fixed HTTPS verifier"
    );
    anyhow::ensure!(
        bind.is_loopback(),
        "QuickSDK verification requires a loopback game listener"
    );
    Ok(Some(match create {
        "0" => false,
        "1" => true,
        _ => anyhow::bail!("OF_QUICKSDK_CREATE_PLAYERS must be 0 or 1"),
    }))
}
async fn salt(tx: &mut Transaction<'_, Postgres>) -> std::result::Result<Vec<u8>, sqlx::Error> {
    sqlx::query("INSERT INTO of_native_sdk_salt VALUES(true,$1) ON CONFLICT DO NOTHING")
        .bind(rand::random::<[u8; 32]>().to_vec())
        .execute(&mut **tx)
        .await?;
    sqlx::query_scalar("SELECT salt FROM of_native_sdk_salt WHERE singleton")
        .fetch_one(&mut **tx)
        .await
}
pub(crate) async fn configure(db: &PgPool, bind: IpAddr) -> anyhow::Result<()> {
    let raw = std::env::var("OF_QUICKSDK_VERIFY_URL").unwrap_or_default();
    let create = std::env::var("OF_QUICKSDK_CREATE_PLAYERS").unwrap_or_else(|_| "0".into());
    let Some(create) = validate_config(bind, &raw, &create)? else {
        return Ok(());
    };
    migrate(db).await?;
    let mut tx = db.begin().await?;
    let value = salt(&mut tx).await?;
    tx.commit().await?;
    let _ = SETTINGS.set(Config {
        salt: value,
        create,
    });
    Ok(())
}
pub(crate) fn enabled() -> bool {
    SETTINGS.get().is_some()
}
fn subject(salt: &[u8], uid: &str) -> Option<Vec<u8>> {
    if !(1..=128).contains(&uid.len())
        || !uid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._@:+-".contains(&b))
    {
        return None;
    }
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(salt).ok()?;
    mac.update(ISSUER.as_bytes());
    mac.update(&[0]);
    mac.update(uid.as_bytes());
    Some(mac.finalize().into_bytes().to_vec())
}
async fn verified_ticket<F, Fut>(
    a: &Accounts,
    config: &Config,
    peer: IpAddr,
    uid: &str,
    proof: &str,
    check: F,
) -> Result<Option<LauncherTicket>>
where
    F: FnOnce(String, String) -> Fut,
    Fut: Future<Output = bool>,
{
    if !peer.is_loopback()
        || !(1..=4096).contains(&proof.len())
        || !proof.bytes().all(|b| (32..=126).contains(&b))
        || proof.starts_with("oft_")
        || proof.starts_with("ofk_")
    {
        return Ok(None);
    }
    let Some(hash) = subject(&config.salt, uid) else {
        return Ok(None);
    };
    let previous: Option<i64> =
        sqlx::query_scalar("SELECT uid FROM of_native_sdk_bindings WHERE subject=$1")
            .bind(&hash)
            .fetch_optional(&a.pool)
            .await?;
    if previous.is_none() && !config.create {
        return Ok(None);
    }
    // Neither a PG slot nor a gameplay worker is held during an issuer request.
    let Ok(permit) = REQUESTS.try_acquire() else {
        return Ok(None);
    };
    let approved = check(uid.to_owned(), proof.to_owned()).await;
    drop(permit);
    if !approved {
        return Ok(None);
    }
    let mut tx = a.pool.begin().await?;
    let lock = i64::from_be_bytes(hash[..8].try_into().expect("SHA-256 prefix"));
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(lock)
        .execute(&mut *tx)
        .await?;
    let bound:Option<(i64,String)>=sqlx::query_as("SELECT p.uid,p.slot FROM of_native_sdk_bindings b JOIN of_native_players p USING(uid) WHERE b.subject=$1 FOR NO KEY UPDATE OF p").bind(&hash).fetch_optional(&mut *tx).await?;
    if previous.is_some() && previous != bound.as_ref().map(|r| r.0) {
        return Ok(None);
    }
    let mut label_changed = false;
    let (id, slot) = if let Some(value) = bound {
        value
    } else if config.create {
        let slot = format!("ofp_{:032x}", rand::random::<u128>());
        let name = format!("队长{}", &slot[slot.len() - 12..]);
        let pending = super::recovered::prepare(&mut tx).await?;
        let id:i64=sqlx::query_scalar("INSERT INTO of_native_players(uid,slot,username,name,name_key,salt,verifier) VALUES(of_native_next_uid(),$1,'~'||$1,$2,$2,''::bytea,''::bytea) RETURNING uid").bind(&slot).bind(&name).fetch_one(&mut *tx).await?;
        if pending {
            label_changed = super::recovered::claim(&mut tx, id, "sdk").await?;
        }
        sqlx::query("INSERT INTO of_native_legacy_profiles VALUES($1,true,true,$2)")
            .bind(id)
            .bind(vec![rand::random::<[u8; 32]>().to_vec()])
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO of_native_sdk_bindings VALUES($1,$2)")
            .bind(&hash)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        crate::economy::enroll_starter(&mut tx, id).await?;
        (id, slot)
    } else {
        return Ok(None);
    };
    let ticket = super::issue(&mut tx, id, "game", "oft_", 90).await?;
    super::recovered::finish(&a.pool, tx, label_changed).await?;
    Ok(Some(LauncherTicket::new(ticket, slot)))
}
pub(crate) async fn authenticate(
    a: &Accounts,
    peer: IpAddr,
    r: &VerifyLoginTokenReq,
) -> Result<Option<LauncherTicket>> {
    let Some(cfg) = SETTINGS.get() else {
        return Ok(None);
    };
    verified_ticket(
        a,
        cfg,
        peer,
        &r.sdk_uid,
        &r.login_token,
        |uid, proof| async move {
            #[cfg(test)]
            {
                tests::verify(&uid, &proof).await
            }
            #[cfg(all(windows, not(test)))]
            {
                crate::accounts::seats::verify_issuer(&uid, &proof).await
            }
            #[cfg(all(not(windows), not(test)))]
            {
                issuer::verify(&uid, &proof).await
            }
        },
    )
    .await
}
pub(crate) async fn restore_salt(
    tx: &mut Transaction<'_, Postgres>,
    archived: &serde_json::Value,
) -> anyhow::Result<()> {
    use base64::Engine;
    if let Some(raw) = archived.as_str() {
        let bytes = base64::engine::general_purpose::STANDARD.decode(raw)?;
        anyhow::ensure!(bytes.len() == 32, "invalid issuer mapping salt");
        sqlx::query("INSERT INTO of_native_sdk_salt VALUES(true,$1) ON CONFLICT(singleton) DO UPDATE SET salt=excluded.salt").bind(bytes).execute(&mut **tx).await?;
    }
    Ok(())
}
pub(crate) async fn restore_binding(
    tx: &mut Transaction<'_, Postgres>,
    uid: i64,
    archived: &serde_json::Value,
) -> anyhow::Result<()> {
    use base64::Engine;
    if let Some(raw) = archived.as_str() {
        let bytes = base64::engine::general_purpose::STANDARD.decode(raw)?;
        anyhow::ensure!(bytes.len() == 32, "invalid issuer mapping hash");
        sqlx::query("INSERT INTO of_native_sdk_bindings VALUES($1,$2)")
            .bind(bytes)
            .bind(uid)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}
mod operator;
pub(crate) use operator::command;
#[cfg(test)]
async fn verified<F, Fut>(
    a: &Accounts,
    config: &Config,
    peer: IpAddr,
    uid: &str,
    proof: &str,
    check: F,
) -> Result<Option<Player>>
where
    F: FnOnce(String, String) -> Fut,
    Fut: Future<Output = bool>,
{
    let Some(grant) = verified_ticket(a, config, peer, uid, proof, check).await? else {
        return Ok(None);
    };
    Ok(a.consume(&grant.ticket, Some(&grant.slot)).await?)
}
#[cfg(test)]
pub(super) async fn test_login(a: &Accounts, identity: &str, accepted: bool) -> Result<Option<Player>> {
    let config = Config { salt: vec![0x3f;32], create: true };
    verified(a, &config, [127,0,0,1].into(), identity, "fixture", |_,_| async move { accepted }).await
}
#[cfg(test)]
mod tests;
