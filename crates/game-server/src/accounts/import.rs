//! Personal launcher imports are scoped by short-lived account tickets and journalled before first native entry.
use super::{digest, Failure, Result};
use serde_json::{json, Value};
use sqlx::{PgPool, Postgres, Transaction};
use std::{collections::BTreeSet, path::Path, sync::OnceLock};
use tokio::sync::Semaphore;
mod assets;
mod catalog;
mod cold;
mod identity;
mod progress;
pub(crate) mod fishing_recovery;
mod world;
use catalog::Catalog;
pub(crate) use cold::restore_cold;
type Tx<'a> = Transaction<'a, Postgres>;
#[cfg(test)]
pub(super) async fn test_identity(tx: &mut Tx<'_>, uid: i64, label: i64) -> Result<Value> {
    let src = json!({"uid":label});
    identity::apply(tx, uid, &src, &json!({"uid_mode":"original"})).await
}

/// A recycled display number conveys no ownership of an older account.
pub(super) async fn import_state(tx: &mut Tx<'_>, uid: i64) -> Result<(bool,i64,i64,bool)> {
    Ok(sqlx::query_as("SELECT epoch=0 AND (import_pristine OR (last_join=0 AND main_snapshot IS NULL)),
        coalesce(public_label,uid),epoch,
        ((public_label IS NOT NULL AND NOT EXISTS(SELECT FROM of_native_recovered_labels r
            WHERE r.claimed_uid=p.uid AND r.label=p.public_label))
        OR (source_local_uid IS NOT NULL AND source_local_uid<>uid))
        FROM of_native_players p WHERE uid=$1")
        .bind(uid).fetch_one(&mut **tx).await?)
}
static CATALOG: OnceLock<Catalog> = OnceLock::new();
pub(crate) static UPLOADS: Semaphore = Semaphore::const_new(4);
static WRITERS: Semaphore = Semaphore::const_new(4);
const GEAR_LIMIT: usize = 24_000;
const STACK_LIMIT: usize = 32_000;
const FIELDS: &[&str] = &[
    "name",
    "name_key",
    "public_label",
    "wire_id",
    "birthday",
    "hide_birthday",
    "sign",
    "hide_value",
    "head",
    "level",
    "exp",
    "world_selected",
    "world_highest",
    "main_snapshot",
    "scene",
    "channel",
    "position",
    "rotation",
    "exploration_pet",
    "avatar_frame",
    "pendant",
    "wallpaper",
    "phone_case",
    "team_leader_badge",
];
pub(crate) async fn load(db: &PgPool, root: &Path) -> anyhow::Result<()> {
    sqlx::raw_sql(include_str!("import/schema.sql"))
        .execute(db)
        .await?;
    sqlx::raw_sql(fishing_recovery::SCHEMA).execute(db).await?;
    CATALOG.get_or_init(|| Catalog::new(root));
    Ok(())
}
fn bad() -> Failure {
    Failure(400, "invalid_import_data")
}
fn rows(v: &Value, max: usize) -> Result<&Vec<Value>> {
    v.as_array().filter(|a| a.len() <= max).ok_or_else(bad)
}
fn number(v: &Value, max: u64) -> Result<u64> {
    v.as_u64().filter(|n| *n <= max).ok_or_else(bad)
}
fn obj(s: String) -> Result<Value> {
    serde_json::from_str(&s).map_err(|_| Failure(500, "invalid_import_journal"))
}
fn tables() -> Vec<String> {
    progress::TABLES
        .iter()
        .chain(assets::TABLES)
        .chain(world::TABLES)
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(str::to_owned)
        .collect()
}
fn key(v: Option<&Value>) -> Result<&str> {
    v.and_then(Value::as_str)
        .filter(|id| {
            id.len() == 36
                && id.starts_with("ofv_")
                && id[4..]
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        .ok_or(Failure(400, "invalid_preview_id"))
}
fn validate(data: &Value) -> Result<(Value, Value)> {
    let c = CATALOG
        .get()
        .ok_or(Failure(503, "import_service_unavailable"))?;
    let src = identity::source(data.get("identity"))?;
    let (mut plan, mut counts) = progress::validate(c, data)?;
    assets::validate(c, data, &mut plan, &mut counts)?;
    world::validate(c, data, &mut plan, &mut counts)?;
    let mut skipped = 0i64;
    for k in [
        "heroes",
        "quests",
        "chapters",
        "achievements",
        "stacks",
        "gear",
        "outfits",
    ] {
        skipped += data[k].as_array().map_or(0, Vec::len) as i64
            - plan[k].as_array().map_or(0, Vec::len) as i64;
    }
    for k in ["additional_quests", "import_quest_history"] {
        skipped -= plan[k].as_array().map_or(0, Vec::len) as i64;
    }
    counts["跳过记录"] = skipped.into();
    plan["identity"] = src;
    Ok((plan, counts))
}
async fn authorized(tx: &mut Tx<'_>, hash: &[u8]) -> Result<i64> {
    sqlx::query_scalar("SELECT p.uid FROM of_native_players p JOIN of_native_tickets t USING(uid) WHERE t.digest=$1 AND t.kind='import' AND t.expires>now() FOR NO KEY UPDATE OF p")
        .bind(hash).fetch_optional(&mut **tx).await?.ok_or(Failure(401,"import_login_required"))
}
pub(super) async fn request(db: &PgPool, action: &str, mut v: Value) -> Result<(u16, Value)> {
    let map = v.as_object().ok_or(Failure(400, "invalid_request"))?;
    let required = match action {
        "import-preview" => Some("data"),
        "import-apply" => Some("preview_id"),
        "import-undo" => None,
        _ => return Err(Failure(404, "unknown_route")),
    };
    if !map.contains_key("import_ticket")
        || required.is_some_and(|k| !map.contains_key(k))
        || map.keys().any(|k| {
            k != "import_ticket"
                && Some(k.as_str()) != required
                && !(k == "identity" && action == "import-apply")
        })
    {
        return Err(Failure(400, "invalid_request"));
    }
    let token = v["import_ticket"]
        .as_str()
        .filter(|s| {
            s.len() == 47
                && s.starts_with("ofi_")
                && s[4..]
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        })
        .ok_or(Failure(401, "import_login_required"))?;
    let hash = digest(token);
    let validated = if action == "import-preview" {
        let mut tx = db.begin().await?;
        authorized(&mut tx, &hash).await?;
        tx.commit().await?;
        let data = v["data"].take();
        Some(
            tokio::task::spawn_blocking(move || validate(&data))
                .await
                .map_err(|_| Failure(503, "import_service_unavailable"))??,
        )
    } else {
        None
    };
    // Waiters for a large import must not occupy the whole gameplay connection pool.
    // A ticket is checked again under the player lock after any identity namespace wait.
    let _write_permit = if action != "import-preview" {
        Some(WRITERS.try_acquire().map_err(|_| Failure(429, "rate_limited"))?)
    } else { None };
    let mut tx = db.begin().await?;
    if action != "import-preview" {
        let id = if action=="import-apply" { key(v.get("preview_id")).ok() } else { None };
        let mode = v.get("identity");
        let needs_identity:Option<bool> = sqlx::query_scalar(
            "SELECT $3::boolean OR $4::boolean OR EXISTS(SELECT FROM of_native_import_previews a
             WHERE a.uid=t.uid AND a.id=$2 AND a.plan->'identity' <> '{}'::jsonb)
             FROM of_native_tickets t WHERE t.digest=$1 AND t.kind='import' AND t.expires>now()")
            .bind(&hash).bind(id).bind(action=="import-undo").bind(mode.is_some_and(|v|v!=&json!({})))
            .fetch_optional(&mut *tx).await?;
        if needs_identity.ok_or(Failure(401,"import_login_required"))? {
            sqlx::query("SELECT pg_advisory_xact_lock(0,3951)").execute(&mut *tx).await?;
        }
    }
    let uid = authorized(&mut tx, &hash).await?;
    let (can_enter,label,epoch,has_alias) = import_state(&mut tx,uid).await?;
    let receipt: Option<(String, String, String, bool)> = sqlx::query_as(
        "SELECT id,counts::text,state,sealed FROM of_native_personal_receipts WHERE uid=$1",
    )
    .bind(uid)
    .fetch_optional(&mut *tx)
    .await?;
    let eligible = match &receipt {
        Some((_, _, state, sealed)) => state == "undone" && !sealed,
        None => can_enter,
    };
    let online = crate::network::online(uid as u32);
    let result = if let Some((mut plan, mut counts)) = validated {
        let ready = eligible && !online;
        let repair = !ready && has_alias
            && !online
            && receipt
                .as_ref()
                .is_some_and(|(_, _, s, sealed)| s == "applied" && *sealed)
            && plan["identity"]["uid"].as_i64() == Some(label)
            && (!plan["map_history"].is_null() || !plan["achievements_observed_at"].is_null());
        let id = format!("ofv_{:032x}", rand::random::<u128>());
        let mut warnings = vec![];
        let mut result = json!({"ok":true,"eligible":ready||repair,"preview_id":id});
        if repair {
            (plan, counts) = progress::repair(plan, counts, label)?;
            warnings.extend([
                "补录将合并成就和地图探索记录。此角色的其他游戏进度会继续沿用。".to_owned(),
                "原备份中的成就日期优先采用。其余已确认完成的成就记录首次确认日期。".to_owned(),
            ]);
            result["history_repair"] = true.into();
        } else {
            result["identity"] = identity::preview(&mut tx, uid, &plan["identity"]).await?;
            warnings.extend([
                "本服账号用于登录。可接续备份中的游戏 UID、角色名和已支持的个人进度。".to_owned(),
                "进入游戏前可撤销；进入后将保留当前进度并关闭撤销。".to_owned(),
            ]);
            if let Some(summary) = plan.get("resume_summary").and_then(Value::as_str) {
                warnings.push(summary.to_owned());
            }
            if let Some(total) = plan["pets"]["total"]
                .as_i64()
                .filter(|_| counts["缺少可用明细的宠物"].as_u64().unwrap_or(0) > 0)
            {
                warnings.push(format!(
                    "备份记录共 {total} 只宠物，有可恢复明细 {} 只。",
                    counts["可恢复宠物"]
                ));
            }
            if plan["gear"].as_array().is_some_and(|a| !a.is_empty()) {
                warnings.push(
                    "装备在本服分配新实例。能匹配的穿戴预设将恢复，随机词条由本服生成。".into(),
                );
            }
            if !ready {
                warnings.push("请选择尚未进入游戏的新账号。已有游戏进度的角色不能导入。".into());
            }
        }
        sqlx::query("DELETE FROM of_native_import_previews WHERE uid=$1")
            .bind(uid)
            .execute(&mut *tx)
            .await?;
        if ready || repair {
            sqlx::query("INSERT INTO of_native_import_previews VALUES($1,$2,$3::jsonb,$4::jsonb,now()+interval '10 minutes')").bind(uid).bind(&id).bind(plan.to_string()).bind(counts.to_string()).execute(&mut *tx).await?;
        }
        result["counts"] = counts;
        result["warnings"] = json!(warnings);
        result
    } else if action == "import-apply" {
        let id = key(v.get("preview_id"))?;
        let choice = identity::choices(v.get("identity"))?;
        if let Some((_, count, _, _)) = receipt
            .as_ref()
            .filter(|(k, _, state, _)| k == id && state == "applied")
        {
            return Ok((
                200,
                json!({"ok":true,"counts":obj(count.clone())?,"identity":identity::display(&mut tx,uid).await?}),
            ));
        }
        let saved:Option<(String,String)>=sqlx::query_as("SELECT plan::text,counts::text FROM of_native_import_previews WHERE uid=$1 AND id=$2 AND expires>now()").bind(uid).bind(id).fetch_optional(&mut *tx).await?;
        if let Some((plan, count)) = saved {
            let plan = obj(plan)?;
            let counts = obj(count)?;
            if let Some(target) = plan["history_repair_uid"].as_i64() {
                if target != label || !has_alias
                    || !receipt
                        .as_ref()
                        .is_some_and(|(_, _, s, seal)| s == "applied" && *seal)
                    || choice != json!({})
                {
                    return Err(Failure(409, "import_character_has_progress"));
                }
                if plan["history_repair_applied"] != true {
                    if online {
                        return Err(Failure(409, "import_player_online"));
                    }
                    progress::apply(&mut tx, uid, &plan, true).await?;
                    world::apply(&mut tx, uid, &plan, label as u32, true).await?;
                    sqlx::query("UPDATE of_native_import_previews SET plan=jsonb_build_object('history_repair_uid',$2::bigint,'history_repair_applied',true) WHERE uid=$1").bind(uid).bind(label).execute(&mut *tx).await?;
                }
                json!({"ok":true,"history_repair":true,"counts":counts,"identity":identity::display(&mut tx,uid).await?})
            } else {
                if online {
                    return Err(Failure(409, "import_player_online"));
                }
                if !eligible {
                    return Err(Failure(409, "import_character_has_progress"));
                }
                let ts = tables();
                sqlx::query("CREATE TEMP TABLE of_personal_before ON COMMIT DROP AS SELECT * FROM of_native_personal_snapshot($1,$2,$3)").bind(uid).bind(&ts).bind(FIELDS).execute(&mut *tx).await?;
                let identity = identity::apply(&mut tx, uid, &plan["identity"], &choice).await?;
                // A previously unplayed backup role was temporarily entered by the offline
                // projector. Its normal starter roster is valid unless the owner imports a
                // personal save before first entry. Journal both representations for undo.
                sqlx::query("DELETE FROM of_native_econ_owned o USING of_native_econ_characters c,of_native_players p WHERE o.uid=$1 AND c.uid=o.uid AND c.character_id=o.item AND p.uid=o.uid AND p.import_pristine").bind(uid).execute(&mut *tx).await?;
                sqlx::query("DELETE FROM of_native_econ_characters c USING of_native_players p WHERE c.uid=$1 AND p.uid=c.uid AND p.import_pristine").bind(uid).execute(&mut *tx).await?;
                progress::apply(&mut tx, uid, &plan, false).await?;
                assets::apply(&mut tx, uid, &plan).await?;
                world::apply(
                    &mut tx,
                    uid,
                    &plan,
                    identity["uid"].as_u64().ok_or_else(bad)? as u32,
                    false,
                )
                .await?;
                sqlx::query("DELETE FROM of_native_import_delta WHERE uid=$1")
                    .bind(uid)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("INSERT INTO of_native_import_delta SELECT $1,coalesce(b.entity,a.entity),coalesce(b.k,a.k),b.v,a.v FROM of_personal_before b FULL JOIN of_native_personal_snapshot($1,$2,$3) a USING(entity,k) WHERE b.v IS DISTINCT FROM a.v").bind(uid).bind(&ts).bind(FIELDS).execute(&mut *tx).await?;
                sqlx::query("INSERT INTO of_native_personal_receipts VALUES($1,$2,$3::jsonb,'applied',false) ON CONFLICT(uid) DO UPDATE SET id=excluded.id,counts=excluded.counts,state='applied',sealed=false").bind(uid).bind(id).bind(counts.to_string()).execute(&mut *tx).await?;
                fishing_recovery::prepare(&mut tx, CATALOG.get().ok_or_else(bad)?, uid, id).await
                    .map_err(|error| {eprintln!("fishing import history: {error}"); Failure(503,"database_unavailable")})?;
                sqlx::query("DELETE FROM of_native_import_previews WHERE uid=$1")
                    .bind(uid)
                    .execute(&mut *tx)
                    .await?;
                json!({"ok":true,"counts":counts,"identity":identity})
            }
        } else {
            return Err(if online {
                Failure(409, "import_player_online")
            } else {
                Failure(409, "import_preview_expired")
            });
        }
    } else {
        let Some((_, counts, state, sealed)) = receipt else {
            return Err(Failure(409, "no_import_to_undo"));
        };
        if state != "undone" {
            if online {
                return Err(Failure(409, "import_player_online"));
            }
            if sealed || epoch > 0 {
                return Err(Failure(409, "import_progress_changed"));
            }
            if !sqlx::query_scalar::<_, bool>("SELECT of_native_personal_undo($1,$2,$3)")
                .bind(uid)
                .bind(tables())
                .bind(FIELDS)
                .fetch_one(&mut *tx)
                .await?
            {
                return Err(Failure(409, "import_progress_changed"));
            }
            cold::undone(&mut tx, uid).await?;
            sqlx::query("UPDATE of_native_personal_receipts SET state='undone' WHERE uid=$1")
                .bind(uid)
                .execute(&mut *tx)
                .await?;
            for t in [
                "of_native_import_delta",
                "of_native_import_uid_holds",
                "of_native_import_name_holds",
                "of_native_import_previews",
            ] {
                sqlx::query(&format!("DELETE FROM {t} WHERE uid=$1"))
                    .bind(uid)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        json!({"ok":true,"counts":obj(counts)?,"identity":identity::display(&mut tx,uid).await?})
    };
    if action == "import-preview" {
        tx.commit().await?;
    } else {
        crate::identities::commit(db, tx)
            .await
            .map_err(|_| Failure(503, "import_service_unavailable"))?;
    }
    Ok((200, result))
}
