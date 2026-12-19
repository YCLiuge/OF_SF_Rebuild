use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::Value;
fn number(v: &Value) -> Result<i64> {
    v.as_i64().context("invalid home number")
}
fn raw(v: &Value) -> Result<Vec<u8>> {
    Ok(STANDARD.decode(v.as_str().context("invalid home blob")?)?)
}
fn list<'a>(v: &'a Value, key: &str) -> Result<&'a Vec<Value>> {
    v[key]
        .as_array()
        .with_context(|| format!("invalid home {key}"))
}
pub async fn import(tx: &mut Tx<'_>, uid: i64, v: &Value) -> Result<()> {
    if v.is_null() {
        return Ok(());
    }
    for score in v["arcade_score"].as_array().into_iter().flatten() {
        sqlx::query("INSERT INTO of_native_arcade_score VALUES($1,$2,$3)")
            .bind(uid)
            .bind(score[0].as_str().context("arcade score period")?)
            .bind(number(&score[1])?)
            .execute(&mut **tx)
            .await?;
    }
    for entry in v["gomoku"].as_array().into_iter().flatten() {
        let hash = raw(&entry[0])?;
        let receipt = raw(&entry[1])?;
        anyhow::ensure!(hash.len() == 32, "Gomoku digest");
        pb::GomokuSinglePlayerRewardRsp::decode(receipt.as_slice())?;
        sqlx::query("INSERT INTO of_native_gomoku_solo VALUES($1,$2,$3)")
            .bind(uid)
            .bind(hash)
            .bind(receipt)
            .execute(&mut **tx)
            .await?;
    }
    let basic = &v["basic"];
    sqlx::query("INSERT INTO of_native_homes VALUES($1,$2,$3,$4,$5,$6)")
        .bind(uid)
        .bind(number(&basic[0])? != 0)
        .bind(number(&basic[1])?)
        .bind(number(&basic[2])?)
        .bind(i32::try_from(number(&v["bonus_points"])?)?)
        .bind(i32::try_from(number(&v["bonus_likes"])?)?)
        .execute(&mut **tx)
        .await?;
    for d in list(v, "decor")? {
        let b = raw(d)?;
        let x = pb::RoomDecorData::decode(b.as_slice())?;
        anyhow::ensure!(x.item_id == x.decor_id && x.pos_id > 0, "invalid anchor");
        sqlx::query("INSERT INTO of_native_home_decor VALUES($1,$2,$3)")
            .bind(uid)
            .bind(i32::try_from(x.pos_id)?)
            .bind(b)
            .execute(&mut **tx)
            .await?;
    }
    for x in list(v, "furniture")? {
        let b = raw(&x[4])?;
        let d = pb::FurnitureDetailsInfo::decode(b.as_slice())?;
        anyhow::ensure!(
            d.furniture_id == number(&x[1])?
                && i64::from(d.furniture_item_id) == number(&x[2])?
                && number(&x[0])? > 99999,
            "invalid private layout"
        );
        sqlx::query("INSERT INTO of_native_home_furniture VALUES($1,$2,$3,$4,$5,$6)")
            .bind(number(&x[0])?)
            .bind(d.furniture_id)
            .bind(uid)
            .bind(i64::from(d.furniture_item_id))
            .bind(i32::try_from(number(&x[3])?)?)
            .bind(b)
            .execute(&mut **tx)
            .await?;
    }
    for x in list(v, "residents")? {
        let b = raw(&x[3])?;
        let a = pb::ScenePlacedCharacter::decode(b.as_slice())?;
        anyhow::ensure!(
            number(&x[0])? == i64::from(a.character_id),
            "unmatched home resident"
        );
        sqlx::query("INSERT INTO of_native_home_residents VALUES($1,$2,$3,$4,$5)")
            .bind(uid)
            .bind(number(&x[0])?)
            .bind(number(&x[1])?)
            .bind(i32::try_from(number(&x[2])?)?)
            .bind(b)
            .execute(&mut **tx)
            .await?;
    }
    for x in list(v, "schemes")? {
        let b = if x[2].is_null() {
            None
        } else {
            let b = raw(&x[2])?;
            pb::GardenFurnitureBatchUpdateNotice::decode(b.as_slice())?;
            Some(b)
        };
        sqlx::query("INSERT INTO of_native_home_schemes VALUES($1,$2,$3,$4)")
            .bind(uid)
            .bind(i32::try_from(number(&x[0])?)?)
            .bind(x[1].as_str().unwrap_or(""))
            .bind(b)
            .execute(&mut **tx)
            .await?;
    }
    for x in list(v, "visitors")? {
        sqlx::query("INSERT INTO of_native_home_visitors VALUES($1,$2,$3)")
            .bind(uid)
            .bind(number(&x[0])?)
            .bind(number(&x[1])?)
            .execute(&mut **tx)
            .await?;
    }
    for x in list(v, "daily")? {
        sqlx::query("INSERT INTO of_native_home_days VALUES($1,$2::text::date,$3)")
            .bind(uid)
            .bind(x[0].as_str().context("invalid home day")?)
            .bind(i32::try_from(number(&x[1])?)?)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}
