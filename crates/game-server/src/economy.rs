mod banners;
pub(crate) mod photos;
pub(crate) mod dye;
pub(crate) mod investigation;
pub(crate) mod permanent;
pub(crate) fn steam(resource:&str,client:&str)->bool{banners::Edition::source(resource,client).steam()}
pub(crate) async fn pass_record(tx:&mut Tx<'_>,uid:i64,condition:u32,amount:i64)->Result<(),sqlx::Error>{
    if !matches!(condition,85|116)||amount<=0{return Err(invalid("invalid season progress"))}
    let stamp:i64=sqlx::query_scalar("SELECT floor(extract(epoch FROM transaction_timestamp()))::bigint").fetch_one(&mut **tx).await?;
    let (day,week)=calendar::periods(28800+stamp);let period=if condition==116{day}else{week};
    sqlx::query("INSERT INTO of_native_econ_pass_data VALUES($1,'pass_period_count',$2,$3) ON CONFLICT(uid,series,key) DO UPDATE SET value=of_native_econ_pass_data.value+excluded.value").bind(uid).bind(format!("{condition}:{period}")).bind(amount).execute(&mut **tx).await?;Ok(())
}
pub(crate) mod blessing;
pub(crate) mod admin;
pub(crate) use banners::prepare_recruit_policy;
mod catalog;
pub(crate) mod explorer;
pub(crate) fn item_tag(id: u32) -> Result<Option<i32>, sqlx::Error> {
    Ok(catalog::get()?.items.get(&id).map(|item| item.tag))
}
// A 1406 entry carries only PosterInstance. The client derives the omitted
// item type and quality from its table, so only canonical rows are eligible.
pub(crate) fn plain_poster(id: u32, quality: u32) -> bool {
    catalog::get().is_ok_and(|c| c.items.get(&id).is_some_and(|t| t.tag == 5 && t.quality == quality))
        && equipment::get().is_ok_and(|c| c.poster_stars.get(&id).is_some_and(|s| s.contains(&1)))
}
pub use banners::import_recruit_policy;
pub use shop::event_policy_changed;
pub(crate) use shop::roll_reward;
pub(crate) use shop::dialogue_activity_open;
pub(crate) use shop::{regular_record,regular_request};
pub(crate) use shop::newcomer_request;
pub(crate) use shop::{SandbagView,sandbag_request};
pub(crate) use shop::{ReferralView,referral_request};
pub use shop::gifts::import_offer_policy;
pub(crate) use shop::gifts::letter;
pub(crate) use shop::gifts::{catalogue as gift_catalogue,http_delivery};
pub(crate) use shop::wishes;
pub(crate) use grants::{activity_rewards,code_rewards,experience};
pub(crate) use grants::admin_rewards;
pub(crate) use settle::reserve_gear;
pub(crate) fn imported_equipment(id:u32,key:u32,level:Option<u32>)->Result<ItemDetail,i32>{settle::rolled_instance(id,key,level)}
#[cfg(test)]
use shop::koi_sync;
#[cfg(test)]
pub use shop::offer_login;
pub(crate) use shop::{offer_login_peer,sign_heartbeat};
#[cfg(test)]
use shop::staged_login;
mod equipment;
pub(crate) mod poster_compat;
pub(crate) use equipment::wearable_system;
pub(crate) fn preferred_weapon_type(actor: u32) -> Option<u32> {
    equipment::get().ok()?.preferred_weapon_type(actor)
}
pub(crate) mod gear;
pub(crate) mod weapon_set;
pub(crate) fn gathering_tool(template: u32) -> bool {
    template != 0
        && catalog::get().is_ok_and(|c| c.equipment_systems.get(&(1401, template)) == Some(&6))
}
mod fashion;
pub(crate) mod life;
mod grants;
mod mail_batch;
mod settle;
mod discoveries;
pub(crate) mod game_day;
pub(crate) use discoveries::{record_import, repair_discoveries};
mod shop;
pub(crate) use shop::calendar;
mod shop_shuffle;
pub use grants::story_grant;
mod history;
mod pages;
mod pets;
pub(crate) mod recovery;
pub(crate) mod prayer;
mod treasure;
pub(crate) use treasure::treasure_request;
pub(crate) use pets::pet_capacity;
pub(crate) use pets::pet_request;
pub(crate) mod payments;
mod recruit;
pub use recruit::recruit;
mod seed;
#[cfg(test)]
mod tests;

