use super::{
    decode, invalid, operation_session,
    payments::{Receipt, Trade},
    Frames, Tx, OK,
};
use crate::{network::Peer, proto as pb, wire::Packet};
use prost::Message;
use serde_json::Value;
use sqlx::{Acquire, PgPool};
use std::{
    collections::{BTreeMap as Map, BTreeSet as Set},
    path::Path,
    sync::{atomic::Ordering, OnceLock},
};
mod catalog;
mod crafts;
mod daily;
pub(crate) use crafts::food_eaten;
mod pictorial;
#[cfg(test)]
pub(super) use pictorial::pictorial_regression;
pub(crate) mod fishing;
mod skills;
mod restaurant;
pub(crate) mod field;
pub(super) use catalog::load;
use catalog::{get, list, num, Career};

/// Material processing is recorded in the same book as finished products.
pub(super) fn processing_outputs(kind: i32) -> Result<&'static [i64], sqlx::Error> {
    let career = get()?.careers.get(&kind).ok_or_else(|| invalid("unknown profession"))?;
    Ok(&career.processing_outputs)
}

pub(super) async fn import(tx: &mut Tx<'_>, uid: i64, v: &Value) -> Result<(), sqlx::Error> {
    restaurant::import(tx,uid,v).await?;
    field::ground::import(tx,uid,v).await?;
    for r in v["gather_counts"].as_array().into_iter().flatten(){
        let(scope,place,kind,total,day,used,lucky):(i32,i64,i32,i64,String,i64,i64)=serde_json::from_value(r.clone()).map_err(|_|invalid("invalid gather counters"))?;
        // A lifetime-only personal-save import uses an empty day. Keep its total
        // and retain the same day-zero sentinel as native personal-save imports.
        sqlx::query("INSERT INTO of_native_gather_counts VALUES($1,$2,$3,$4,$5,
            coalesce(nullif($6::text,'')::date - DATE '1970-01-01',0)::bigint,$7,$8)")
            .bind(uid).bind(scope).bind(place).bind(kind).bind(total).bind(day)
            .bind(used).bind(lucky).execute(&mut **tx).await?;
    }
    for r in v["collection_origin"].as_array().into_iter().flatten(){
        let (item,map):(i64,i64)=serde_json::from_value(r.clone()).map_err(|_|invalid("invalid collection map history"))?;
        sqlx::query("INSERT INTO of_native_collection_origin VALUES($1,$2,$3)").bind(uid).bind(item).bind(map).execute(&mut **tx).await?;
    }
    for r in v["collection_counts"].as_array().into_iter().flatten(){
        let (kind,map,n):(i64,i64,i64)=serde_json::from_value(r.clone()).map_err(|_|invalid("invalid collection achievement history"))?;
        sqlx::query("INSERT INTO of_native_field_counters VALUES($1,$2,'collection_count',$3,$4)").bind(uid).bind(map).bind(kind).bind(n).execute(&mut **tx).await?;
    }
    let rows = |k: &str| v[k].as_array().into_iter().flatten();
    fn n(v: &Value) -> Result<i64, sqlx::Error> {
        v.as_i64()
            .filter(|i| *i >= 0)
            .ok_or_else(|| invalid("invalid archived profession counter"))
    }
    for r in rows("life_base") {
        sqlx::query("INSERT INTO of_native_life_base VALUES($1,$2,$3,$4)")
            .bind(uid)
            .bind(n(&r[0])? as i32)
            .bind(n(&r[1])?)
            .bind(n(&r[2])?)
            .execute(&mut **tx)
            .await?;
    }
    for r in rows("life_study") {
        sqlx::query("INSERT INTO of_native_life_study VALUES($1,$2,$3,$4,$5,$6)")
            .bind(uid)
            .bind(n(&r[0])? as i32)
            .bind(n(&r[1])?)
            .bind(n(&r[2])?)
            .bind(n(&r[3])?)
            .bind(n(&r[4])?)
            .execute(&mut **tx)
            .await?;
    }
    for r in rows("life_book") {
        sqlx::query("INSERT INTO of_native_life_book VALUES($1,$2,$3,$4)")
            .bind(uid)
            .bind(n(&r[0])? as i32)
            .bind(n(&r[1])?)
            .bind(n(&r[2])?)
            .execute(&mut **tx)
            .await?;
    }
    let ids = rows("life_claims").map(n).collect::<Result<Vec<_>, _>>()?;
    for r in rows("life_rod_wear") {
        sqlx::query("INSERT INTO of_native_life_rod_wear VALUES($1,$2,$3)")
            .bind(uid)
            .bind(n(&r[0])?)
            .bind(n(&r[1])?)
            .execute(&mut **tx)
            .await?;
    }
    if !ids.is_empty() {
        sqlx::query("INSERT INTO of_native_life_claims SELECT $1,unnest($2::bigint[])")
            .bind(uid)
            .bind(ids)
            .execute(&mut **tx)
            .await?;
    }
    for r in rows("life_daily") {
        sqlx::query("INSERT INTO of_native_life_daily VALUES($1,$2,$3,$4)")
            .bind(uid)
            .bind(
                r[0].as_str()
                    .ok_or_else(|| invalid("invalid life proficiency day"))?,
            )
            .bind(n(&r[1])?)
            .bind(n(&r[2])?)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}
async fn base(tx: &mut Tx<'_>, uid: i64, kind: i32) -> Result<pb::LifeBaseInfo, sqlx::Error> {
    let (level, proficiency) = sqlx::query_as::<_, (i64, i64)>(
        "SELECT level,proficiency FROM of_native_life_base WHERE uid=$1 AND kind=$2",
    )
    .bind(uid)
    .bind(kind)
    .fetch_optional(&mut **tx)
    .await?
    .unwrap_or((1, 0));
    Ok(pb::LifeBaseInfo {
        life_type: kind,
        level: level as u32,
        proficiency_value: proficiency as u32,
    })
}
async fn save_base(tx: &mut Tx<'_>, uid: i64, b: &pb::LifeBaseInfo) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO of_native_life_base VALUES($1,$2,$3,$4) ON CONFLICT(uid,kind) DO UPDATE SET level=excluded.level,proficiency=excluded.proficiency").bind(uid).bind(b.life_type).bind(i64::from(b.level)).bind(i64::from(b.proficiency_value)).execute(&mut **tx).await?;
    Ok(())
}

/// The caller holds the player row lock shared with ordinary profession operations.
pub(crate) async fn maximize_levels(tx: &mut Tx<'_>, uid: i64) -> Result<Vec<pb::LifeBaseInfo>, sqlx::Error> {
    let stored: Map<i32, (i64, i64)> = sqlx::query_as::<_, (i32, i64, i64)>(
        "SELECT kind,level,proficiency FROM of_native_life_base WHERE uid=$1",
    ).bind(uid).fetch_all(&mut **tx).await?.into_iter()
        .map(|(kind, level, proficiency)| (kind, (level, proficiency))).collect();
    let mut changed = Vec::new();
    for (&kind, career) in &get()?.careers {
        let (&cap, _) = career.levels.last_key_value().ok_or_else(|| invalid("missing life level table"))?;
        let (level, proficiency) = stored.get(&kind).copied().unwrap_or((1, 0));
        if level < i64::from(cap) {
            changed.push(pb::LifeBaseInfo { life_type: kind, level: cap, proficiency_value: proficiency as u32 });
        }
    }
    if !changed.is_empty() {
        let kinds: Vec<_> = changed.iter().map(|b| b.life_type).collect();
        let caps: Vec<_> = changed.iter().map(|b| i64::from(b.level)).collect();
        sqlx::query("INSERT INTO of_native_life_base(uid,kind,level,proficiency)
            SELECT $1,t.kind,t.cap,0 FROM unnest($2::integer[],$3::bigint[]) AS t(kind,cap)
            ON CONFLICT(uid,kind) DO UPDATE SET level=excluded.level
            WHERE of_native_life_base.level < excluded.level")
            .bind(uid).bind(&kinds).bind(&caps).execute(&mut **tx).await?;
    }
    Ok(changed)
}
fn pay(t: &mut Trade, costs: &[(u32, i64)]) -> Result<(), i32> {
    for &(id, qty) in costs {
        if t.balance(id) < qty {
            return Err(if id == 11 { 827 } else { 13 });
        }
        t.change(id, -qty)
            .map_err(|s| if s == 13 && id == 11 { 827 } else { s })?;
    }
    Ok(())
}
fn add(list: &mut Vec<(u32, i64)>, id: u32, n: i64) {
    if let Some(v) = list.iter_mut().find(|v| v.0 == id) {
        v.1 += n
    } else {
        list.push((id, n));
    }
}
fn delta(mut detail: pb::ItemDetail, quantity: i64) -> pb::ItemDetail {
    if let Some(pb::item_info::Item::BaseItem(b)) =
        detail.main_item.as_mut().and_then(|m| m.item.as_mut())
    {
        b.num = quantity;
    }
    detail
}
fn order(pack: &mut pb::PackNotice, keys: &[(u32, i64)]) {
    pack.items.sort_by_key(|d| {
        keys.iter()
            .position(|k| Some(k.0) == d.main_item.as_ref().map(|m| m.item_id))
            .unwrap_or(usize::MAX)
    });
}
macro_rules! rsp {
    ($output:expr,$code:expr) => {{
        let mut m = $output;
        m.status = $code;
        (m.status, m.encode_to_vec())
    }};
}
use rsp;
type Reply = (i32, Vec<u8>);
pub(crate) async fn handle(
    pool: &PgPool,
    scene: &crate::scene::Scene,
    p: &Peer,
    q: &Packet,
) -> Result<Frames, sqlx::Error> {
    if matches!(q.msg_id,2731|2733|2735|2739){return restaurant::handle(pool,p,q).await}
    if q.msg_id==1743{return field::collect(pool,scene,p,q).await.map_err(|e|sqlx::Error::Protocol(e.to_string()))}
    if q.msg_id==1751{return field::gather::request(pool,scene,p,q).await.map_err(|e|sqlx::Error::Protocol(e.to_string()))}
    if q.msg_id==1749{return field::ground::request(pool,scene,p,q).await.map_err(|e|sqlx::Error::Protocol(e.to_string()))}
    if q.msg_id == 1397 {
        return fishing::request(pool, scene, p, q).await;
    }
    let uid = i64::from(p.player.uid);
    let mut tx = pool.begin().await?;
    let session = operation_session(&mut tx, uid, p.player.epoch).await?;
    let mutation = matches!(q.msg_id, 1379 | 1381 | 1383 | 1385 | 1387 | 1389 | 1393);
    let receipt = Receipt::new(uid, session, q);
    if mutation {
        if let Some(raw) = receipt.prior(&mut tx).await? {
            tx.commit().await?;
            return Ok(vec![(q.msg_id + 1, q.packet_id, raw)]);
        }
    }
    let stamp: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch FROM transaction_timestamp()))::bigint")
            .fetch_one(&mut *tx)
            .await?;
    let mut out = vec![];
    let due = skills::refresh(&mut tx, uid, stamp, &mut out).await?;
    let mut save = tx.begin().await?;
    let mut frames = vec![];
    let (status, raw) = match q.msg_id {
        1393 => skills::start(&mut save, uid, stamp, decode(&q.body)?, &mut frames).await?,
        1395 => skills::listing(&mut save, uid, decode(&q.body)?).await?,
        1365 | 1369 | 1387 | 1389 | 1391 => crafts::panel(&mut save, uid, q, stamp, &mut frames).await?,
        1379 | 1381 | 1383 | 1385 => crafts::produce(&mut save, uid, q, stamp, &mut frames).await?,
        _ => return Err(invalid("unknown profession message")),
    };
    let next = if status == OK {
        if mutation {
            receipt.save(&mut save, &raw).await?;
        }
        let next = if q.msg_id == 1393 {
            skills::deadline(&mut save, uid).await?
        } else {
            due
        };
        save.commit().await?;
        out.extend(frames);
        next
    } else {
        save.rollback().await?;
        due
    };
    tx.commit().await?;
    p.life_study_due.store(next, Ordering::Release);
    out.push((q.msg_id + 1, q.packet_id, raw));
    Ok(out)
}
pub(crate) async fn heartbeat(pool: &PgPool, p: &Peer) -> Result<(), sqlx::Error> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let due = p.life_study_due.load(Ordering::Acquire);
    if due == 0 || due > now {
        return Ok(());
    }
    let uid = i64::from(p.player.uid);
    let mut tx = pool.begin().await?;
    operation_session(&mut tx, uid, p.player.epoch).await?;
    let mut frames = vec![];
    let next = skills::refresh(&mut tx, uid, now, &mut frames).await?;
    tx.commit().await?;
    p.life_study_due.store(next, Ordering::Release);
    for (id, no, raw) in frames {
        p.send(id, no, raw.into())?;
    }
    Ok(())
}
pub(crate) async fn garden_like_bonus(tx: &mut Tx<'_>, uid: i64) -> Result<u32, sqlx::Error> {
    let level:Option<i64>=sqlx::query_scalar("SELECT level+(due>0 AND due<=extract(epoch FROM transaction_timestamp()))::integer FROM of_native_life_study WHERE uid=$1 AND kind=3 AND skill=34300").bind(uid).fetch_optional(&mut **tx).await?;
    Ok(garden_bonus(34300, level.unwrap_or_default()))
}

pub(crate) fn garden_point_bonus(level: i64) -> u32 {
    garden_bonus(34200, level)
}

fn garden_bonus(skill: u32, level: i64) -> u32 {
    if level <= 0 {
        return 0;
    }
    get().ok()
        .and_then(|catalog| catalog.careers.get(&3)?.skills.get(&skill))
        .and_then(|tiers| tiers.get(level as usize - 1).or_else(|| tiers.last()))
        .and_then(|tier| tier["spell_param1"].as_f64())
        .unwrap_or_default() as u32
}
