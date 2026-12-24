use super::{actions, configuration, directory::{self, RewardUse}, Fault};
use crate::{economy, proto as pb};
use prost::Message;
use serde_json::{json, Value};
use sqlx::{PgPool, Postgres, Row, Transaction};
use std::collections::BTreeMap;

pub(super) fn amounts(v: &Value, usage: RewardUse) -> Result<BTreeMap<u32, i64>, Fault> {
    let mut items = BTreeMap::new();
    let entries = match v.get("rewards") {
        Some(s) => s.as_array().ok_or(Fault::bad())?.as_slice(),
        None if usage == RewardUse::Mail => &[],
        _ => return Err(Fault::bad()),
    };
    if entries.len() > 16 || (usage != RewardUse::Mail && entries.is_empty()) {
        return Err(Fault::bad());
    }
    for item in entries {
        actions::only(item, &["item", "quantity"])?;
        let id = item["item"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or(Fault::bad())?;
        let row = directory::lookup(id).ok_or(Fault::bad())?;
        let max = usage.maximum(row);
        let n = item["quantity"]
            .as_i64()
            .filter(|n| (1..=i64::from(max)).contains(n))
            .ok_or(Fault::bad())?;
        if items.insert(id, n).is_some() {
            return Err(Fault::bad());
        }
    }
    Ok(items)
}
fn code(raw: &str) -> Option<String> {
    let s = raw.trim();
    ((1..=48).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
    .then(|| s.to_ascii_uppercase())
}
pub(super) async fn change(db: &PgPool, actor: &str, op: &str, v: &Value) -> Result<Value, Fault> {
    let key = code(v["code"].as_str().ok_or(Fault::bad())?).ok_or(Fault::bad())?;
    let issue = op == "codes.issue";
    let mut tx = db.begin().await?;
    if issue {
        actions::only(v, &["code", "kind", "rewards", "quota", "expires_at"])?;
        let kind = v
            .get("kind")
            .map_or(Some("redemption"), Value::as_str)
            .filter(|k| matches!(*k, "redemption" | "inherit"))
            .ok_or(Fault::bad())?;
        if crate::economy::explorer::is_claim(&key)
            || matches!(key.as_str(), "OFALLITEMS" | "OFFULLSAVE" | "OFMAXROSTER" | "OFALLITEMS-PROMOTION") {
            return Err(Fault::bad());
        }
        let quota = v["quota"]
            .as_i64()
            .filter(|n| (0..=10_000_000).contains(n))
            .ok_or(Fault::bad())?;
        let expiry = if v["expires_at"].is_null() {
            None
        } else {
            Some(
                v["expires_at"]
                    .as_str()
                    .filter(|s| configuration::valid_time(s))
                    .ok_or(Fault::bad())?,
            )
        };
        let rewards = json!(amounts(v, RewardUse::Code)?).to_string();
        let inserted=sqlx::query("INSERT INTO of_native_codes(code,kind,quota,expires_at,rewards) VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING")
            .bind(&key).bind(kind).bind(quota).bind(expiry).bind(rewards).execute(&mut *tx).await?.rows_affected();
        if inserted == 0 {
            return Err(Fault(409, "code_already_issued"));
        }
    } else {
        actions::only(v, &["code"])?;
        if sqlx::query("UPDATE of_native_codes SET enabled=false WHERE code=$1")
            .bind(&key)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            == 0
        {
            return Err(Fault(404, "unknown_code"));
        }
    }
    actions::audit(&mut tx, actor, op, None, "ok", &key).await?;
    tx.commit().await?;
    Ok(json!({"code":key,"enabled":issue}))
}
pub(super) async fn list(db: &PgPool, v: &Value) -> Result<Value, Fault> {
    actions::only(v, &["include_names", "limit", "after", "query"])?;
    let paged = ["limit", "after", "query"]
        .iter()
        .any(|key| v.get(key).is_some());
    let filter = |key| match v.get(key) {
        None => Ok(""),
        Some(value) => value.as_str().filter(|s| s.len() <= 48).ok_or(Fault::bad()),
    };
    let after = filter("after")?;
    let query = filter("query")?.trim().to_ascii_uppercase();
    let limit = v
        .get("limit")
        .map_or(Some(40), Value::as_i64)
        .filter(|n| (1..=100).contains(n))
        .ok_or(Fault::bad())?;
    let mut rows = if paged {
        sqlx::query(
            "SELECT code,kind,quota,expires_at,enabled,rewards FROM of_native_codes
            WHERE code > $1 AND ($2 = '' OR strpos(upper(code), $2) > 0)
            ORDER BY code LIMIT $3",
        )
        .bind(after)
        .bind(&query)
        .bind(limit + 1)
        .fetch_all(db)
        .await?
    } else {
        sqlx::query(
            "SELECT code,kind,quota,expires_at,enabled,rewards FROM of_native_codes ORDER BY code",
        )
        .fetch_all(db)
        .await?
    };
    let has_more = paged && rows.len() > limit as usize;
    if has_more {
        rows.pop();
    }
    let mut out = vec![];
    let mut names = BTreeMap::new();
    for r in rows {
        let rewards: BTreeMap<u32, i64> =
            serde_json::from_str(r.get("rewards")).map_err(|_| Fault(503, "invalid_rewards"))?;
        if v["include_names"] == true {
            for id in rewards.keys() {
                names.insert(
                    *id,
                    directory::lookup(*id).map_or("未命名物品", |r| r.1.as_str()),
                );
            }
        }
        out.push(json!({"code":r.get::<String,_>("code"),"kind":r.get::<String,_>("kind"),"rewards":rewards,"quota":r.get::<i64,_>("quota"),
            "expires_at":r.get::<Option<String>,_>("expires_at"),"enabled":r.get::<bool,_>("enabled")}));
    }
    let mut result = json!({"codes":out});
    if paged {
        result["has_more"] = json!(has_more);
        if after.is_empty() && query.is_empty() {
            let (total, enabled): (i64, i64) = sqlx::query_as(
                "SELECT count(*), count(*) FILTER (WHERE enabled) FROM of_native_codes",
            )
            .fetch_one(db)
            .await?;
            result["total"] = json!(total);
            result["enabled"] = json!(enabled);
        }
    }
    if v["include_names"] == true {
        result["item_names"] = json!(names)
    }
    Ok(result)
}
type Frames = Vec<(u32, u32, Vec<u8>)>;
// The caller has already locked the player's physical session and checked packet replay.
pub(crate) async fn redeem(
    tx: &mut Transaction<'_, Postgres>,
    uid: i64,
    raw: &str,
    msg: u32,
    packet: u32,
) -> Result<Option<Frames>, sqlx::Error> {
    let response = |status, rewards: Vec<pb::ItemDetail>| {
        if msg == 3001 {
            pb::InheritCodeUseRsp {
                status,
                code_str: raw.into(),
                rewards,
            }
            .encode_to_vec()
        } else {
            pb::UseRedemptionCodeRsp {
                status,
                code: if status == 1 {
                    raw.into()
                } else {
                    String::new()
                },
                rewards,
            }
            .encode_to_vec()
        }
    };
    let failure = |status| Some(vec![(msg + 1, packet, response(status, vec![]))]);
    let Some(key) = code(raw) else {
        return Ok(failure(890));
    };
    // Immutable quotas let PostgreSQL choose exactly one lock branch.
    // Unlimited claims share a lock against withdrawal. Limited claims read
    // the remaining quota only after obtaining the exclusive row lock.
    let row = sqlx::query(
        "WITH unlimited AS (
             SELECT * FROM of_native_codes WHERE code=$1 AND quota=0 FOR SHARE
         ), limited AS (
             SELECT * FROM of_native_codes WHERE code=$1 AND quota>0 FOR UPDATE
         )
         SELECT kind, quota, used, rewards,
                enabled AND (expires_at IS NULL OR expires_at >=
                    to_char(clock_timestamp() AT TIME ZONE 'Asia/Shanghai','YYYY-MM-DD HH24:MI:SS')) AS active,
                EXISTS(SELECT FROM of_native_code_claim WHERE uid=$2 AND code=$1) AS claimed
         FROM (SELECT * FROM unlimited UNION ALL SELECT * FROM limited) AS locked",
    )
    .bind(&key)
    .bind(uid)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return if msg == 2151 {
            economy::permanent::redeem(tx, uid, raw, packet).await
        } else {
            Ok(None)
        };
    };
    if !row.get::<bool,_>("active") || (msg == 3001) != (row.get::<&str,_>("kind") == "inherit") {
        return Ok(failure(890));
    }
    let quota: i64 = row.get("quota");
    let used: i64 = row.get("used");
    let rewards: &str = row.get("rewards");
    let claimed: bool = row.get("claimed");
    if claimed {
        return Ok(failure(891));
    }
    if quota > 0 && used >= quota {
        return Ok(failure(892));
    }
    let items: BTreeMap<u32, i64> =
        serde_json::from_str(rewards).map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
    let amounts = items.into_iter().collect::<Vec<_>>();
    let (awards, mut frames) = match economy::code_rewards(tx, uid, &amounts).await? {
        Ok(value) => value,
        Err(status) => return Ok(failure(status)),
    };
    sqlx::query("INSERT INTO of_native_code_claim(uid,code) VALUES($1,$2)")
        .bind(uid)
        .bind(&key)
        .execute(&mut **tx)
        .await?;
    if quota > 0 {
        sqlx::query("UPDATE of_native_codes SET used=used+1 WHERE code=$1")
            .bind(&key)
            .execute(&mut **tx)
            .await?;
    }
    frames.push((msg + 1, packet, response(1, awards)));
    Ok(Some(frames))
}