use crate::proto::{
    GetMailsReq, GetMailsRsp, ItemDetail, MailBriefData, OperateMailsReq, OperateMailsRsp,
};
use prost::Message;
pub use seed::{enroll_starter, prepare_starter, seed_role, starter_version};
use sqlx::{PgPool, Postgres, Transaction};
use std::path::Path;

type Tx<'a> = Transaction<'a, Postgres>;
type Frames = Vec<(u32, u32, Vec<u8>)>;

pub(crate) async fn gm_mail(
    tx: &mut Tx<'_>,
    uid: i64,
    body: &str,
) -> Result<MailBriefData, sqlx::Error> {
    shop::gifts::letter(tx, uid, "区服管理", "区服通知".into(), body, vec![], false).await
}
pub(crate) async fn gm_award(
    tx: &mut Tx<'_>,
    uid: i64,
    item: u32,
    count: i64,
) -> Result<Result<crate::proto::PackNotice, i32>, sqlx::Error> {
    if !matches!(item, 101 | 102 | 103) || !(1..=1000).contains(&count) {
        return Ok(Err(3));
    }
    let mut trade = settle::Trade::load(tx, uid, &[i64::from(item)]).await?;
    if trade.balance(item) > i64::from(i32::MAX) - count {
        return Ok(Err(1350));
    }
    if let Err(code) = trade.change(item, count) {
        return Ok(Err(code));
    }
    Ok(Ok(trade.save(tx, uid).await?))
}
const OK: i32 = 1;
const READ: i32 = 1;
const DELETE: i32 = 3;
const CLAIM_ALL: i32 = 4;
const CLAIM: i32 = 5;
const COLLECT: i32 = 6;

fn invalid(message: &str) -> sqlx::Error {
    sqlx::Error::Protocol(message.to_owned())
}

fn decode<T: Message + Default>(raw: &[u8]) -> Result<T, sqlx::Error> {
    T::decode(raw).map_err(|_| invalid("invalid native economy protobuf"))
}

pub async fn migrate(pool: &PgPool) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(6177445103)")
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("economy/schema.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("management/campaigns.sql")).execute(&mut *tx).await?;
    sqlx::raw_sql(include_str!("economy/permanent/schema.sql")).execute(&mut *tx).await?;
    sqlx::raw_sql(include_str!("economy/investigation/schema.sql")).execute(&mut *tx).await?;
    sqlx::raw_sql(include_str!("economy/life/schema.sql")).execute(&mut *tx).await?;
    sqlx::raw_sql(include_str!("economy/shop/wishes.sql")).execute(&mut *tx).await?;
    wishes::backfill(&mut tx).await?;
    tx.commit().await?;
    crate::management::load_mail_batches(pool).await
}

pub async fn load_catalog(pool: &PgPool, resources: &Path) -> Result<(), sqlx::Error> {
    investigation::load(pool,resources).await.map_err(|e|sqlx::Error::Protocol(format!("investigation data: {e:#}")))?;
    dye::load(resources).map_err(|e|sqlx::Error::Protocol(format!("national outfit dyes: {e:#}")))?;
    blessing::load(resources)?;
    life::load(resources)?;
    catalog::load(resources)?;
    equipment::load(resources)?;
    shop::load(resources)?;
    shop::prepare_koi(pool).await?;
    banners::load(pool).await
}

pub async fn inventory(pool: &PgPool, uid: i64) -> Result<Vec<ItemDetail>, sqlx::Error> {
    if let Some(items) = seed::cached_inventory(pool, uid).await? {
        return Ok(items);
    }
    let items: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT payload FROM of_native_econ_inventory WHERE uid=$1 ORDER BY instance,item_key",
    )
    .bind(uid)
    .fetch_all(pool)
    .await?;
    items.iter().map(|bytes| decode(bytes)).collect()
}
pub(crate) async fn characters<'e>(
    pool: impl sqlx::Executor<'e,Database=Postgres>,
    uid: i64,
) -> Result<Vec<crate::proto::Character>, sqlx::Error> {
    let (root,overrides):(Option<Vec<u8>>,Vec<Vec<u8>>)=sqlx::query_as("SELECT main_snapshot,ARRAY(SELECT payload FROM of_native_econ_characters WHERE uid=p.uid ORDER BY character_id) FROM of_native_players p WHERE uid=$1").bind(uid).fetch_one(pool).await?;
    let mut original = decode::<crate::proto::PlayerMainDataRsp>(
        root.as_deref()
            .unwrap_or(include_bytes!("../content/starter-main.pb")),
    )?
    .characters;
    for raw in overrides {
        let updated: crate::proto::Character = decode(&raw)?;
        if let Some(old) = original
            .iter_mut()
            .find(|v| v.character_id == updated.character_id)
        {
            *old = updated
        } else {
            original.push(updated)
        }
    }
    Ok(original)
}

