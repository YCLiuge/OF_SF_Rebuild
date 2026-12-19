use super::*;
use serde_json::Value;
pub(crate) async fn load(tx: &mut Tx<'_>, v: &Value) -> Result<()> {
    let n = |r: &Value, i: usize| r[i].as_i64().context("invalid team archive number");
    let rows = |k: &str| v[k].as_array().into_iter().flatten();
    let mut largest = 0;
    let mut joined = 0;
    for r in rows("teams") {
        let id = n(r, 0)?;
        largest = largest.max(id);
        sqlx::query(
            "INSERT INTO of_native_mp_teams(id,name,leader,mode,sub) VALUES($1,$2,$3,$4,$5)",
        )
        .bind(id)
        .bind(r[1].as_str().context("invalid team name")?)
        .bind(n(r, 2)?)
        .bind(n(r, 3)?)
        .bind(n(r, 4)?)
        .execute(&mut **tx)
        .await?;
    }
    for r in rows("members") {
        let j = n(r, 0)?;
        joined = joined.max(j);
        sqlx::query(
            "INSERT INTO of_native_mp_members(joined,player,team,avatar) VALUES($1,$2,$3,$4)",
        )
        .bind(j)
        .bind(n(r, 1)?)
        .bind(n(r, 2)?)
        .bind(n(r, 3)?)
        .execute(&mut **tx)
        .await?;
    }
    for r in rows("invites") {
        sqlx::query("INSERT INTO of_native_mp_invites VALUES($1,$2,$3,$4)")
            .bind(n(r, 0)?)
            .bind(n(r, 1)?)
            .bind(n(r, 2)?)
            .bind(n(r, 3)?)
            .execute(&mut **tx)
            .await?;
    }
    for r in rows("kicks") {
        sqlx::query("INSERT INTO of_native_mp_kicks VALUES($1,$2,$3)")
            .bind(n(r, 0)?)
            .bind(n(r, 1)?)
            .bind(n(r, 2)?)
            .execute(&mut **tx)
            .await?;
    }
    for (table, col, high) in [
        (
            "of_native_mp_teams",
            "id",
            largest.max(v["team_sequence"].as_i64().unwrap_or(0)),
        ),
        (
            "of_native_mp_members",
            "joined",
            joined.max(v["member_sequence"].as_i64().unwrap_or(0)),
        ),
    ] {
        if high > 0 {
            sqlx::query(&format!(
                "ALTER TABLE {table} ALTER COLUMN {col} RESTART WITH {}",
                high.checked_add(1).context("team identifiers exhausted")?
            ))
            .execute(&mut **tx)
            .await?;
        }
    }
    Ok(())
}
