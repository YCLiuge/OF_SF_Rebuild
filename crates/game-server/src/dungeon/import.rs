use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::Value;
pub(crate) async fn exploration(tx: &mut Tx<'_>, uid: i64, pet: u32, v: &Value) -> Result<()> {
    super::boss::import(tx,uid,v).await?;
    super::part_time::import(tx,uid,v).await?;
    for row in v["visit_kills"].as_array().into_iter().flatten(){
        let(did,index,unit,visit):(i64,i64,i64,i64)=serde_json::from_value(row.clone())?;
        sqlx::query("INSERT INTO of_native_dungeon_visit_kills VALUES($1,$2,$3,$4,$5)").bind(uid).bind(did).bind(index).bind(unit).bind(visit).execute(&mut **tx).await?;
    }
    for r in v["encounter_gifts"].as_array().into_iter().flatten(){
        let(scene,point,cycle,template):(i64,i64,i64,i64)=serde_json::from_value(r.clone())?;
        sqlx::query("INSERT INTO of_native_encounter_gifts VALUES($1,$2,$3,$4,$5)").bind(uid).bind(scene).bind(point).bind(cycle).bind(template).execute(&mut **tx).await?;
    }
    for r in v["gift_channels"].as_array().into_iter().flatten(){
        let(idx,channel,expires):(i64,i64,i64)=serde_json::from_value(r.clone())?;
        sqlx::query("INSERT INTO of_native_encounter_chest_channels VALUES($1,$2,$3,$4)").bind(uid).bind(idx).bind(channel).bind(expires).execute(&mut **tx).await?;
    }
    for r in v["action_challenge"].as_array().into_iter().flatten(){
        let(code,expires,attempts):(i32,i64,i32)=serde_json::from_value(r.clone())?;
        sqlx::query("INSERT INTO of_native_action_challenge VALUES($1,$2,$3,$4)").bind(uid).bind(code).bind(expires).bind(attempts).execute(&mut **tx).await?;
    }
    for row in v["abyss_teams"].as_array().into_iter().flatten() {
        let(did,mode,slot,raw):(i64,i32,i32,String)=serde_json::from_value(row.clone())?;let b=STANDARD.decode(raw)?;pb::Team::decode(b.as_slice())?;
        sqlx::query("INSERT INTO of_native_abyss_teams VALUES($1,$2,$3,$4,$5)").bind(uid).bind(did).bind(mode).bind(slot).bind(b).execute(&mut **tx).await?;
    }
    for row in v["clock"].as_array().into_iter().flatten() {
        let(did,visit,mode,start,half,elapsed):(i64,i64,i32,i64,Option<i64>,Option<i64>)=serde_json::from_value(row.clone())?;
        sqlx::query("INSERT INTO of_native_dungeon_clock VALUES($1,$2,$3,$4,$5,$6,$7)").bind(uid).bind(did).bind(visit).bind(mode).bind(start).bind(half).bind(elapsed).execute(&mut **tx).await?;
    }
    for row in v["scores"].as_array().into_iter().flatten() {
        let(sid,mode,did,ms,stars,first,second):(i64,i32,i64,i64,i32,String,Option<String>)=serde_json::from_value(row.clone())?;
        let a=STANDARD.decode(first)?;let b=second.map(|v|STANDARD.decode(v)).transpose()?;pb::Team::decode(a.as_slice())?;if let Some(v)=&b{pb::Team::decode(v.as_slice())?;}
        sqlx::query("INSERT INTO of_native_abyss_scores VALUES($1,$2,$3,$4,$5,$6,$7,$8)").bind(uid).bind(sid).bind(mode).bind(did).bind(ms).bind(stars).bind(a).bind(b).execute(&mut **tx).await?;
    }
    for row in v["abyss_claims"].as_array().into_iter().flatten(){let(sid,goal):(i64,i64)=serde_json::from_value(row.clone())?;sqlx::query("INSERT INTO of_native_abyss_claims VALUES($1,$2,$3)").bind(uid).bind(sid).bind(goal).execute(&mut **tx).await?;}
    for row in v["downed"].as_array().into_iter().flatten() {
        let(scope,visit,actor):(i64,i64,i64)=serde_json::from_value(row.clone())?;
        anyhow::ensure!(scope>=0 && visit>=0 && actor>0,"invalid downed actor");
        sqlx::query("INSERT INTO of_native_downed VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING").bind(uid).bind(scope).bind(visit).bind(actor).execute(&mut **tx).await?;
    }
    for row in v["revivals"].as_array().into_iter().flatten() {
        let(did,visit,used):(i64,i64,i64)=serde_json::from_value(row.clone())?;
        anyhow::ensure!(did>0 && visit>=0 && used>=0,"invalid dungeon revival use");
        sqlx::query("INSERT INTO of_native_revivals VALUES($1,$2,$3,$4) ON CONFLICT(uid,did) DO UPDATE SET visit=excluded.visit,used=excluded.used").bind(uid).bind(did).bind(visit).bind(used).execute(&mut **tx).await?;
    }
    sqlx::query("UPDATE of_native_players SET exploration_pet=$2 WHERE uid=$1")
        .bind(uid)
        .bind(i64::from(pet))
        .execute(&mut **tx)
        .await?;
    let mut high = 0;
    for s in v["timed"].as_array().into_iter().flatten() {
        sqlx::query("INSERT INTO of_native_dungeon_best VALUES($1,$2,$3)")
            .bind(uid)
            .bind(s[0].as_i64().context("invalid timed dungeon")?)
            .bind(s[1].as_i64().context("invalid elapsed")?)
            .execute(&mut **tx)
            .await?;
    }
    for s in v["slots"].as_array().into_iter().flatten() {
        let slot = s[0].as_u64().context("invalid exploration slot")?;
        let b = STANDARD.decode(s[1].as_str().context("invalid exploration slot bytes")?)?;
        let d = pb::ItemDetail::decode(b.as_slice())?;
        anyhow::ensure!(
            slot > 0
                && d.pack_type == 1
                && d.main_item
                    .as_ref()
                    .is_some_and(|m| u64::from(m.temp_pack_index) == slot),
            "invalid temporary pack"
        );
        high = high.max(bag::instance(&d).unwrap_or(0));
        sqlx::query("INSERT INTO of_native_temp_pack VALUES($1,$2,$3)")
            .bind(uid)
            .bind(i64::try_from(slot)?)
            .bind(b)
            .execute(&mut **tx)
            .await?;
    }
    for s in v["chests"].as_array().into_iter().flatten() {
        let did = s[0].as_i64().context("invalid chest dungeon")?;
        let idx = s[1].as_i64().context("invalid chest index")?;
        let refresh = s[2].as_i64().context("invalid chest refresh")?;
        let b = STANDARD.decode(s[3].as_str().context("invalid chest bytes")?)?;
        let d = pb::TreasureBoxData::decode(b.as_slice())?;
        anyhow::ensure!(
            did > 0 && i64::from(d.index) == idx && refresh >= 0,
            "invalid dungeon chest"
        );
        high = high.max(
            d.rewards
                .iter()
                .filter_map(bag::instance)
                .max()
                .unwrap_or(0),
        );
        sqlx::query("INSERT INTO of_native_dungeon_chests VALUES($1,$2,$3,$4,$5)")
            .bind(uid)
            .bind(did)
            .bind(idx)
            .bind(b)
            .bind(refresh)
            .execute(&mut **tx)
            .await?;
    }
    for r in v["material_chests"].as_array().into_iter().flatten(){
        let(did,idx,visit,mult,paid):(i64,i64,i64,i32,i32)=serde_json::from_value(r.clone())?;
        sqlx::query("UPDATE of_native_dungeon_chests SET visit=$4,multiplier=$5,paid=$6 WHERE uid=$1 AND did=$2 AND idx=$3").bind(uid).bind(did).bind(idx).bind(visit).bind(mult).bind(paid!=0).execute(&mut **tx).await?;
    }
    if high > 0 {
        sqlx::query("INSERT INTO of_native_econ_instance_watermark VALUES($1,$2) ON CONFLICT(uid) DO UPDATE SET high=greatest(of_native_econ_instance_watermark.high,excluded.high)").bind(uid).bind(i64::from(high)).execute(&mut **tx).await?;
    }
    Ok(())
}
