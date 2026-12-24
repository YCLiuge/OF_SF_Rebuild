use super::*;

pub(super) fn source(v: Option<&Value>) -> Result<Value> {
    let Some(v) = v else { return Ok(json!({})) };
    let m = v.as_object().ok_or_else(bad)?;
    if m.keys()
        .any(|k| !matches!(k.as_str(), "uid" | "public_label" | "nickname"))
        || (m.contains_key("uid") && m.contains_key("public_label"))
    {
        return Err(bad());
    }
    let mut out = json!({});
    if let Some(n) = m.get("public_label") {
        out["uid"] = number(n, u32::MAX as u64)?.into()
    }
    if let Some(n) = m.get("nickname") {
        if n.as_str().is_none_or(|s| s.chars().count() > 64) {
            return Err(bad());
        }
        out["nickname"] = n.clone()
    }
    Ok(out)
}
pub(super) fn choices(v: Option<&Value>) -> Result<Value> {
    let Some(v) = v else { return Ok(json!({})) };
    let e = || Failure(400, "invalid_import_identity");
    let m = v.as_object().ok_or_else(e)?;
    if m.keys()
        .any(|k| !matches!(k.as_str(), "uid_mode" | "nickname_mode" | "nickname"))
        || m.get("uid_mode")
            .is_some_and(|x| !matches!(x.as_str(), Some("original" | "new")))
        || m.get("nickname_mode")
            .is_some_and(|x| !matches!(x.as_str(), Some("original" | "custom" | "local")))
        || (v["nickname_mode"] == "custom") != m.contains_key("nickname")
    {
        return Err(e());
    }
    if v["nickname_mode"] == "custom" {
        super::super::name_key(v["nickname"].as_str().ok_or_else(e)?)?;
    }
    Ok(v.clone())
}
async fn uid_status(tx: &mut Tx<'_>, owner: i64, v: &Value) -> Result<&'static str> {
    let Some(label) = v.as_i64() else {
        return Ok("missing");
    };
    if !(1_000_001..4_294_967_295).contains(&label) {
        return Ok("invalid");
    }
    let taken:bool=sqlx::query_scalar("SELECT EXISTS(
        SELECT FROM of_native_players WHERE uid<>$1 AND (uid=$2 OR public_label=$2 OR wire_id=$2 OR source_local_uid=$2)
        UNION ALL SELECT FROM of_native_import_uid_holds WHERE uid<>$1 AND label=$2
        UNION ALL SELECT FROM of_native_recovered_labels r WHERE (r.label=$2 OR r.claimed_uid=$2)
            AND r.claimed_uid IS DISTINCT FROM $1
            AND NOT EXISTS(SELECT FROM of_native_players p WHERE p.uid=$1 AND coalesce(p.public_label,p.uid)=$2)
        )").bind(owner).bind(label).fetch_one(&mut **tx).await?;
    Ok(if taken { "taken" } else { "available" })
}
async fn name_status(tx: &mut Tx<'_>, owner: i64, v: &Value) -> Result<&'static str> {
    let Some(name) = v.as_str() else {
        return Ok("missing");
    };
    let Ok(key) = super::super::name_key(name) else {
        return Ok("invalid");
    };
    let taken:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_players WHERE uid<>$1 AND name_key=$2 UNION ALL SELECT FROM of_native_import_name_holds WHERE uid<>$1 AND name_key=$2)").bind(owner).bind(key).fetch_one(&mut **tx).await?;
    Ok(if taken { "taken" } else { "available" })
}
pub(super) async fn preview(tx: &mut Tx<'_>, uid: i64, src: &Value) -> Result<Value> {
    let n = name_status(tx, uid, &src["nickname"]).await?;
    Ok(
        json!({"uid":src["uid"],"uid_status":uid_status(tx,uid,&src["uid"]).await?,"nickname_status":n,
        "nickname":if matches!(n,"available"|"taken"){src["nickname"].as_str().unwrap_or("").trim()}else{""}}),
    )
}
pub(super) async fn display(tx: &mut Tx<'_>, uid: i64) -> Result<Value> {
    let (id, name): (i64, String) = sqlx::query_as(
        "SELECT coalesce(public_label,uid),name FROM of_native_players WHERE uid=$1",
    )
    .bind(uid)
    .fetch_one(&mut **tx)
    .await?;
    Ok(json!({"uid":id,"nickname":name}))
}
pub(super) async fn apply(tx: &mut Tx<'_>, uid: i64, src: &Value, choice: &Value) -> Result<Value> {
    let old = display(tx, uid).await?;
    let use_uid = choice["uid_mode"]
        .as_str()
        .map_or(!src["uid"].is_null(), |m| m == "original");
    if use_uid {
        if uid_status(tx, uid, &src["uid"]).await? != "available" {
            return Err(Failure(409, "import_uid_unavailable"));
        }
        let id = src["uid"].as_i64().ok_or_else(bad)?;
        let old_id = old["uid"].as_i64().ok_or_else(bad)?;
        if old_id != id && old_id != uid {
            sqlx::query("INSERT INTO of_native_import_uid_holds(label,uid) VALUES($1,$2)")
                .bind(old_id)
                .bind(uid)
                .execute(&mut **tx)
                .await?;
        }
        sqlx::query("UPDATE of_native_players SET public_label=nullif($2,uid),wire_id=CASE WHEN coalesce(source_local_uid,uid)<1000001 THEN nullif($2,uid) ELSE NULL END WHERE uid=$1").bind(uid).bind(id).execute(&mut **tx).await?;
    }
    let mode = choice["nickname_mode"]
        .as_str()
        .unwrap_or(if src["nickname"].is_null() {
            "local"
        } else {
            "original"
        });
    if mode != "local" {
        let n = if mode == "custom" {
            &choice["nickname"]
        } else {
            &src["nickname"]
        };
        if name_status(tx, uid, n).await? != "available" {
            return Err(Failure(409, "import_nickname_unavailable"));
        }
        let name = n.as_str().ok_or_else(bad)?.trim();
        let key = super::super::name_key(name)?;
        sqlx::query("INSERT INTO of_native_import_name_holds(name_key,uid) SELECT name_key,uid FROM of_native_players WHERE uid=$1 AND name_key<>$2").bind(uid).bind(&key).execute(&mut **tx).await?;
        sqlx::query("UPDATE of_native_players SET name=$2,name_key=$3 WHERE uid=$1")
            .bind(uid)
            .bind(name)
            .bind(key)
            .execute(&mut **tx)
            .await?;
    }
    display(tx, uid).await
}
