use super::*;
pub(crate) async fn panel(
    tx: &mut Tx<'_>,
    uid: i64,
    input: &pb::WishListByFriendIdRsp,
    week: &str,
) -> Result<(), sqlx::Error> {
    for w in &input.wish_list {
        sqlx::query(
            "INSERT INTO of_native_wishes VALUES($1,$2,$3,$4,$5,true) ON CONFLICT DO NOTHING",
        )
        .bind(uid)
        .bind(i64::from(w.shop_id))
        .bind(i64::from(w.grid_id))
        .bind(i64::from(w.pool_id))
        .bind(w.create_time)
        .execute(&mut **tx)
        .await?;
    }
    if !week.is_empty() {
        sqlx::query("INSERT INTO of_native_wish_weeks VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
            .bind(uid)
            .bind(week)
            .bind(i64::from(input.week_send_count))
            .execute(&mut **tx)
            .await?;
    }
    sqlx::query("UPDATE of_native_panel_state SET wish_upgraded=true WHERE uid=$1")
        .bind(uid)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
pub(crate) async fn backfill(tx: &mut Tx<'_>) -> Result<(), sqlx::Error> {
    loop {
        let rows:Vec<(i64,Vec<u8>,String,i64)>=sqlx::query_as("SELECT uid,wishes,wish_week,week_sent FROM of_native_panel_state WHERE NOT wish_upgraded ORDER BY uid LIMIT 128").fetch_all(&mut **tx).await?;
        if rows.is_empty() {
            return Ok(());
        }
        for (uid, raw, week, count) in rows {
            let mut data = decode::<pb::WishListByFriendIdRsp>(&raw)?;
            data.week_send_count = count as u32;
            panel(tx, uid, &data, &week).await?;
        }
    }
}
pub(crate) async fn history(tx: &mut Tx<'_>, uid: i64, v: &Value) -> Result<(), sqlx::Error> {
    for r in v["social_wishes"].as_array().into_iter().flatten() {
        let (shop, grid, pool, created, live): (i64, i64, i64, i64, bool) =
            serde_json::from_value(r.clone()).map_err(|_| invalid("invalid wish history"))?;
        sqlx::query("INSERT INTO of_native_wishes VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(uid,shop,grid) DO UPDATE SET created=excluded.created,pool=excluded.pool,live=excluded.live").bind(uid).bind(shop).bind(grid).bind(pool).bind(created).bind(live).execute(&mut **tx).await?;
    }
    for r in v["friend_since"].as_array().into_iter().flatten() {
        let (other, stamp): (i64, i64) =
            serde_json::from_value(r.clone()).map_err(|_| invalid("invalid friendship start"))?;
        sqlx::query("INSERT INTO of_native_friend_since VALUES(least($1::bigint,$2::bigint),greatest($1::bigint,$2::bigint),$3)")
            .bind(uid)
            .bind(other)
            .bind(stamp)
            .execute(&mut **tx)
            .await?;
    }
    for r in v["wish_orders"].as_array().into_iter().flatten() {
        let number = |i: usize| {
            r[i].as_i64()
                .ok_or_else(|| invalid("invalid archived gift order"))
        };
        sqlx::query("INSERT INTO of_native_wish_orders(giver,recipient,shop,grid,pool,created,item,units,extra,extra_units,replacement,price,unique_goods,closing,sent,count_at_send,mail) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17)")
            .bind(number(0)?).bind(uid).bind(number(1)?).bind(number(2)?).bind(number(3)?).bind(number(4)?).bind(number(5)?).bind(number(6)?).bind(number(7)?).bind(number(8)?).bind(number(9)?).bind(number(10)?).bind(number(11)?!=0).bind(r[12].as_str().ok_or_else(||invalid("invalid gift deadline"))?).bind(number(13)?).bind(number(14)?).bind(number(15)?).execute(&mut **tx).await?;
    }
    Ok(())
}
