//! Stream fixed, typed operator records in the same all-or-nothing transaction as the players.
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::Value;
use sqlx::{Postgres, Transaction};
type Tx<'a> = Transaction<'a, Postgres>;
fn int(v: &Value) -> Result<i64> {
    v.as_i64().context("invalid operator snapshot number")
}
fn str_(v: &Value) -> Result<&str> {
    v.as_str().context("invalid operator snapshot text")
}
fn bit(v: &Value) -> Result<bool> {
    v.as_bool().context("invalid operator snapshot flag")
}
fn bytes(v: &Value) -> Result<Vec<u8>> {
    Ok(STANDARD.decode(str_(v)?)?)
}
pub(crate) async fn entry(tx: &mut Tx<'_>, kind: &str, r: &Value) -> Result<()> {
    match kind {
        "rules" => {
            let rules: super::rules::Rules = serde_json::from_value(r.clone())?;
            ensure!(super::rules::valid(&rules), "invalid source realm rules");
            sqlx::query("INSERT INTO of_native_rules VALUES(true,$1) ON CONFLICT(singleton) DO UPDATE SET settings=EXCLUDED.settings").bind(r.to_string()).execute(&mut **tx).await?;
            sqlx::query("INSERT INTO of_native_capacity VALUES(true,$1) ON CONFLICT(singleton) DO UPDATE SET lim=EXCLUDED.lim").bind(i32::try_from(rules.game_connections)?).execute(&mut **tx).await?;
        }
        "code" => {
            sqlx::query("INSERT INTO of_native_codes(code,kind,quota,expires_at,rewards,enabled,used) VALUES($1,$2,$3,$4,$5,$6,$7)")
            .bind(str_(&r[0])?).bind(str_(&r[1])?).bind(int(&r[2])?).bind(r[3].as_str()).bind(str_(&r[4])?).bind(bit(&r[5])?).bind(int(&r[6])?).execute(&mut **tx).await?;
        }
        "mail" => {
            sqlx::query("INSERT INTO of_native_mail_batches VALUES($1,$2::text::uuid,$3,$4,$5,$6)")
                .bind(int(&r[0])?)
                .bind(str_(&r[1])?)
                .bind(str_(&r[2])?)
                .bind(r[3].to_string())
                .bind(int(&r[4])?)
                .bind(int(&r[5])?)
                .execute(&mut **tx)
                .await?;
        }
        "delta" => {
            sqlx::query("INSERT INTO of_native_resource_deltas VALUES($1,$2)")
                .bind(str_(&r[0])?)
                .bind(bytes(&r[1])?)
                .execute(&mut **tx)
                .await?;
        }
        "resource" => {
            sqlx::query("INSERT INTO of_native_resource_plan VALUES(true,$1)")
                .bind(str_(r)?)
                .execute(&mut **tx)
                .await?;
        }
        "report" => {
            sqlx::query("INSERT INTO of_native_reports(id,reporter,target,category,channel,content,reason,photo,created,resolved) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
            .bind(int(&r[0])?).bind(int(&r[1])?).bind(int(&r[2])?).bind(i32::try_from(int(&r[3])?)?).bind(i32::try_from(int(&r[4])?)?)
            .bind(str_(&r[5])?).bind(str_(&r[6])?).bind(int(&r[7])?).bind(int(&r[8])?).bind(int(&r[9])?!=0).execute(&mut **tx).await?;
        }
        "notice" => {
            sqlx::query(
                "INSERT INTO of_native_notices OVERRIDING SYSTEM VALUE VALUES($1,$2,$3,$4,$5)",
            )
            .bind(int(&r[0])?)
            .bind(str_(&r[1])?)
            .bind(str_(&r[2])?)
            .bind(int(&r[3])?)
            .bind(int(&r[4])? != 0)
            .execute(&mut **tx)
            .await?;
        }
        "image" => {
            sqlx::query("INSERT INTO of_native_notice_images VALUES($1,$2,$3,$4,$5,$6)")
                .bind(int(&r[0])?)
                .bind(i16::try_from(int(&r[1])?)?)
                .bind(str_(&r[2])?)
                .bind(i32::try_from(int(&r[3])?)?)
                .bind(i32::try_from(int(&r[4])?)?)
                .bind(bytes(&r[5])?)
                .execute(&mut **tx)
                .await?;
        }
        "audit" => {
            sqlx::query("INSERT INTO of_native_management_audit(at,actor,operation,uid,outcome,detail) VALUES(to_timestamp($1::bigint),$2,$3,$4,$5,$6)").bind(int(&r[0])?).bind(str_(&r[2])?).bind(format!("gm.{}",str_(&r[3])?)).bind(int(&r[1])?).bind(str_(&r[4])?).bind(str_(&r[5])?).execute(&mut **tx).await?;
        }
        "release_chunk" => {
            sqlx::query("INSERT INTO of_native_release_chunks VALUES($1,$2,$3)")
                .bind(str_(&r[0])?)
                .bind(i32::try_from(int(&r[1])?)?)
                .bind(bytes(&r[2])?)
                .execute(&mut **tx)
                .await?;
        }
        "release" => {
            sqlx::query("INSERT INTO of_native_release VALUES(true,$1,$2,$3,$4,$5,$6,$7)")
                .bind(str_(&r[0])?)
                .bind(str_(&r[1])?)
                .bind(str_(&r[2])?)
                .bind(str_(&r[3])?)
                .bind(int(&r[4])?)
                .bind(int(&r[5])?)
                .bind(bit(&r[6])?)
                .execute(&mut **tx)
                .await?;
        }
        "photo" => {
            sqlx::query("INSERT INTO of_native_photos(code,owner,activity,cycle,posted,name,title,tag1,tag2,tag3,snapshot,fingerprint,likes,saves,downloads) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)")
                .bind(int(&r[0])?).bind(int(&r[1])?).bind(int(&r[2])?).bind(int(&r[3])?).bind(int(&r[4])?).bind(str_(&r[5])?).bind(str_(&r[6])?).bind(str_(&r[7])?).bind(str_(&r[8])?).bind(str_(&r[9])?).bind(bytes(&r[10])?).bind(bytes(&r[11])?).bind(int(&r[12])?).bind(int(&r[13])?).bind(int(&r[14])?).execute(&mut **tx).await?;
            sqlx::query("INSERT INTO of_native_photo_media VALUES($1,$2)")
                .bind(int(&r[0])?)
                .bind(bytes(&r[15])?)
                .execute(&mut **tx)
                .await?;
        }
        "photo_mark" => {
            sqlx::query("INSERT INTO of_native_photo_marks VALUES($1,$2,$3,$4)")
                .bind(int(&r[0])?)
                .bind(int(&r[1])?)
                .bind(bit(&r[2])?)
                .bind(bit(&r[3])?)
                .execute(&mut **tx)
                .await?;
        }
        _ => bail!("unknown operator snapshot record {kind}"),
    }
    Ok(())
}
pub(crate) async fn role(tx: &mut Tx<'_>, uid: i64, r: &Value) -> Result<()> {
    if let Some(q) = r["photo_quota"].as_array() {
        sqlx::query("INSERT INTO of_native_photo_quota VALUES($1,$2,$3,$4)")
            .bind(uid)
            .bind(i32::try_from(int(&q[0])?)?)
            .bind(str_(&q[1])?)
            .bind(i32::try_from(int(&q[2])?)?)
            .execute(&mut **tx)
            .await?;
    }
    for code in r["codes"].as_array().into_iter().flatten() {
        if matches!(str_(code)?,"OFALLITEMS"|"OFFULLSAVE"|"OFMAXROSTER"|"OFALLITEMS-PROMOTION"){
            sqlx::query("INSERT INTO of_native_permanent_codes VALUES($1,$2)").bind(uid).bind(str_(code)?).execute(&mut **tx).await?;
            continue;
        }
        sqlx::query(
            "INSERT INTO of_native_code_claim(uid,code) SELECT $1,code FROM of_native_codes WHERE code=$2",
        )
        .bind(uid)
        .bind(str_(code)?)
        .execute(&mut **tx)
        .await?;
    }
    for batch in r["recipients"].as_array().into_iter().flatten() {
        sqlx::query("INSERT INTO of_native_mail_recipients VALUES($1,$2)")
            .bind(uid)
            .bind(int(batch)?)
            .execute(&mut **tx)
            .await?;
    }
    if let Some(cursor) = r["cursor"].as_i64() {
        sqlx::query("INSERT INTO of_native_mail_cursor VALUES($1,$2)")
            .bind(uid)
            .bind(cursor)
            .execute(&mut **tx)
            .await?;
    }
    for node in r["blessings"].as_array().into_iter().flatten() {
        sqlx::query("INSERT INTO of_native_bless_nodes(uid,tree,cycle,node) VALUES($1,$2,$3,$4)")
            .bind(uid)
            .bind(int(&node[0])?)
            .bind(int(&node[1])?)
            .bind(int(&node[2])?)
            .execute(&mut **tx)
            .await?;
    }
    if r["gm"] == true {
        sqlx::query("INSERT INTO of_native_gm(uid) VALUES($1)")
            .bind(uid)
            .execute(&mut **tx)
            .await?;
    }
    for d in r["denials"].as_array().into_iter().flatten() {
        sqlx::query("INSERT INTO of_native_gm_denials VALUES($1,$2,$3,$4)")
            .bind(uid)
            .bind(int(&d[0])?)
            .bind(str_(&d[1])?)
            .bind(int(&d[2])?)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}
pub(crate) async fn finish(tx: &mut Tx<'_>) -> Result<()> {
    // ALTER ... RESTART rolls back together with the import (setval would not).
    for (table, column) in [
        ("of_native_mail_batches", "id"),
        ("of_native_reports", "id"),
        ("of_native_notices", "id"),
        ("of_native_photos", "code"),
    ] {
        let high: i64 =
            sqlx::query_scalar(&format!("SELECT coalesce(max({column}),0) FROM {table}"))
                .fetch_one(&mut **tx)
                .await?;
        if high > 0 {
            let next = high.checked_add(1).context("exhausted source sequence")?;
            sqlx::raw_sql(&format!(
                "ALTER TABLE {table} ALTER COLUMN {column} RESTART WITH {next}"
            ))
            .execute(&mut **tx)
            .await?;
        }
    }
    Ok(())
}
