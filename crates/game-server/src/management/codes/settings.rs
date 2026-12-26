//! Edits are optimistic on settings and serialized with redemptions. A claim
//! changes counters, never the revision of the settings seen by an operator.
use super::{actions, amounts, configuration, per_player_limit, Fault, RewardUse};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{postgres::PgRow, PgPool, Row};

#[cfg(test)]
pub(super) mod tests;

pub(super) fn quota(value: &Value) -> Result<i64, Fault> {
    value
        .as_i64()
        .filter(|n| (0..=10_000_000).contains(n))
        .ok_or(Fault::bad())
}

pub(super) fn expiry(value: &Value) -> Result<Option<&str>, Fault> {
    if value.is_null() {
        return Ok(None);
    }
    value
        .as_str()
        .filter(|s| configuration::valid_time(s))
        .map(Some)
        .ok_or(Fault::bad())
}

pub(super) fn revision(row: &PgRow) -> String {
    let metadata = json!([
        row.get::<&str, _>("code"),
        row.get::<&str, _>("kind"),
        row.get::<i64, _>("quota"),
        row.get::<i64, _>("per_player_limit"),
        row.get::<Option<&str>, _>("expires_at"),
        row.get::<bool, _>("enabled")
    ]);
    // Hash the existing reward text directly. No second parse or re-encoding of
    // thousands of items is necessary to compute the same token on read/write.
    let mut hash = Sha256::new();
    hash.update(metadata.to_string().as_bytes());
    hash.update(row.get::<&str, _>("rewards").as_bytes());
    hex::encode(hash.finalize())
}

pub(super) async fn edit(db: &PgPool, actor: &str, key: &str, v: &Value) -> Result<Value, Fault> {
    actions::only(
        v,
        &[
            "code",
            "update_settings",
            "revision",
            "quota",
            "per_player_limit",
            "expires_at",
            "enabled",
            "rewards",
        ],
    )?;
    if v["update_settings"] != true {
        return Err(Fault::bad());
    }
    let expected = v["revision"]
        .as_str()
        .filter(|s| {
            s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        .ok_or(Fault::bad())?;
    let new_quota = quota(&v["quota"])?;
    let limit = per_player_limit(&v["per_player_limit"])?;
    let expires = expiry(v.get("expires_at").ok_or(Fault::bad())?)?;
    let enabled = v
        .get("enabled")
        .map(|value| value.as_bool().ok_or(Fault::bad()))
        .transpose()?;
    let rewards = if v.get("rewards").is_some() {
        Some(json!(amounts(v, RewardUse::Code)?).to_string())
    } else {
        None
    };

    let mut tx = db.begin().await?;
    let row = sqlx::query(
        "SELECT code,kind,quota,per_player_limit,expires_at,enabled,rewards,used
         FROM of_native_codes WHERE code=$1 FOR UPDATE",
    )
    .bind(key)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Fault(409, "code_not_editable"))?;
    if revision(&row) != expected {
        return Err(Fault(409, "code_settings_changed"));
    }
    let old_quota: i64 = row.get("quota");
    let stored: i64 = row.get("used");
    // A claim may have committed while FOR UPDATE was waiting. Read in a new
    // statement after acquiring the row, never with the lock query's snapshot.
    // Counters and claims overlap, including on imported unlimited codes.
    let used = if old_quota == 0 {
        let claims: i64 = sqlx::query_scalar(
            "SELECT coalesce(sum(claim_count),0)::bigint
             FROM of_native_code_claim WHERE code=$1",
        )
        .bind(key)
        .fetch_one(&mut *tx)
        .await?;
        stored.max(claims)
    } else {
        stored
    };
    if new_quota > 0 && new_quota < used {
        return Err(Fault(409, "code_quota_below_used"));
    }
    // Maintain concurrent, per-role-only claiming for unlimited codes that do
    // not yet have a durable global counter. Never reset an existing counter.
    let counter = if new_quota == 0 && stored == 0 {
        0
    } else {
        used
    };
    let active = enabled.unwrap_or_else(|| row.get("enabled"));
    sqlx::query(
        "UPDATE of_native_codes SET quota=$2,per_player_limit=$3,expires_at=$4,
         enabled=$5,rewards=coalesce($6,rewards),used=$7 WHERE code=$1",
    )
    .bind(key)
    .bind(new_quota)
    .bind(limit)
    .bind(expires)
    .bind(active)
    .bind(rewards.as_deref())
    .bind(counter)
    .execute(&mut *tx)
    .await?;
    let changed = rewards
        .as_deref()
        .is_some_and(|r| r != row.get::<&str, _>("rewards"));
    let detail = format!(
        "{key} settings quota {old_quota}->{new_quota} per_player_limit {}->{limit} \
         enabled {}->{active} expires_at {:?}->{expires:?} rewards_changed={changed} used={used}",
        row.get::<i64, _>("per_player_limit"),
        row.get::<bool, _>("enabled"),
        row.get::<Option<&str>, _>("expires_at"),
    );
    actions::audit(&mut tx, actor, "codes.issue", None, "ok", &detail).await?;
    tx.commit().await?;
    Ok(json!({"code":key,"enabled":active}))
}
