use super::Fault;
use crate::network;
use serde_json::{json, Value};
use sqlx::{PgPool, Postgres, Row, Transaction};
use unicode_normalization::UnicodeNormalization;


pub(super) fn text<'a>(v: &'a Value, k: &str, max: usize) -> Result<&'a str, Fault> {
    v[k].as_str()
        .filter(|s| !s.is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control))
        .ok_or(Fault::bad())
}
pub(super) fn only(v: &Value, names: &[&str]) -> Result<(), Fault> {
    if v.as_object()
        .is_some_and(|o| o.keys().all(|k| names.contains(&k.as_str())))
    {
        Ok(())
    } else {
        Err(Fault::bad())
    }
}
pub(super) async fn audit(
    tx: &mut Transaction<'_, Postgres>,
    actor: &str,
    op: &str,
    uid: Option<i64>,
    outcome: &str,
    detail: &str,
) -> Result<(), Fault> {
    sqlx::query("INSERT INTO of_native_management_audit(actor,operation,uid,outcome,detail) VALUES($1,$2,$3,$4,$5)")
        .bind(actor).bind(op).bind(uid.map(|key|i64::from(crate::identities::public(key as u32)))).bind(outcome).bind(detail).execute(&mut **tx).await?;
    Ok(())
}
fn limit(data: &Value, default: i64) -> Result<i64, Fault> {
    let n = data
        .get("limit")
        .map_or(Some(default), Value::as_i64)
        .ok_or(Fault::bad())?;
    (1..=200).contains(&n).then_some(n).ok_or(Fault::bad())
}
async fn history(db: &PgPool, n: i64, gm_only: bool) -> Result<Vec<Value>, Fault> {
    let rows=sqlx::query("SELECT seq,extract(epoch FROM at)::bigint AS time,actor,operation,uid,outcome,detail FROM of_native_management_audit
        WHERE NOT $2 OR operation LIKE 'gm.%' ORDER BY seq DESC LIMIT $1").bind(n).bind(gm_only).fetch_all(db).await?;
    Ok(rows.iter().map(|r| {
        let seq:i64=r.get("seq");
        let uid:Option<i64>=r.get("uid");
        json!({"seq":seq,"seq_text":seq.to_string(),"time":r.get::<i64,_>("time"),
            "uid":uid,"uid_text":uid.map(|id|id.to_string()),"source":r.get::<String,_>("actor"),"command":r.get::<String,_>("operation"),
            "outcome":r.get::<String,_>("outcome"),"detail":r.get::<String,_>("detail")})
    }).collect())
}
pub(super) async fn read(db: &PgPool, op: &str, data: &Value) -> Result<Value, Fault> {
    match op {
        "rules.get" => {
            only(data, &[])?;
            super::rules::read(db).await
        }
        "accounts.detail" => {
            only(data, &["account_ref"])?;
            super::directory::detail(db, text(data, "account_ref", 64)?).await
        }
        "maintenance.list" => {
            only(data, &["before", "limit"])?;
            let before = data
                .get("before")
                .map_or(Some(i64::MAX), Value::as_i64)
                .filter(|n| *n > 0)
                .ok_or(Fault::bad())?;
            let n = limit(data, 30)?;
            if n > 100 {
                return Err(Fault::bad());
            }
            Ok(super::notices::feed(db, before, n).await?)
        }
        "accounts.find" => {
            only(data, &["field", "value"])?;
            let field = text(data, "field", 16)?;
            let input = text(data, "value", 128)?;
            let normalized: String = input.nfkc().collect();
            let mut query = super::directory::summary_query("");
            match field {
                "username" => query.push(" WHERE lower(p.username)=lower(").push_bind(normalized).push(")"),
                "nickname" => query.push(" WHERE p.name_key=").push_bind(crate::accounts::folded_name(&normalized)),
                "uid" => {
                    let uid = normalized.parse::<u32>().ok().filter(|n| *n > 0).ok_or(Fault::bad())?;
                    query.push(" WHERE coalesce(p.public_label,p.uid)=").push_bind(i64::from(uid))
                }
                _ => return Err(Fault::bad()),
            };
            let row = query.build().fetch_optional(db).await?;
            let results: Vec<_> = row.iter().map(|row| {
                let uid = row.get::<i64,_>("native_uid");
                super::directory::summary(row, network::online(uid as u32))
            }).collect();
            Ok(json!({"accounts":results}))
        }
        "gm.list" => {
            only(data, &["limit"])?;
            let n = limit(data, 40)?;
            let rows=sqlx::query("SELECT coalesce(p.public_label,p.uid) AS uid,p.username,p.name FROM of_native_gm g JOIN of_native_players p USING(uid)
                ORDER BY granted,p.uid LIMIT $1").bind(n).fetch_all(db).await?;
            let admins: Vec<_> = rows
                .iter()
                .map(|r| {
                    json!({"uid":r.get::<i64,_>("uid"),"account":r.get::<String,_>("username"),
                "nickname":r.get::<String,_>("name")})
                })
                .collect();
            let log = history(db, n, true).await?;
            let counts=sqlx::query("SELECT uid,utc_day,source,attempts FROM of_native_gm_denials ORDER BY utc_day DESC,uid,source LIMIT $1").bind(n).fetch_all(db).await?;
            let denied:Vec<_>=counts.iter().map(|r|json!({"uid":crate::identities::public(r.get::<i64,_>("uid") as u32),"utc_day":r.get::<i64,_>("utc_day"),"source":r.get::<String,_>("source"),"attempts":r.get::<i64,_>("attempts")})).collect();
            Ok(json!({"administrators":admins,"records":log,"denied":denied}))
        }
        "audit.list" => {
            only(data, &["limit"])?;
            Ok(json!({"records":history(db,limit(data,50)?,false).await?}))
        }
        "accounts.bans" => {
            only(data, &["limit"])?;
            let rows=sqlx::query("SELECT coalesce(p.public_label,p.uid) AS uid,p.slot,p.username,b.reason,extract(epoch FROM b.expires)::bigint AS expiry
                FROM of_native_bans b JOIN of_native_players p USING(uid) WHERE expires IS NULL OR expires>now()
                ORDER BY b.created DESC,p.uid LIMIT $1").bind(limit(data,40)?).fetch_all(db).await?;
            Ok(
                json!({"bans":rows.iter().map(|r|json!({"uid":r.get::<i64,_>("uid"),"account_ref":r.get::<String,_>("slot"),
                "username":r.get::<String,_>("username"),"reason":r.get::<String,_>("reason"),"expires_at":r.get::<Option<i64>,_>("expiry")})).collect::<Vec<_>>() }),
            )
        }
        "maintenance.get" => {
            only(data, &[])?;
            let r: (bool, String, i64) = sqlx::query_as(
                "SELECT enabled,reason,revision FROM of_native_maintenance WHERE singleton",
            )
            .fetch_one(db)
            .await?;
            Ok(json!({"enabled":r.0,"reason":r.1,"revision":r.2}))
        }
        _ => Err(Fault::unknown()),
    }
}

pub(super) async fn write(db: &PgPool, actor: &str, op: &str, v: &Value) -> Result<Value, Fault> {
    if op == "realm.stop" {
        only(v, &[])?;
        let mut tx = db.begin().await?;
        audit(&mut tx, actor, op, None, "requested", "").await?;
        tx.commit().await?;
        return Ok(json!({"requested":true}));
    }
    let mut tx = db.begin().await?;
    if op == "maintenance.set" {
        only(v, &["enabled", "reason", "revision"])?;
        let enabled = v["enabled"].as_bool().ok_or(Fault::bad())?;
        let reason = if v.get("reason").is_some() {
            text(v, "reason", 300)?
        } else {
            ""
        };
        let revision = v
            .get("revision")
            .map(|v| v.as_i64().ok_or(Fault::bad()))
            .transpose()?;
        sqlx::query("SELECT pg_advisory_xact_lock(6177445111)")
            .execute(&mut *tx)
            .await?;
        let current: i64 = sqlx::query_scalar(
            "UPDATE of_native_maintenance SET enabled=$1,reason=$2,revision=revision+1
            WHERE singleton AND ($3::bigint IS NULL OR revision=$3) RETURNING revision",
        )
        .bind(enabled)
        .bind(reason)
        .bind(revision)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Fault(409, "revision_conflict"))?;
        audit(
            &mut tx,
            actor,
            op,
            None,
            if enabled { "enabled" } else { "disabled" },
            reason,
        )
        .await?;
        tx.commit().await?;
        return Ok(json!({"enabled":enabled,"reason":reason,"revision":current}));
    }
    let row=if matches!(op,"gm.grant"|"gm.revoke"){
        only(v,&["username","uid"])?;
        match (v.get("username"),v.get("uid")){
            (Some(_),None)=>sqlx::query("SELECT uid,epoch,slot,username FROM of_native_players WHERE lower(username)=lower($1) FOR UPDATE")
                .bind(text(v,"username",40)?).fetch_optional(&mut *tx).await?,
            (None,Some(i))=>sqlx::query("SELECT uid,epoch,slot,username FROM of_native_players WHERE coalesce(public_label,uid)=$1 FOR UPDATE")
                .bind(i.as_i64().filter(|n|(1..=4294967294).contains(n)).ok_or(Fault::bad())?).fetch_optional(&mut *tx).await?,
            _=>return Err(Fault::bad())
        }
    }else{
        only(v,if op=="accounts.ban"{&["account_ref","reason","expires_at"]}else{&["account_ref"]})?;
        sqlx::query("SELECT uid,epoch,slot,username FROM of_native_players WHERE slot=$1 FOR UPDATE")
            .bind(text(v,"account_ref",64)?).fetch_optional(&mut *tx).await?
    }.ok_or(Fault(404,"not_found"))?;
    let uid: i64 = row.get("uid");
    let epoch: i64 = row.get("epoch");
    let user: String = row.get("username");
    let slot: String = row.get("slot");
    let public_uid=crate::identities::public(uid as u32);
    let mut result = json!({"username":user,"account_ref":slot,"uid":public_uid});
    let effect = match op {
        "accounts.kick" | "accounts.ban" => {
            let reason = if op == "accounts.ban" {
                let reason = text(v, "reason", 300)?;
                let expiry = v
                    .get("expires_at")
                    .map(|x| x.as_i64().ok_or(Fault::bad()))
                    .transpose()?;
                let wrote=sqlx::query("INSERT INTO of_native_bans(uid,reason,expires) SELECT $1,$2,to_timestamp($3::double precision)
                    WHERE $3::double precision IS NULL OR (to_timestamp($3::double precision)>now() AND $3::double precision<=253402300799)
                    ON CONFLICT(uid) DO UPDATE SET reason=excluded.reason,expires=excluded.expires,created=now()")
                    .bind(uid).bind(reason).bind(expiry.map(|n|n as f64)).execute(&mut *tx).await?.rows_affected();
                if wrote == 0 {
                    return Err(Fault::bad());
                }
                result["banned"] = json!(true);
                reason
            } else {
                ""
            };
            sqlx::query("UPDATE of_native_players SET reservation_epoch=greatest(epoch,reservation_epoch)+1 WHERE uid=$1")
                .bind(uid).execute(&mut *tx).await?;
            sqlx::query("DELETE FROM of_native_tickets WHERE uid=$1")
                .bind(uid)
                .execute(&mut *tx)
                .await?;
            audit(&mut tx, actor, op, Some(uid), "revoked", reason).await?;
            true
        }
        "accounts.unban" => {
            let changed = sqlx::query("DELETE FROM of_native_bans WHERE uid=$1")
                .bind(uid)
                .execute(&mut *tx)
                .await?
                .rows_affected()
                > 0;
            result["banned"] = json!(false);
            result["changed"] = json!(changed);
            audit(
                &mut tx,
                actor,
                op,
                Some(uid),
                if changed { "changed" } else { "unchanged" },
                "",
            )
            .await?;
            false
        }
        "gm.grant" | "gm.revoke" => {
            let grant = op == "gm.grant";
            let q = if grant {
                "INSERT INTO of_native_gm(uid) VALUES($1) ON CONFLICT DO NOTHING"
            } else {
                "DELETE FROM of_native_gm WHERE uid=$1"
            };
            let changed = sqlx::query(q)
                .bind(uid)
                .execute(&mut *tx)
                .await?
                .rows_affected()
                > 0;
            result = json!({"account":user,"uid":public_uid,"changed":changed,"granted":grant});
            audit(
                &mut tx,
                actor,
                op,
                Some(uid),
                if changed { "changed" } else { "unchanged" },
                "",
            )
            .await?;
            false
        }
        _ => return Err(Fault::unknown()),
    };
    tx.commit().await?;
    if effect {
        result["kicked"] = json!(network::kick_through(uid as u32, epoch));
    }
    Ok(result)
}

pub(super) async fn reset(db: &PgPool, actor: &str, v: &Value) -> Result<Value, Fault> {
    use std::sync::{Arc, LazyLock};
    use tokio::sync::Semaphore;
    static WORKERS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(2)));
    only(
        v,
        &[
            "username",
            "account_ref",
            "password_version",
            "new_password",
        ],
    )?;
    let account = text(v, "account_ref", 64)?;
    let user: String = text(v, "username", 40)?.nfkc().collect();
    let version = v["password_version"]
        .as_i64()
        .filter(|n| *n >= 0)
        .ok_or(Fault::bad())?;
    let password = v["new_password"].as_str().ok_or(Fault::bad())?.to_owned();
    let salt = rand::random::<[u8; 16]>().to_vec();
    let verifier = super::identity::hash(password, salt.clone(), &WORKERS).await?;
    let mut tx = db.begin().await?;
    let uid:i64=sqlx::query_scalar("UPDATE of_native_players SET salt=$1,verifier=$2,password_version=password_version+1,
        reservation_epoch=greatest(reservation_epoch,epoch)+1 WHERE slot=$3 AND lower(username)=lower($4) AND password_version=$5 RETURNING uid")
        .bind(salt).bind(verifier).bind(account).bind(user).bind(version).fetch_optional(&mut *tx).await?.ok_or(Fault(409,"config_changed"))?;
    sqlx::query("DELETE FROM of_native_tickets WHERE uid=$1")
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    audit(&mut tx, actor, "accounts.reset", Some(uid), "changed", "").await?;
    tx.commit().await?;
    Ok(json!({"changed":true,"reauthenticate":true}))
}
