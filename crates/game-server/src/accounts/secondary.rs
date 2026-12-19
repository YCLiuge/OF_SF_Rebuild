use crate::{network::Peer, proto as pb, wire::Packet};
use anyhow::Result;
use hmac::{Hmac, Mac};
use prost::Message;
use sha2::Sha256;
use sqlx::PgPool;
use std::{
    collections::VecDeque,
    path::Path,
    sync::{Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
type Saved = (Vec<u8>, Vec<u8>, i32, i64, Option<i64>);
#[derive(Default)]
pub(crate) struct Receipts(OnceLock<([u8; 32], Mutex<VecDeque<(u32, [u8; 32], i32)>>)>);
static LANES: Semaphore = Semaphore::const_new(2);
static LENGTH: OnceLock<usize> = OnceLock::new();
pub(crate) fn load(root: &Path) -> Result<()> {
    if LENGTH.get().is_some() {
        return Ok(());
    }
    let cfg: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("data/GlobalConfig.json"))?)?;
    let n = cfg["config"]["datas"]
        .as_array()
        .and_then(|v| {
            v.iter()
                .find(|v| v["key"] == "SecondaryVerificationPasswordLength")
        })
        .and_then(|v| v["values"][0].as_str())
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| (1..=128).contains(n))
        .ok_or_else(|| anyhow::anyhow!("invalid national secondary PIN length"))?;
    let _ = LENGTH.set(n);
    Ok(())
}
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
const READ:&str="SELECT salt,verifier,failures,blocked_until,verified_epoch FROM of_native_secondary_pin WHERE uid=$1";
pub(crate) async fn handle(db: &PgPool, p: &Peer, r: &Packet) -> Result<()> {
    let uid = i64::from(p.player.uid);
    let epoch = p.player.epoch;
    let q = pb::SpOperateReq::decode(r.body.clone())?;
    let kind = q.operate_type;
    let (secret, cache) = p
        .secondary_receipts
        .0
        .get_or_init(|| (rand::random(), Mutex::default()));
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("32-byte replay key");
    mac.update(&r.body);
    let digest: [u8; 32] = mac.finalize().into_bytes().into();
    let prior = (r.packet_id != 0)
        .then(|| {
            cache
                .lock()
                .unwrap()
                .iter()
                .find(|(n, d, _)| *n == r.packet_id && *d == digest)
                .map(|v| v.2)
        })
        .flatten();
    let original: Option<Saved> = sqlx::query_as(READ).bind(uid).fetch_optional(db).await?;
    let send = |code, row: &Option<Saved>| {
        p.send(
            2696,
            r.packet_id,
            pb::SpOperateRsp {
                status: code,
                operate_type: kind,
                sp_open_status: row.is_some(),
                sp_check_status: row.as_ref().is_some_and(|v| v.4 == Some(epoch)),
            }
            .encode_to_vec()
            .into(),
        )
    };
    if let Some(code) = prior {
        send(code, &original)?;
        return Ok(());
    }
    let valid = |s: &str| {
        s.len() == *LENGTH.get().expect("national PIN length")
            && s.bytes().all(|b| b.is_ascii_digit())
    };
    if !(1..=4).contains(&kind) || !valid(&q.password) || (kind == 2 && !valid(&q.old_password)) {
        send(3, &original)?;
        return Ok(());
    }
    if (kind == 1) != original.is_none() || original.as_ref().is_some_and(|v| v.3 > now()) {
        send(2, &original)?;
        return Ok(());
    }
    let Ok(Ok(permit)) = tokio::time::timeout(Duration::from_secs(2), LANES.acquire()).await else {
        send(2, &original)?;
        return Ok(());
    };
    let credential = original.as_ref().map(|v| (v.0.clone(), v.1.clone()));
    let (correct, replacement) =
        tokio::task::spawn_blocking(move || -> Result<(bool, Option<(Vec<u8>, Vec<u8>)>)> {
            let _permit = permit;
            let old = if kind == 2 {
                &q.old_password
            } else {
                &q.password
            };
            if let Some((salt, verifier)) = credential {
                if !bool::from(
                    super::derive_legacy(old.as_bytes(), &salt)?
                        .as_slice()
                        .ct_eq(&verifier),
                ) {
                    return Ok((false, None));
                }
            }
            let replacement = if matches!(kind, 1 | 2) {
                let salt = rand::random::<[u8; 16]>();
                Some((
                    salt.to_vec(),
                    super::derive_legacy(q.password.as_bytes(), &salt)?.to_vec(),
                ))
            } else {
                None
            };
            Ok((true, replacement))
        })
        .await??;
    let mut tx = db.begin().await?;
    sqlx::query("SELECT uid FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE")
        .bind(uid)
        .bind(epoch)
        .fetch_one(&mut *tx)
        .await?;
    let mut row: Option<Saved> = sqlx::query_as(READ)
        .bind(uid)
        .fetch_optional(&mut *tx)
        .await?;
    let mut cacheable = true;
    let status = if row != original {
        cacheable = false;
        2
    } else if !correct {
        if let Some(v) = &mut row {
            let misses = v.2 + 1;
            v.2 = if misses >= 5 { 0 } else { misses };
            v.3 = if misses >= 5 { now() + 60 } else { 0 };
            v.4 = None;
            sqlx::query("UPDATE of_native_secondary_pin SET failures=$2,blocked_until=$3,verified_epoch=NULL WHERE uid=$1").bind(uid).bind(v.2).bind(v.3).execute(&mut *tx).await?;
        }
        2
    } else {
        if kind == 4 {
            sqlx::query("DELETE FROM of_native_secondary_pin WHERE uid=$1")
                .bind(uid)
                .execute(&mut *tx)
                .await?;
            row = None;
        } else if let Some((salt, verifier)) = replacement {
            sqlx::query("INSERT INTO of_native_secondary_pin VALUES($1,$2,$3,0,0,$4) ON CONFLICT(uid) DO UPDATE SET salt=excluded.salt,verifier=excluded.verifier,failures=0,blocked_until=0,verified_epoch=excluded.verified_epoch")
                .bind(uid).bind(&salt).bind(&verifier).bind(epoch).execute(&mut *tx).await?;
            row = Some((salt, verifier, 0, 0, Some(epoch)));
        } else if let Some(v) = &mut row {
            sqlx::query("UPDATE of_native_secondary_pin SET failures=0,blocked_until=0,verified_epoch=$2 WHERE uid=$1").bind(uid).bind(epoch).execute(&mut *tx).await?;
            v.4 = Some(epoch);
        }
        1
    };
    tx.commit().await?;
    if cacheable && r.packet_id != 0 {
        let mut cache = cache.lock().unwrap();
        if cache.len() >= 64 {
            cache.pop_front();
        }
        cache.push_back((r.packet_id, digest, status));
    }
    send(status, &row)?;
    Ok(())
}
