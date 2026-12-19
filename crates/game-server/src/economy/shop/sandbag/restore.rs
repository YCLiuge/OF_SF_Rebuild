use super::*;
fn rows<'a>(v: &'a Value, key: &str) -> Result<&'a [Value], sqlx::Error> {
    match v.get(key) {
        None => Ok(&[]),
        Some(x) => x
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(|| invalid("invalid sandbag archive")),
    }
}
fn int(v: &Value) -> Result<i64, sqlx::Error> {
    v.as_i64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|n| *n >= 0)
        .ok_or_else(|| invalid("invalid sandbag archive integer"))
}
fn event(v: &Value) -> Result<i64, sqlx::Error> {
    if let Some((aid, cycle)) = v.as_str().and_then(|s| s.split_once('@')) {
        let id = aid
            .parse::<u32>()
            .map_err(|_| invalid("invalid sandbag activity ID"))?;
        let round = cycle
            .parse::<u32>()
            .ok()
            .filter(|v| *v <= i32::MAX as u32)
            .ok_or_else(|| invalid("invalid sandbag rotation"))?;
        Ok((i64::from(round) << 32) | i64::from(id))
    } else {
        int(v)
    }
}
pub(in crate::economy::shop) async fn import_totals(
    tx: &mut Tx<'_>,
    header: &Value,
) -> Result<(), sqlx::Error> {
    for r in rows(header, "sandbag_totals")? {
        let scope = event(&r[0])?;
        let hits = int(&r[1])?;
        let inserted=sqlx::query("INSERT INTO of_native_sandbag_totals VALUES($1,-1,$2) ON CONFLICT(event,stripe) DO NOTHING").bind(scope).bind(hits).execute(&mut **tx).await?;
        if inserted.rows_affected() == 0 {
            let total: i64 = sqlx::query_scalar(
                "SELECT hits FROM of_native_sandbag_totals WHERE event=$1 AND stripe=-1",
            )
            .bind(scope)
            .fetch_one(&mut **tx)
            .await?;
            if total != hits {
                return Err(invalid("conflicting imported realm sandbag meter"));
            }
        }
    }
    Ok(())
}
pub(in crate::economy::shop) async fn import(
    tx: &mut Tx<'_>,
    uid: i64,
    seed: &Value,
) -> Result<(), sqlx::Error> {
    for r in rows(seed, "sandbag_days")? {
        sqlx::query("INSERT INTO of_native_sandbag_days VALUES($1,$2,$3,$4)")
            .bind(uid)
            .bind(event(&r[0])?)
            .bind(int(&r[1])?)
            .bind(int(&r[2])?)
            .execute(&mut **tx)
            .await?;
    }
    let boxes = rows(seed, "sandbag_boxes")?;
    if !boxes.is_empty() {
        let mut keys = vec![];
        let mut columns: [Vec<i64>; 7] = Default::default();
        let mut flags = vec![];
        let mut wires = vec![];
        for r in boxes {
            let key = event(&r[0])?;
            keys.push(key);
            wires.push(key & i64::from(u32::MAX));
            for (i, c) in columns.iter_mut().enumerate() {
                c.push(int(&r[i + 1])?)
            }
            flags.push(
                r[8].as_bool()
                    .map_or_else(|| int(&r[8]).map(|n| n != 0), Ok)?,
            );
        }
        let [seq, days, slot, pool, item, qty, created] = columns;
        sqlx::query("INSERT INTO of_native_sandbag_boxes SELECT $1,* FROM unnest($2::bigint[],$3::bigint[],$4::bigint[],$5::bigint[],$6::bigint[],$7::bigint[],$8::bigint[],$9::bigint[],$10::bigint[],$11::boolean[])").bind(uid).bind(keys).bind(wires).bind(seq).bind(days).bind(slot).bind(pool).bind(item).bind(qty).bind(created).bind(flags).execute(&mut **tx).await?;
    }
    for claim in rows(seed, "sandbag_claims")? {
        let (scope, tier) = claim
            .as_str()
            .and_then(|s| s.split_once(':'))
            .ok_or_else(|| invalid("invalid sandbag milestone receipt"))?;
        sqlx::query("INSERT INTO of_native_sandbag_milestones VALUES($1,$2,$3)")
            .bind(uid)
            .bind(event(&Value::String(scope.into()))?)
            .bind(int(&Value::String(tier.into()))?)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}
