use super::{actions, Fault};
use crate::{network::Peer, proto as pb, scene::Scene, wire::Packet};
use prost::Message;
use serde_json::{json, Value};
use sqlx::{PgPool, Row};
use std::io;

pub(crate) async fn game_operation(
    db: &PgPool,
    scene: &Scene,
    peer: &Peer,
    request: &Packet,
) -> io::Result<bool> {
    match request.msg_id {
        2743=>{super::moonspots::native(db,scene,peer,request).await.map_err(io::Error::other)?;Ok(true)},
        2551|2553|2555|2557|2559|2561|2563=>crate::economy::photos::handle(db,scene,peer,request).await,
        1013 => super::gm_command(db, scene, peer, request).await,
        2170 => {
            let req = pb::ReportReq::decode(request.body.clone()).map_err(io::Error::other)?;
            let status = submit(db, peer, &req).await.map_err(io::Error::other)?;
            peer.send(
                2171,
                request.packet_id,
                pb::ReportRsp { status }.encode_to_vec().into(),
            )?;
            Ok(true)
        }
        _ => Ok(false),
    }
}
async fn submit(db: &PgPool, peer: &Peer, r: &pb::ReportReq) -> Result<i32, sqlx::Error> {
    if pb::ReportStatus::try_from(r.report_status).is_err()
        || pb::ChatChannelType::try_from(r.chat_channel).is_err()
        || r.reason.contains('\0')
        || r.chat_content.contains('\0')
        || r.reason.chars().count() > 2048
        || r.chat_content.chars().count() > 4096
    {
        return Ok(3);
    }
    let mut tx = db.begin().await?;
    let mut target = i64::from(r.reported_player_id);
    let mut photo = 0;
    if r.report_status == pb::ReportStatus::PhotoShare as i32 {
        let owner: Option<i64> =
            sqlx::query_scalar("SELECT owner FROM of_native_photos WHERE code=$1 FOR SHARE")
                .bind(r.code)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(owner) = owner.filter(|owner| target == 0 || target == *owner) else {
            return Ok(3);
        };
        target = owner;
        photo = r.code;
    }
    if target == 0 || target == i64::from(peer.player.uid) {
        return Ok(3);
    }
    let result=sqlx::query("INSERT INTO of_native_reports(reporter,target,category,channel,content,reason,photo)
        SELECT coalesce(p.public_label,p.uid),coalesce(t.public_label,t.uid),$3,$4,$5,$6,$7
        FROM of_native_players p,of_native_players t WHERE p.uid=$1 AND p.epoch=$8 AND t.uid=$2")
        .bind(i64::from(peer.player.uid)).bind(target).bind(r.report_status).bind(r.chat_channel)
        .bind(if r.report_status==pb::ReportStatus::ChatViolation as i32{r.chat_content.as_str()}else{""}).bind(&r.reason).bind(photo).bind(peer.player.epoch).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(if result.rows_affected() == 1 { 1 } else { 3 })
}
pub(super) async fn list(db: &PgPool, v: &Value) -> Result<Value, Fault> {
    actions::only(v, &["before", "limit", "resolved"])?;
    let limit = v
        .get("limit")
        .map_or(Some(30), Value::as_i64)
        .filter(|n| (1..=100).contains(n))
        .ok_or(Fault::bad())?;
    let before = v
        .get("before")
        .map_or(Some(i64::MAX), Value::as_i64)
        .filter(|n| *n > 0)
        .ok_or(Fault::bad())?;
    let resolved = v
        .get("resolved")
        .map_or(Some(false), Value::as_bool)
        .ok_or(Fault::bad())?;
    let rows=sqlx::query("SELECT r.*,a.name AS reporter_name,b.name AS target_name FROM of_native_reports r LEFT JOIN of_native_players a ON r.reporter=coalesce(a.public_label,a.uid)
        LEFT JOIN of_native_players b ON r.target=coalesce(b.public_label,b.uid) WHERE r.resolved=$1 AND id<$2 ORDER BY id DESC LIMIT $3").bind(resolved).bind(before).bind(limit).fetch_all(db).await?;
    let mut reports = Vec::new();
    for row in rows {
        let photo: i64 = row.get("photo");
        reports.push(json!({"id":row.get::<i64,_>("id"),"reporter":row.get::<i64,_>("reporter"),"target":row.get::<i64,_>("target"),
            "reporter_name":row.get::<Option<String>,_>("reporter_name"),"target_name":row.get::<Option<String>,_>("target_name"),"category":row.get::<i32,_>("category"),
            "channel":row.get::<i32,_>("channel"),"content":row.get::<String,_>("content"),"reason":row.get::<String,_>("reason"),
            "created":row.get::<i64,_>("created"),"resolved":i32::from(resolved),"photo":photo,"photo_text":if photo!=0{photo.to_string()}else{String::new()}}))
    }
    Ok(json!({"reports":reports}))
}
pub(super) async fn resolve(db: &PgPool, actor: &str, v: &Value) -> Result<Value, Fault> {
    actions::only(v, &["id"])?;
    let id = v["id"].as_i64().filter(|n| *n > 0).ok_or(Fault::bad())?;
    let mut tx = db.begin().await?;
    let target: i64 = sqlx::query_scalar(
        "UPDATE of_native_reports SET resolved=true WHERE id=$1 RETURNING target",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Fault(404, "not_found"))?;
    actions::audit(
        &mut tx,
        actor,
        "reports.resolve",
        Some(target),
        "resolved",
        &id.to_string(),
    )
    .await?;
    tx.commit().await?;
    Ok(json!({"resolved":id}))
}
