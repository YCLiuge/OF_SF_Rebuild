//! Published photo metadata, immutable dye snapshots, quotas and interactions.
mod media;
mod search;
use super::{operation_session, settle::Trade, Tx};
use crate::{management::calendar, network::Peer, proto as pb, scene::Scene, wire::Packet};
use prost::Message;
use sqlx::{PgPool, Row};
use std::io;
use tokio::sync::Semaphore;
static UPLOADS: Semaphore = Semaphore::const_new(2);

enum Fault {
    Code(i32),
    Db(sqlx::Error),
    Wire(prost::DecodeError),
    Internal(anyhow::Error),
}
impl From<sqlx::Error> for Fault {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e)
    }
}
impl From<prost::DecodeError> for Fault {
    fn from(e: prost::DecodeError) -> Self {
        Self::Wire(e)
    }
}
impl From<anyhow::Error> for Fault {
    fn from(e: anyhow::Error) -> Self {
        Self::Internal(e)
    }
}
type Result<T> = std::result::Result<T, Fault>;

fn status(code: i32) -> Vec<u8> {
    pb::PhotoSharePaymentAddUploadGridRsp { status: code }.encode_to_vec()
}
fn caption(s: &str) -> Result<String> {
    let text = s
        .replace(['\u{200b}', '\u{feff}'], "")
        .replace('＜', "<")
        .replace('＞', ">");
    crate::profile::signature(&text)
        .filter(|v| !v.is_empty())
        .ok_or(Fault::Code(3))
}
fn tag(s: &str) -> Result<String> {
    let text = s.replace(['\u{200b}', '\u{feff}'], "");
    crate::profile::signature(&text)
        .filter(|v| v.encode_utf16().count() <= 24)
        .map(|s| s.replace('<', "＜").replace('>', "＞"))
        .ok_or(Fault::Code(3))
}
async fn quota(tx: &mut Tx<'_>, uid: i64) -> Result<(u32, u32)> {
    let row: Option<(i32, String, i32)> =
        sqlx::query_as("SELECT extra,day,used FROM of_native_photo_quota WHERE uid=$1")
            .bind(uid)
            .fetch_optional(&mut **tx)
            .await?;
    let (extra, day, used) = row.unwrap_or_default();
    let today = super::calendar::format(calendar::now() - 18000);
    Ok((
        10u32.saturating_add(extra as u32),
        20u32.saturating_sub(if day == today[..10] { used as u32 } else { 0 }),
    ))
}
async fn detail(tx: &mut Tx<'_>, uid: i64, code: i64, lock: bool) -> Result<pb::PhotoDetailInfo> {
    let sql=format!("SELECT p.snapshot,p.activity,p.title,p.tag1,p.tag2,p.tag3,p.likes,p.saves,p.downloads,coalesce(m.liked,false) liked,coalesce(m.saved,false) saved FROM of_native_photos p LEFT JOIN of_native_photo_marks m ON m.code=p.code AND m.uid=$2 WHERE p.code=$1 {}",if lock{"FOR NO KEY UPDATE OF p"}else{""});
    let r = sqlx::query(&sql)
        .bind(code)
        .bind(uid)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Fault::Code(1671))?;
    let b: Vec<u8> = r.get("snapshot");
    let mut s = pb::PhotoDetailInfo::decode(b.as_slice())?;
    s.code = code;
    s.activity_id = r.get::<i64, _>("activity") as u32;
    s.title = r.get("title");
    s.tag1 = r.get("tag1");
    s.tag2 = r.get("tag2");
    s.tag3 = r.get("tag3");
    s.likes_total = r.get::<i64, _>("likes") as u32;
    s.favorite_total = r.get::<i64, _>("saves") as u32;
    s.dye_download_total = r.get::<i64, _>("downloads") as u32;
    s.likes_status = r.get("liked");
    s.favorite_status = r.get("saved");
    if s.badge == 0 {
        s.badge = 5000;
    }
    Ok(s)
}
async fn charge(tx: &mut Tx<'_>, uid: i64) -> Result<pb::PackNotice> {
    let mut purse = Trade::load(tx, uid, &[102]).await?;
    purse.change(102, -50).map_err(Fault::Code)?;
    Ok(purse.save(tx, uid).await?)
}
async fn upload(
    tx: &mut Tx<'_>,
    uid: i64,
    s: &pb::ScenePlayer,
    r: pb::UploadPhotoShareReq,
    scope: (u32, i64),
    fingerprint: Vec<u8>,
    image: Vec<u8>,
) -> Result<Vec<u8>> {
    let title = caption(&r.title)?;
    let (t1, t2, t3) = (tag(&r.tag1)?, tag(&r.tag2)?, tag(&r.tag3)?);
    let saved: Option<i64> =
        sqlx::query_scalar("SELECT code FROM of_native_photos WHERE owner=$1 AND fingerprint=$2")
            .bind(uid)
            .bind(&fingerprint)
            .fetch_optional(&mut **tx)
            .await?;
    let code = if let Some(code) = saved {
        code
    } else {
        let (maximum, remaining) = quota(tx, uid).await?;
        if remaining == 0 {
            return Err(Fault::Code(1676));
        }
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM of_native_photos WHERE owner=$1 AND activity=$2 AND cycle=$3",
        )
        .bind(uid)
        .bind(i64::from(scope.0))
        .bind(scope.1)
        .fetch_one(&mut **tx)
        .await?;
        if n >= if scope.0 > 0 { 2 } else { i64::from(maximum) } {
            return Err(Fault::Code(if scope.0 == 0 { 1670 } else { 1679 }));
        }
        let (head,brief,saved,posted):(i64,Option<Vec<u8>>,Option<i64>,i64)=sqlx::query_as("SELECT head,brief,team_leader_badge,floor(extract(epoch FROM clock_timestamp())*1000)::bigint FROM of_native_players WHERE uid=$1").bind(uid).fetch_one(&mut **tx).await?;
        let badge = saved.map(|k|k as u32).unwrap_or(brief
            .as_deref()
            .map(pb::PlayerBriefInfo::decode)
            .transpose()?
            .map_or(0, |b| b.team_leader_badge));
        let body = s
            .team
            .as_ref()
            .and_then(|v| v.char1.as_ref())
            .ok_or(Fault::Code(3))?;
        let mut snap = pb::PhotoDetailInfo {
            player_id: uid as u32,
            player_label: uid as u32,
            player_name: s.player_name.clone(),
            head: head as u32,
            badge: if badge == 0 { 5000 } else { badge },
            upload_time: posted / 1000,
            character_id: body.char_id,
            weapon_id: body.weapon_id,
            camera_param: r.camera_param,
            status: 1,
            ..Default::default()
        };
        if let Some(p) = &body.outfit_preset {
            for (id, dye) in [
                (p.hat, &p.hat_dye_scheme),
                (p.hair, &p.hair_dye_scheme),
                (p.clothes, &p.cloth_dye_scheme),
                (p.ornament, &p.orn_dye_scheme),
                (p.pend_top, &p.pend_top_dye_scheme),
                (p.pend_chest, &p.pend_chest_dye_scheme),
                (p.pend_pelvis, &p.pend_pelvis_dye_scheme),
                (p.pend_up_face, &p.pend_up_face_dye_scheme),
                (p.pend_down_face, &p.pend_down_face_dye_scheme),
                (p.pend_left_hand, &p.pend_left_hand_dye_scheme),
                (p.pend_right_hand, &p.pend_right_hand_dye_scheme),
                (p.pend_left_foot, &p.pend_left_foot_dye_scheme),
                (p.pend_right_foot, &p.pend_right_foot_dye_scheme),
            ] {
                if id != 0 {
                    snap.outfit_ids.push(id);
                    snap.outfits.push(pb::PhotoShareOutfit {
                        outfit_id: id,
                        dye_schemes: dye.clone(),
                    });
                }
            }
        }
        let code:i64=sqlx::query_scalar("INSERT INTO of_native_photos(owner,activity,cycle,posted,name,title,tag1,tag2,tag3,snapshot,fingerprint) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) RETURNING code")
            .bind(uid).bind(i64::from(scope.0)).bind(scope.1).bind(posted).bind(&s.player_name).bind(title).bind(t1).bind(t2).bind(t3).bind(snap.encode_to_vec()).bind(fingerprint).fetch_one(&mut **tx).await?;
        sqlx::query("INSERT INTO of_native_photo_media VALUES($1,$2)")
            .bind(code)
            .bind(image)
            .execute(&mut **tx)
            .await?;
        let date = super::calendar::format(calendar::now() - 18000);
        sqlx::query("INSERT INTO of_native_photo_quota(uid,day,used) VALUES($1,$2,1) ON CONFLICT(uid) DO UPDATE SET day=EXCLUDED.day,used=CASE WHEN of_native_photo_quota.day=EXCLUDED.day THEN of_native_photo_quota.used+1 ELSE 1 END")
            .bind(uid).bind(&date[..10]).execute(&mut **tx).await?;
        code
    };
    Ok(pb::UploadPhotoShareRsp {
        status: 1,
        info: Some(detail(tx, uid, code, false).await?),
    }
    .encode_to_vec())
}
async fn operate(tx: &mut Tx<'_>, uid: i64, r: pb::OperatePhotoShareReq) -> Result<Vec<u8>> {
    let s = detail(tx, uid, r.code, true).await?;
    if r.activity_id != 0 && r.activity_id != s.activity_id {
        return Err(Fault::Code(3));
    }
    match r.operate_type {
        5 | 6 => {
            if uid != i64::from(s.player_id) {
                return Err(Fault::Code(2));
            }
            if r.operate_type == 5 {
                sqlx::query("DELETE FROM of_native_photos WHERE code=$1")
                    .bind(r.code)
                    .execute(&mut **tx)
                    .await?;
            } else {
                if s.activity_id == 0 {
                    return Err(Fault::Code(1669));
                }
                let n: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM of_native_photos WHERE owner=$1 AND activity=0",
                )
                .bind(uid)
                .fetch_one(&mut **tx)
                .await?;
                if n >= i64::from(quota(tx, uid).await?.0) {
                    return Err(Fault::Code(1670));
                }
                sqlx::query("UPDATE of_native_photos SET activity=0,cycle=0,tag3='' WHERE code=$1")
                    .bind(r.code)
                    .execute(&mut **tx)
                    .await?;
            }
        }
        1..=4 => {
            let like = r.operate_type <= 2;
            let enabled = r.operate_type % 2 == 1;
            if !like && enabled && i64::from(s.player_id) == uid {
                return Err(Fault::Code(3));
            }
            let old = if like {
                s.likes_status
            } else {
                s.favorite_status
            };
            if old != enabled {
                if !like && enabled {
                    let n: i64 = sqlx::query_scalar(
                        "SELECT count(*) FROM of_native_photo_marks WHERE uid=$1 AND saved",
                    )
                    .bind(uid)
                    .fetch_one(&mut **tx)
                    .await?;
                    if n >= 300 {
                        return Err(Fault::Code(1673));
                    }
                }
                let (flag, count) = if like {
                    ("liked", "likes")
                } else {
                    ("saved", "saves")
                };
                sqlx::query(&format!("INSERT INTO of_native_photo_marks(code,uid,{flag}) VALUES($1,$2,$3) ON CONFLICT(code,uid) DO UPDATE SET {flag}=EXCLUDED.{flag}")).bind(r.code).bind(uid).bind(enabled).execute(&mut **tx).await?;
                sqlx::query(&format!(
                    "UPDATE of_native_photos SET {count}={count}+$2 WHERE code=$1"
                ))
                .bind(r.code)
                .bind(if enabled { 1i64 } else { -1 })
                .execute(&mut **tx)
                .await?;
                if !enabled {
                    sqlx::query("DELETE FROM of_native_photo_marks WHERE code=$1 AND uid=$2 AND NOT liked AND NOT saved").bind(r.code).bind(uid).execute(&mut **tx).await?;
                }
            }
        }
        _ => return Err(Fault::Code(3)),
    }
    Ok(pb::OperatePhotoShareRsp {
        status: 1,
        code: r.code,
    }
    .encode_to_vec())
}
type Dyes = Vec<(u32, pb::SceneCharacterOutfitPreset)>;
async fn copy(
    tx: &mut Tx<'_>,
    uid: i64,
    s: &pb::ScenePlayer,
    r: pb::PhotoShareCopyFashionDyeReq,
    notices: &mut Vec<pb::PackNotice>,
    changes: &mut Dyes,
) -> Result<Vec<u8>> {
    let photo = detail(tx, uid, r.code, true).await?;
    if uid == i64::from(photo.player_id) || r.activity_id != 0 && r.activity_id != photo.activity_id
    {
        return Err(Fault::Code(3));
    }
    let outfit = r.outfit.unwrap_or_default();
    let id = outfit.outfit_id;
    let req = outfit.dye_schemes.unwrap_or_default();
    let colors = &photo
        .outfits
        .iter()
        .find(|o| o.outfit_id == id)
        .and_then(|o| o.dye_schemes.as_ref())
        .filter(|d| !d.colors.is_empty())
        .ok_or(Fault::Code(1404))?
        .colors;
    if !req.colors.is_empty() && req.colors != *colors {
        return Err(Fault::Code(3));
    }
    let bag = Trade::load(tx, uid, &[i64::from(id)]).await?;
    let mut item = bag.current(id).cloned().ok_or(Fault::Code(1404))?;
    let Some(pb::item_info::Item::Outfit(o)) =
        item.main_item.as_mut().and_then(|m| m.item.as_mut())
    else {
        return Err(Fault::Code(1404));
    };
    if o.outfit_id != id {
        return Err(Fault::Code(1404));
    }
    let dst = o
        .dye_schemes
        .get_mut(req.scheme_index as usize)
        .filter(|d| d.is_un_lock)
        .ok_or(Fault::Code(1401))?;
    if dst.colors != *colors {
        let mut pack = charge(tx, uid).await?;
        dst.colors.clone_from(colors);
        sqlx::query("INSERT INTO of_native_econ_items(uid,instance,item_key,payload) VALUES($1,false,$2,$3) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload")
            .bind(uid).bind(i64::from(id)).bind(item.encode_to_vec()).execute(&mut **tx).await?;
        pack.items.push(item);
        notices.push(pack);
        sqlx::query("UPDATE of_native_photos SET downloads=downloads+1 WHERE code=$1")
            .bind(r.code)
            .execute(&mut **tx)
            .await?;
        *changes = crate::profile::worn_dyes(tx, uid, s, id, req.scheme_index).await?;
    }
    Ok(status(1))
}
async fn execute(
    db: &PgPool,
    scene: &Scene,
    p: &Peer,
    r: &Packet,
) -> Result<(Vec<u8>, Vec<pb::PackNotice>, Dyes)> {
    let uid = i64::from(p.player.uid);
    let seq = r.packet_id;
    let msg = r.msg_id;
    let _slot = if msg == 2551 {
        Some(UPLOADS.try_acquire().map_err(|_| Fault::Code(2))?)
    } else {
        None
    };
    let mut prepared = None;
    if msg == 2551 {
        let body = pb::UploadPhotoShareReq::decode(r.body.clone())?;
        let image = media::public_image(&body.file).ok_or(Fault::Code(3))?;
        prepared = Some((body, image));
    }
    let mut tx = db.begin().await?;
    let session = if matches!(msg, 2555 | 2557) {
        0
    } else {
        operation_session(&mut tx, uid, p.player.epoch).await?
    };
    let scope = if matches!(msg, 2551 | 2555) {
        calendar::photo_show(calendar::now())
    } else {
        None
    };
    let signed = if msg == 2551 && prepared.as_ref().is_some_and(|(q, _)| q.is_activity) {
        scope.map(|(id, cycle, _)| (id, cycle)).unwrap_or_default()
    } else {
        (0, 0)
    };
    let digest = if !matches!(msg, 2555 | 2557) && seq != 0 {
        let digest = media::digest(&r.body, signed);
        if let Some(v)=sqlx::query_scalar("SELECT response FROM of_native_photo_receipts WHERE uid=$1 AND session=$2 AND msg=$3 AND packet=$4 AND digest=$5")
            .bind(uid).bind(session).bind(msg as i32).bind(i64::from(seq)).bind(&digest).fetch_optional(&mut *tx).await?{return Ok((v,vec![],vec![]))}
        Some(digest)
    } else {
        None
    };
    let mut notices = vec![];
    let mut changes = vec![];
    let data = match msg {
        2551 => {
            let (q, image) = prepared.take().unwrap();
            if q.is_activity {
                let (_, _, deadline) = scope.ok_or(Fault::Code(1677))?;
                if calendar::now() > deadline {
                    return Err(Fault::Code(1678));
                }
            }
            let fingerprint = media::digest(&q.encode_to_vec(), signed);
            let actor = scene.actor_snapshot(p).ok_or(Fault::Code(3))?;
            upload(&mut tx, uid, &actor, q, signed, fingerprint, image).await?
        }
        2553 => {
            let q = pb::ChangePhotoShareTitleReq::decode(r.body.clone())?;
            let photo = detail(&mut tx, uid, q.code, true).await?;
            if i64::from(photo.player_id) != uid {
                return Err(Fault::Code(2));
            }
            let (title, t1, t2) = (caption(&q.title)?, tag(&q.tag1)?, tag(&q.tag2)?);
            if (&title, &t1, &t2) != (&photo.title, &photo.tag1, &photo.tag2) {
                notices.push(charge(&mut tx, uid).await?);
                sqlx::query("UPDATE of_native_photos SET title=$2,tag1=$3,tag2=$4 WHERE code=$1")
                    .bind(q.code)
                    .bind(&title)
                    .bind(&t1)
                    .bind(&t2)
                    .execute(&mut *tx)
                    .await?;
            }
            pb::ChangePhotoShareTitleRsp {
                status: 1,
                title,
                tag1: t1,
                tag2: t2,
            }
            .encode_to_vec()
        }
        2555 => search::list(
            &mut tx,
            uid,
            pb::PhotoShareSearchReq::decode(r.body.clone())?,
            scope.map_or((0, 0), |(id, c, _)| (id, c)),
        )
        .await?
        .encode_to_vec(),
        2557 => {
            let q = pb::PhotoShareDetailReq::decode(r.body.clone())?;
            pb::PhotoShareDetailRsp {
                status: 1,
                info: Some(detail(&mut tx, uid, q.code, false).await?),
            }
            .encode_to_vec()
        }
        2559 => {
            operate(
                &mut tx,
                uid,
                pb::OperatePhotoShareReq::decode(r.body.clone())?,
            )
            .await?
        }
        2561 => {
            let actor = scene.actor_snapshot(p).ok_or(Fault::Code(3))?;
            copy(
                &mut tx,
                uid,
                &actor,
                pb::PhotoShareCopyFashionDyeReq::decode(r.body.clone())?,
                &mut notices,
                &mut changes,
            )
            .await?
        }
        2563 => {
            pb::PhotoSharePaymentAddUploadGridReq::decode(r.body.clone())?;
            sqlx::query("INSERT INTO of_native_photo_quota(uid,extra) VALUES($1,5) ON CONFLICT(uid) DO UPDATE SET extra=of_native_photo_quota.extra+5").bind(uid).execute(&mut *tx).await?;
            status(1)
        }
        _ => return Err(Fault::Code(3)),
    };
    if let Some(key) = digest {
        sqlx::query("INSERT INTO of_native_photo_receipts VALUES($1,$2,$3,$4,$5,$6)")
            .bind(uid)
            .bind(session)
            .bind(msg as i32)
            .bind(i64::from(seq))
            .bind(key)
            .bind(&data)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok((data, notices, changes))
}
pub(crate) async fn handle(db: &PgPool, scene: &Scene, p: &Peer, r: &Packet) -> io::Result<bool> {
    let (data, notices, changes) = match execute(db, scene, p, r).await {
        Ok(r) => r,
        Err(Fault::Code(code)) => (status(code), vec![], vec![]),
        Err(Fault::Wire(e)) => return Err(io::Error::other(e)),
        Err(Fault::Db(e)) => return Err(io::Error::other(e)),
        Err(Fault::Internal(e)) => return Err(io::Error::other(e)),
    };
    p.send(r.msg_id + 1, r.packet_id, data.into())?;
    for n in notices {
        p.send(1400, 0, n.encode_to_vec().into())?;
    }
    if !changes.is_empty() {
        scene.publish_dyes(p, &changes)?;
    }
    Ok(true)
}