pub async fn login_mail_notice(
    pool: &PgPool,
    uid: i64,
    epoch: i64,
) -> Result<(Option<Vec<u8>>,bool), sqlx::Error> {
    let (stored,pending):(Option<Vec<u8>>,bool)=sqlx::query_as("WITH owner AS MATERIALIZED(
        SELECT uid FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE
        ), letter AS MATERIALIZED(SELECT m.uid,m.payload FROM owner JOIN of_native_econ_roots r USING(uid)
        JOIN of_native_econ_mail m USING(uid) WHERE r.version IS NOT NULL AND m.mail_id=1),
        issued AS (INSERT INTO of_native_econ_delivery SELECT uid,'native-welcome-notice' FROM letter
        ON CONFLICT DO NOTHING RETURNING uid) SELECT (SELECT payload FROM issued JOIN letter USING(uid)),EXISTS(SELECT FROM of_native_wish_orders WHERE recipient=$1 AND mail=0) FROM owner")
        .bind(uid).bind(epoch).fetch_one(pool).await?;
    let body=stored.map(|bytes| -> Result<_,sqlx::Error> {
            Ok(crate::proto::ReceiveMailNotice {
                status: OK,
                mail: Some(decode(&bytes)?),
                ..Default::default()
            }
            .encode_to_vec())
        })
        .transpose()?;
    Ok((body,pending))
}
pub async fn month_snapshot(pool: &PgPool, uid: i64) -> Result<Option<(i64, u32)>, sqlx::Error> {
    let value: Option<(i64, i64)> =
        sqlx::query_as("SELECT expires,days FROM of_native_econ_month WHERE uid=$1")
            .bind(uid)
            .fetch_optional(pool)
            .await?;
    value
        .map(|(expires, days)| {
            Ok((
                expires,
                u32::try_from(days).map_err(|_| invalid("invalid subscription days"))?,
            ))
        })
        .transpose()
}

pub async fn owned_item_ids(pool: &PgPool, uid: i64) -> Result<Vec<u32>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let mut ids = settle::owned(&mut tx, uid).await?;
    let (fresh,characters):(bool,Vec<i64>)=sqlx::query_as("SELECT coalesce(r.version=$2,false) AND p.main_snapshot IS NULL,ARRAY(SELECT character_id FROM of_native_econ_characters WHERE uid=$1) FROM of_native_players p LEFT JOIN of_native_econ_roots r USING(uid) WHERE uid=$1").bind(uid).bind(seed::starter_version()?).fetch_one(&mut *tx).await?;
    ids.extend(characters.into_iter().map(|i| i as u32));
    if fresh {
        ids.extend(recruit::starter_roster()?);
    }
    tx.commit().await?;
    Ok(ids.into_iter().filter(|id| !poster_compat::blocked(*id)).collect())
}

struct Letter {
    data: MailBriefData,
    external: bool,
}

async fn inbox(tx: &mut Tx<'_>, uid: i64, target: Option<u32>) -> Result<Vec<Letter>, sqlx::Error> {
    let records: Vec<(Vec<u8>, bool, i64)> = sqlx::query_as(
        "SELECT payload,external_settlement AND EXISTS(SELECT FROM of_native_econ_offers o WHERE o.uid=m.uid AND o.mail_id=m.mail_id),
         extract(epoch FROM transaction_timestamp())::bigint FROM of_native_econ_mail m
         WHERE uid=$1 AND ($2::bigint IS NULL OR m.mail_id=$2) ORDER BY mail_id",
    )
    .bind(uid)
    .bind(target.map(i64::from))
    .fetch_all(&mut **tx)
    .await?;
    let mut letters = Vec::new();
    for (payload, external, now) in records {
        let m: MailBriefData = decode(&payload)?;
        if m.collect_status
            || m.overdue_day == 0
            || now
                < m.send_time
                    .saturating_add(i64::from(m.overdue_day) * 86_400)
        {
            let external=external && m.sender=="区服免费商店";
            letters.push(Letter { data: m, external });
        }
    }
    Ok(letters)
}

