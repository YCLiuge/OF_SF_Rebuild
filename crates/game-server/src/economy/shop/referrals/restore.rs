use super::*;
fn integer(v: &Value) -> Result<i64, sqlx::Error> {
    v.as_i64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|i| *i >= 0)
        .ok_or_else(|| invalid("invalid referral archive integer"))
}
fn key(v: &Value) -> Result<i64, sqlx::Error> {
    if let Some((id, round)) = v.as_str().and_then(|s| s.split_once('@')) {
        let n = id
            .parse::<u32>()
            .map_err(|_| invalid("invalid referral edition"))?;
        let r = round
            .parse::<u32>()
            .ok()
            .filter(|n| *n <= i32::MAX as u32)
            .ok_or_else(|| invalid("invalid referral rotation"))?;
        Ok((i64::from(r) << 32) | i64::from(n))
    } else {
        integer(v)
    }
}
pub(in crate::economy::shop) async fn import(
    tx: &mut Tx<'_>,
    uid: i64,
    source: &Value,
) -> Result<(), sqlx::Error> {
    let rows = |k: &str| source[k].as_array().into_iter().flatten();
    if let Some(p) = source.get("referral_presence").filter(|v| !v.is_null()) {
        sqlx::query("INSERT INTO of_native_referral_presence VALUES($1,$2,$3)")
            .bind(uid)
            .bind(integer(&p[0])?)
            .bind(integer(&p[1])?)
            .execute(&mut **tx)
            .await?;
    }
    for r in rows("referral_codes") {
        let code = r[1]
            .as_str()
            .filter(|s| s.len() == 10 && s.is_ascii())
            .ok_or_else(|| invalid("invalid archived invitation code"))?;
        sqlx::query("INSERT INTO of_native_referral_codes VALUES($1,$2,$3)")
            .bind(uid)
            .bind(key(&r[0])?)
            .bind(code)
            .execute(&mut **tx)
            .await?;
    }
    for r in rows("referral_links") {
        sqlx::query("INSERT INTO of_native_referral_links VALUES($1,$2,$3,$4)")
            .bind(uid)
            .bind(key(&r[0])?)
            .bind(integer(&r[1])?)
            .bind(integer(&r[2])?)
            .execute(&mut **tx)
            .await?;
    }
    for r in rows("referral_login_days") {
        let day = r[1]
            .as_str()
            .filter(|s| calendar::parse(s).is_some())
            .ok_or_else(|| invalid("invalid referral date"))?;
        sqlx::query("INSERT INTO of_native_referral_days VALUES($1,$2,$3)")
            .bind(uid)
            .bind(key(&r[0])?)
            .bind(day)
            .execute(&mut **tx)
            .await?;
    }
    for r in rows("referral_claims") {
        let system = r[0]
            .as_str()
            .ok_or_else(|| invalid("invalid archived referral receipt"))?;
        if system == "referral_bind" {
            sqlx::query("INSERT INTO of_native_referral_bound VALUES($1,$2)")
                .bind(uid)
                .bind(key(&r[1])?)
                .execute(&mut **tx)
                .await?;
        } else {
            let id = system
                .strip_prefix("referral_task_")
                .ok_or_else(|| invalid("unknown archived referral receipt"))?;
            sqlx::query("INSERT INTO of_native_referral_claims VALUES($1,$2,$3)")
                .bind(uid)
                .bind(key(&Value::String(id.into()))?)
                .bind(integer(&r[1])?)
                .execute(&mut **tx)
                .await?;
        }
    }
    Ok(())
}
