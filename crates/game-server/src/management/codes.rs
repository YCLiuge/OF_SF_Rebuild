use super::{
    actions, configuration,
    directory::{self, RewardUse},
    Fault,
};
use crate::{economy, proto as pb};
use prost::Message;
use serde_json::{json, Value};
use sqlx::{Acquire, PgPool, Postgres, Row, Transaction};
use std::collections::BTreeMap;

pub(super) fn amounts(v: &Value, usage: RewardUse) -> Result<BTreeMap<u32, i64>, Fault> {
    let mut items = BTreeMap::new();
    let entries = match v.get("rewards") {
        Some(s) => s.as_array().ok_or(Fault::bad())?.as_slice(),
        None if usage == RewardUse::Mail => &[],
        _ => return Err(Fault::bad()),
    };
    // Mail and redemption are naturally bounded by the set of eligible unique
    // templates below. Inventory mutations are a separate, small GM operation.
    if (usage == RewardUse::Inventory && entries.len() > 16)
        || (usage != RewardUse::Mail && entries.is_empty())
    {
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
mod settings;
#[cfg(test)]
pub(super) use settings::tests::regression as settings_regression;

fn code(raw: &str) -> Option<String> {
    // Match the request receipt bound before trimming. Excessive padding must
    // not make otherwise valid requests skip the replay cache.
    if raw.len() > 128 {
        return None;
    }
    let s = raw.trim();
    ((1..=48).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
    .then(|| s.to_ascii_uppercase())
}
const WEAPONS: &str = "OFWEAPONS";
const PERMANENT: &[&str] = &["OFALLITEMS", "OFFULLSAVE", "OFMAXROSTER", WEAPONS];
const SHOP: &[&str] = &["OFMONTH", "OFPASS", "OFGEMS", "OFSALE"];

fn per_player_limit(n: &Value) -> Result<i64, Fault> {
    n.as_i64()
        .filter(|n| (1..=10_000_000).contains(n))
        .ok_or(Fault::bad())
}

pub(super) async fn change(db: &PgPool, actor: &str, op: &str, v: &Value) -> Result<Value, Fault> {
    let key = code(v["code"].as_str().ok_or(Fault::bad())?).ok_or(Fault::bad())?;
    let issue = op == "codes.issue";
    if issue && v.get("update_settings").is_some() {
        return settings::edit(db, actor, &key, v).await;
    }
    let mut tx = db.begin().await?;
    let mut detail = key.clone();
    if issue && v.get("update_limit").is_some() {
        // Make edits explicit. A retry of an issue request must never change a live code.
        actions::only(v, &["code", "update_limit", "per_player_limit"])?;
        if v["update_limit"] != true {
            return Err(Fault::bad());
        }
        let limit = per_player_limit(&v["per_player_limit"])?;
        let old: Option<i64> = sqlx::query_scalar(
            "SELECT per_player_limit FROM of_native_codes WHERE code=$1 AND enabled FOR UPDATE",
        )
        .bind(&key)
        .fetch_optional(&mut *tx)
        .await?;
        let old = old.ok_or(Fault(409, "code_not_editable"))?;
        sqlx::query("UPDATE of_native_codes SET per_player_limit=$2 WHERE code=$1")
            .bind(&key)
            .bind(limit)
            .execute(&mut *tx)
            .await?;
        detail = format!("{key} per_player_limit {old}->{limit}");
    } else if issue {
        actions::only(
            v,
            &[
                "code",
                "kind",
                "rewards",
                "quota",
                "expires_at",
                "per_player_limit",
            ],
        )?;
        let kind = v
            .get("kind")
            .map_or(Some("redemption"), Value::as_str)
            .filter(|k| matches!(*k, "redemption" | "inherit"))
            .ok_or(Fault::bad())?;
        // Existing custom codes continue to take precedence over the built-in fallback.
        if economy::explorer::is_claim(&key)
            || PERMANENT.contains(&key.as_str())
            || SHOP.contains(&key.as_str())
            || key == "OFALLITEMS-PROMOTION"
        {
            return Err(Fault::bad());
        }
        let limit = v.get("per_player_limit").map_or(Ok(1), per_player_limit)?;
        let quota = settings::quota(&v["quota"])?;
        let expiry = settings::expiry(&v["expires_at"])?;
        let rewards = json!(amounts(v, RewardUse::Code)?).to_string();
        let inserted = sqlx::query(
            "INSERT INTO of_native_codes(code,kind,quota,expires_at,rewards,per_player_limit)
            VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING",
        )
        .bind(&key)
        .bind(kind)
        .bind(quota)
        .bind(expiry)
        .bind(rewards)
        .bind(limit)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if inserted == 0 {
            return Err(Fault(409, "code_already_issued"));
        }
    } else {
        actions::only(v, &["code"])?;
        if sqlx::query(
            "WITH target AS (SELECT code FROM of_native_codes WHERE code=$1 FOR UPDATE)
             UPDATE of_native_codes c SET enabled=false FROM target WHERE c.code=target.code",
        )
        .bind(&key)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 0
        {
            return Err(Fault(404, "unknown_code"));
        }
    }
    actions::audit(&mut tx, actor, op, None, "ok", &detail).await?;
    tx.commit().await?;
    Ok(json!({"code":key,"enabled":issue}))
}

// The shop can issue several offers per request, so it has no comparable use counter.
// Count actual per-role permanent flags, not internal promotion/installation markers.
async fn builtins(db: &PgPool) -> Result<Vec<Value>, Fault> {
    let keys: Vec<&str> = SHOP.iter().chain(PERMANENT).copied().collect();
    let rows = sqlx::query(
        "SELECT name, EXISTS(SELECT FROM of_native_codes WHERE code=name)
            OR (name=ANY($2) AND EXISTS(SELECT FROM of_native_econ_reserved_codes WHERE code=name)) AS shadowed,
            CASE WHEN name=ANY($2) THEN NULL ELSE
                (SELECT count(*) FROM of_native_permanent_codes WHERE code=name) END AS used
         FROM unnest($1::text[]) WITH ORDINALITY AS b(name,ord) ORDER BY ord",
    )
    .bind(&keys)
    .bind(SHOP)
    .fetch_all(db)
    .await?;
    let weapons = format!(
        "全套战斗武器，{} 个可用编号各 1 件（含不同品质）",
        economy::weapon_set::ids().len()
    );
    let mut list = Vec::with_capacity(rows.len());
    for row in rows {
        let name: &str = row.get("name");
        let description = match name {
            "OFMONTH" => "月卡权益邮件",
            "OFPASS" => "当期高级通行证权益邮件",
            "OFGEMS" => "菱石补给邮件",
            "OFSALE" => "商城优惠礼包邮件",
            "OFALLITEMS" => "全物品仓库及晋升凭证",
            "OFFULLSAVE" => "全开档，变更角色解锁和进度",
            "OFMAXROSTER" => "探索员全阵容养成",
            WEAPONS => weapons.as_str(),
            _ => continue,
        };
        let rule = if SHOP.contains(&name) {
            "按当期商店限制，通过邮箱领取"
        } else {
            "每角色 1 次 · 全服不限 · 长期有效"
        };
        let status = if row.get::<bool, _>("shadowed") {
            "shadowed"
        } else {
            "active"
        };
        list.push(
            json!({"code":name, "source":"builtin", "description":description,
            "rule":rule, "status":status, "used":row.get::<Option<i64>,_>("used")}),
        );
    }
    Ok(list)
}

pub(super) async fn list(db: &PgPool, v: &Value) -> Result<Value, Fault> {
    actions::only(v, &["include_names", "limit", "after", "query", "status"])?;
    let paged = ["limit", "after", "query", "status"]
        .iter()
        .any(|key| v.get(key).is_some());
    let filter = |key| match v.get(key) {
        None => Ok(""),
        Some(value) => value.as_str().filter(|s| s.len() <= 48).ok_or(Fault::bad()),
    };
    let after = filter("after")?;
    let query = filter("query")?.trim().to_ascii_uppercase();
    let status = filter("status")?;
    if !matches!(status, "" | "active" | "expired" | "exhausted" | "disabled") {
        return Err(Fault::bad());
    }
    let limit = v
        .get("limit")
        .map_or(Some(40), Value::as_i64)
        .filter(|n| (1..=100).contains(n))
        .ok_or(Fault::bad())?;
    // Limit both wire bytes from PostgreSQL and expanded rewards. The first
    // record is always complete. Count before applying the cursor and budgets
    // so the continuation never skips a short page's first omitted code.
    const PAGE_REWARDS: usize = 15_000;
    const PAGE_BYTES: i64 = 768 * 1024;
    let rows = sqlx::query(
        "WITH filtered AS (
            SELECT code, status FROM of_native_code_status
            WHERE ($1='' OR strpos(upper(code), $1)>0) AND ($2='' OR status=$2)
         ), page AS (
            SELECT * FROM filtered WHERE code>$3 ORDER BY code LIMIT $4
         ), sized AS (
            SELECT p.*,coalesce(sum(octet_length(c.rewards)) OVER (
                ORDER BY p.code ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING),0) AS prior_bytes
            FROM page p JOIN of_native_codes c ON c.code=p.code
         ), totals AS (
            SELECT count(*) AS total, count(*) FILTER(WHERE status='active') AS active,
                count(*) FILTER(WHERE code>$3) AS remaining FROM filtered
         )
         SELECT totals.*, c.code,c.kind,c.quota,c.expires_at,c.enabled,c.rewards,c.per_player_limit,p.status,
            CASE WHEN c.quota>0 THEN c.used ELSE GREATEST(c.used,
              (SELECT sum(claim_count)::bigint FROM of_native_code_claim WHERE code=c.code)) END AS claimed
         FROM totals LEFT JOIN sized p ON p.prior_bytes<$5 LEFT JOIN of_native_codes c ON c.code=p.code
         ORDER BY p.code",
    )
    .bind(&query)
    .bind(status)
    .bind(after)
    .bind(if paged { limit } else { PAGE_REWARDS as i64 })
    .bind(PAGE_BYTES)
    .fetch_all(db)
    .await?;
    let total: i64 = rows[0].get("total");
    let active: i64 = rows[0].get("active");
    let remaining: i64 = rows[0].get("remaining");
    let mut out = vec![];
    let mut names = BTreeMap::new();
    let mut maxima = BTreeMap::new();
    let mut count = 0;
    for r in rows {
        let Some(key) = r.get::<Option<String>, _>("code") else {
            continue;
        };
        // Never lose an entire page to a malformed record imported from an older realm.
        let parsed = serde_json::from_str::<BTreeMap<u32, i64>>(r.get("rewards"));
        let unreadable = parsed.is_err();
        let rewards = parsed.unwrap_or_default();
        count += rewards.len();
        if count > PAGE_REWARDS && !out.is_empty() {
            break;
        }
        if v["include_names"] == true {
            for id in rewards.keys() {
                names.entry(*id).or_insert_with(|| {
                    let item = directory::lookup(*id);
                    maxima.insert(*id, item.map_or(0, |r| RewardUse::Code.maximum(r)));
                    item.map_or("未命名物品", |r| r.1.as_str())
                });
            }
        }
        let mut entry = json!({"code":key,"kind":r.get::<String,_>("kind"),"rewards":rewards,
            "reward_count":rewards.len(),"revision":settings::revision(&r),
            "quota":r.get::<i64,_>("quota"),"per_player_limit":r.get::<i64,_>("per_player_limit"),
            "used":r.get::<i64,_>("claimed"),"status":r.get::<&str,_>("status"),"source":"issued",
            "expires_at":r.get::<Option<String>,_>("expires_at"),"enabled":r.get::<bool,_>("enabled")});
        if unreadable {
            entry["description"] = json!("历史奖励无法解析，请停用此码并核对来源");
        }
        out.push(entry);
    }
    let has_more = remaining > out.len() as i64;
    let mut result = json!({"builtin_codes":builtins(db).await?,
        "total":total,"enabled":active});
    if paged || has_more {
        result["has_more"] = json!(has_more);
        result["next"] = json!(out
            .last()
            .filter(|_| has_more)
            .and_then(|r| r["code"].as_str()));
    }
    result["codes"] = Value::Array(out);
    if v["include_names"] == true {
        result["item_names"] = json!(names);
        result["item_maximums"] = json!(maxima);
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
                code_str: if raw.len() <= 128 {
                    raw.into()
                } else {
                    String::new()
                },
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
    // New unlimited codes count per player, without serializing different users.
    // Keep imported nonzero global counters advancing even for an unlimited code.
    // An editor can change the lock branch while a claim waits. If PostgreSQL
    // rechecks and drops the shared candidate, lock the row by key regardless
    // of the old snapshot's quota. Never fall through to a built-in code.
    // KEY SHARE stays compatible with NO KEY UPDATE during that fallback, so
    // two waiters need not upgrade conflicting shared locks. Every settings
    // edit and withdrawal takes FOR UPDATE, excluding both claim paths.
    let row = sqlx::query(
        "WITH unlimited AS (
             SELECT * FROM of_native_codes WHERE code=$1 AND quota=0 AND used=0 FOR KEY SHARE
         ), limited AS (
             SELECT * FROM of_native_codes WHERE code=$1 AND NOT EXISTS (SELECT FROM unlimited) FOR NO KEY UPDATE
         )
         SELECT kind, quota, used, rewards, per_player_limit,
                enabled AND (expires_at IS NULL OR expires_at >=
                    to_char(clock_timestamp() AT TIME ZONE 'Asia/Shanghai','YYYY-MM-DD HH24:MI:SS')) AS active
         FROM (SELECT * FROM unlimited UNION ALL SELECT * FROM limited) AS locked",
    )
    .bind(&key)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        if msg != 2151 {
            return Ok(None);
        }
        if key != WEAPONS {
            return economy::permanent::redeem(tx, uid, raw, packet).await;
        }
        let mut save = tx.begin().await?;
        let first = sqlx::query(
            "INSERT INTO of_native_permanent_codes(uid,code) VALUES($1,$2) ON CONFLICT DO NOTHING",
        )
        .bind(uid)
        .bind(WEAPONS)
        .execute(&mut *save)
        .await?
        .rows_affected();
        if first == 0 {
            save.rollback().await?;
            return Ok(failure(891));
        }
        let (items, mut frames) = match economy::weapon_set::grant(&mut save, uid).await? {
            Ok(awards) => awards,
            Err(status) => {
                save.rollback().await?;
                return Ok(failure(status));
            }
        };
        save.commit().await?;
        frames.push((msg + 1, packet, response(1, items)));
        return Ok(Some(frames));
    };
    if !row.get::<bool, _>("active") || (msg == 3001) != (row.get::<&str, _>("kind") == "inherit") {
        return Ok(failure(890));
    }
    let quota: i64 = row.get("quota");
    let used: i64 = row.get("used");
    let rewards: &str = row.get("rewards");
    let limit: i64 = row.get("per_player_limit");
    // Without a packet ID there is no replay receipt. A one-shot code can
    // rely on the unique player claim alone, but a repeatable code cannot.
    if limit > 1 && packet == 0 {
        return Ok(failure(890));
    }
    // The receipt, personal count, inventory and global counter must commit together.
    // Reserve atomically even if two independent sessions were to reach this point.
    let mut save = tx.begin().await?;
    let reserved = sqlx::query(
        "INSERT INTO of_native_code_claim AS c(uid,code) VALUES($1,$2)
         ON CONFLICT(uid,code) DO UPDATE SET claim_count=c.claim_count+1
         WHERE c.claim_count<$3",
    )
    .bind(uid)
    .bind(&key)
    .bind(limit)
    .execute(&mut *save)
    .await?
    .rows_affected();
    if reserved == 0 {
        save.rollback().await?;
        return Ok(failure(891));
    }
    if quota > 0 && used >= quota {
        save.rollback().await?;
        return Ok(failure(892));
    }
    let Ok(items) = serde_json::from_str::<BTreeMap<u32, i64>>(rewards) else {
        save.rollback().await?;
        return Ok(failure(890));
    };
    let amounts = items.into_iter().collect::<Vec<_>>();
    let (awards, mut frames) = match economy::code_rewards(&mut save, uid, &amounts).await? {
        Ok(value) => value,
        Err(status) => {
            save.rollback().await?;
            return Ok(failure(status));
        }
    };
    if quota > 0 || used != 0 {
        sqlx::query("UPDATE of_native_codes SET used=used+1 WHERE code=$1")
            .bind(&key)
            .execute(&mut *save)
            .await?;
    }
    save.commit().await?;
    frames.push((msg + 1, packet, response(1, awards)));
    Ok(Some(frames))
}