async fn save(tx: &mut Tx<'_>, uid: i64, letters: &[MailBriefData]) -> Result<(), sqlx::Error> {
    let ids: Vec<i64> = letters.iter().map(|m| i64::from(m.mail_id)).collect();
    let payloads: Vec<_> = letters.iter().map(Message::encode_to_vec).collect();
    sqlx::query(
        "UPDATE of_native_econ_mail m SET payload=patch.bytes FROM
        unnest($2::bigint[],$3::bytea[]) AS patch(id,bytes) WHERE m.uid=$1 AND m.mail_id=patch.id",
    )
    .bind(uid)
    .bind(ids)
    .bind(payloads)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn has_reward(m: &MailBriefData) -> bool {
    !m.items.is_empty() || !m.reward.is_empty()
}

/// The physical epoch fences stale sockets. Only a verified resume inherits the operation namespace.
pub(crate) async fn operation_session(tx: &mut Tx<'_>, uid: i64, epoch: i64) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT coalesce(economic_session,epoch) FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE")
        .bind(uid).bind(epoch).fetch_one(&mut **tx).await
}

#[cfg(test)]
async fn handle(pool: &PgPool, uid: i64, session: &str, msg: u32, packet: u32, body: &[u8])
    -> Result<Option<Frames>, sqlx::Error> {
    handle_session(pool, uid, session, msg, packet, body, "").await
}

pub async fn handle_session(
    pool: &PgPool,
    uid: i64,
    session: &str,
    msg: u32,
    packet: u32,
    body: &[u8],
    resource: &str,
) -> Result<Option<Frames>, sqlx::Error> {
    if matches!(msg,2585|2587){return blessing::handle(pool,uid,session,msg,packet,body).await.map(Some)}
    if matches!(
        msg,
        1959 | 1985 | 2101 | 2121 | 2131 | 2133 | 2135 | 2151 | 2309 | 2635 | 2637 | 3001 | 4519
    ) {
        return shop::gifts::handle(pool, uid, session, msg, packet, body, resource).await;
    }
    if matches!(msg, 1675 | 1677) {
        return shop::handle(pool, uid, session, msg, packet, body)
            .await
            .map(Some);
    }
    if matches!(msg, 1401 | 1403 | 1405 | 4539) {
        return pages::read(pool, uid, msg, packet, body).await.map(Some);
    }
    if !matches!(msg, 1121 | 1125) {
        return Ok(None);
    }
    let mut tx = pool.begin().await?;
    if msg == 1121 {
        let _: GetMailsReq = decode(body)?;
        let mails = mail_batch::visible(inbox(&mut tx, uid, None).await?)
            .into_iter()
            .map(|m| m.data)
            .collect();
        tx.commit().await?;
        return Ok(Some(vec![(
            1122,
            packet,
            GetMailsRsp { status: OK, mails }.encode_to_vec(),
        )]));
    }
    let request: OperateMailsReq = decode(body)?;
    // Lock only this character; another session/retry cannot spend or claim the
    // same entitlement between snapshot validation, inventory writes and ack.
    let epoch = session
        .parse::<i64>()
        .map_err(|_| invalid("invalid native session epoch"))?;
    let session = operation_session(&mut tx, uid, epoch).await?.to_string();
    // Real IDs start at one. Reserve zero in the existing mail receipt table
    // so a retry of a bounded "claim all" cannot advance into the next page.
    let all_receipt = request.operate_type == CLAIM_ALL && packet != 0;
    if all_receipt {
        let cached: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT reply FROM of_native_econ_collect WHERE uid=$1 AND session=$2 AND packet=$3 AND mail_id=0",
        )
        .bind(uid).bind(&session).bind(i64::from(packet)).fetch_optional(&mut *tx).await?;
        if let Some(bytes) = cached {
            tx.commit().await?;
            return Ok(Some(vec![(1126, packet, bytes)]));
        }
    }
    // Opening a single letter must not fetch every past campaign's attachments.
    let target = matches!(request.operate_type, READ | CLAIM).then_some(request.mail_id);
    let box_ = inbox(&mut tx, uid, target).await?;
    let box_ = if request.operate_type == CLAIM_ALL {
        mail_batch::visible(box_)
    } else {
        box_
    };
    let letter = box_.iter().find(|m| m.data.mail_id == request.mail_id);
    let mut reply = OperateMailsRsp {
        status: OK,
        operate_type: request.operate_type,
        ..Default::default()
    };
    let mut notices = Vec::new();
    match request.operate_type {
        READ | COLLECT | CLAIM if letter.is_none() => reply.status = 422,
        READ => {
            let mut m = letter.unwrap().data.clone();
            if m.mail_state == 0 {
                m.mail_state = if has_reward(&m) { 2 } else { 1 };
            }
            reply.mails.push(m);
        }
        COLLECT => {
            let cached: Option<Vec<u8>> = if packet == 0 {
                None
            } else {
                sqlx::query_scalar("SELECT reply FROM of_native_econ_collect WHERE uid=$1 AND session=$2 AND packet=$3 AND mail_id=$4")
                    .bind(uid).bind(&session).bind(i64::from(packet)).bind(i64::from(request.mail_id)).fetch_optional(&mut *tx).await?
            };
            if let Some(bytes) = cached {
                tx.commit().await?;
                return Ok(Some(vec![(1126, packet, bytes)]));
            }
            let mut m = letter.unwrap().data.clone();
            if !m.collect_status
                && box_.iter().filter(|l| l.data.collect_status).count()
                    >= catalog::get()?.collect_limit
            {
                reply.status = 423;
            } else {
                m.collect_status = !m.collect_status;
                reply.collect_status = m.collect_status;
                reply.mails.push(m);
            }
            if packet != 0 {
                sqlx::query("INSERT INTO of_native_econ_collect VALUES($1,$2,$3,$4,$5)")
                    .bind(uid)
                    .bind(&session)
                    .bind(i64::from(packet))
                    .bind(i64::from(request.mail_id))
                    .bind(reply.encode_to_vec())
                    .execute(&mut *tx)
                    .await?;
            }
        }
        DELETE => {
            let ids: Vec<i64> = box_
                .iter()
                .filter(|l| {
                    !l.data.collect_status
                        && (l.data.mail_state == 3
                            || (l.data.mail_state == 1 && !has_reward(&l.data)))
                })
                .map(|l| i64::from(l.data.mail_id))
                .collect();
            sqlx::query("DELETE FROM of_native_econ_mail WHERE uid=$1 AND mail_id=ANY($2)")
                .bind(uid)
                .bind(&ids)
                .execute(&mut *tx)
                .await?;
            reply.deleted_mail_ids = ids.into_iter().map(|id| id as u32).collect();
        }
        CLAIM | CLAIM_ALL => {
            let candidates: Vec<_> = box_
                .iter()
                .filter(|l| {
                    (request.operate_type == CLAIM_ALL || l.data.mail_id == request.mail_id)
                        && l.data.mail_state != 3
                        && has_reward(&l.data)
                })
                .collect();
            if candidates.is_empty() && request.operate_type == CLAIM {
                reply.status = 421;
            }
            if !candidates.is_empty() {
                match grants::claim(&mut tx, uid, &candidates, &mut reply).await? {
                    Some(post_commit) => notices = post_commit,
                    None => {
                        // Discard any partial batch before returning a business failure.
                        tx.rollback().await?;
                        let failed = OperateMailsRsp {
                            status: if reply.status == 1350 { 1350 } else { 12 },
                            operate_type: request.operate_type,
                            ..Default::default()
                        };
                        return Ok(Some(vec![(1126, packet, failed.encode_to_vec())]));
                    }
                }
            }
        }
        _ => reply.status = 3,
    }
    let size = reply.encoded_len();
    if size > crate::wire::MAX_BODY || notices.iter().any(|f| f.2.len() > crate::wire::MAX_BODY)
        || size + notices.iter().map(|f| f.2.len()).sum::<usize>() > mail_batch::OUTBOUND
    {
        tx.rollback().await?;
        let failed=OperateMailsRsp{status:1350,operate_type:request.operate_type,..Default::default()};
        return Ok(Some(vec![(1126,packet,failed.encode_to_vec())]));
    }
    if !reply.mails.is_empty() {
        save(&mut tx, uid, &reply.mails).await?;
    }
    let bytes = reply.encode_to_vec();
    if all_receipt && reply.status == OK && !reply.mails.is_empty() {
        // A verified resume retains its economic session. Receipts from an
        // earlier session cannot be replayed and need not retain large bodies.
        sqlx::query("DELETE FROM of_native_econ_collect WHERE uid=$1 AND mail_id=0 AND session<>$2")
            .bind(uid).bind(&session).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO of_native_econ_collect VALUES($1,$2,$3,0,$4)")
            .bind(uid).bind(&session).bind(i64::from(packet)).bind(&bytes)
            .execute(&mut *tx).await?;
    }
    tx.commit().await?;
    let mut response = vec![(1126, packet, bytes)];
    response.append(&mut notices);
    Ok(Some(response))
}
pub(crate) use shop::ordered_reward;
