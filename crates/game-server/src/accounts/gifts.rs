use super::{digest,Failure,Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD,Engine};
use hmac::{Hmac,Mac};
use serde::Deserialize;
use serde_json::{json,Value};
use sha2::Sha256;
use sqlx::{PgPool,Row};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    ticket: String,
    shop: u32,
    grid: u32,
    #[serde(default)]
    pool: u32,
    request_id: String,
}
fn ticket_char(b:u8)->bool{b.is_ascii_alphanumeric() || b==b'-' || b==b'_'}
const AUTH:Failure=Failure(401,"gift_login_required");

pub(crate) async fn claim(db:&PgPool,scene:&crate::scene::Scene,body:Value)->Result<(u16,Value)>{
    let q:Claim=serde_json::from_value(body).map_err(|_|Failure(400,"invalid_request"))?;
    if q.ticket.len()!=47 || !q.ticket.starts_with("ofg_") || !q.ticket[4..].bytes().all(ticket_char){return Err(AUTH)}
    if q.shop==0 || q.grid==0 || !(16..=100).contains(&q.request_id.len()) || !q.request_id.bytes().all(ticket_char){return Err(Failure(400,"invalid_request"))}
    let digest=digest(&q.ticket);
    let mut tx=db.begin().await?;
    // The same lock order as password rotation and inventory transactions.
    let owner=sqlx::query("SELECT p.uid,p.last_join FROM of_native_players p JOIN of_native_tickets t USING(uid)
        WHERE t.digest=$1 AND t.kind='gift' AND t.expires>clock_timestamp() FOR NO KEY UPDATE OF p")
        .bind(&digest).fetch_optional(&mut *tx).await?.ok_or(AUTH)?;
    let uid:i64=owner.get("uid");
    let exists=scene.online_peer(uid as u32).is_some() || owner.get::<i64,_>("last_join")>0;
    let ttl:Option<i32>=sqlx::query_scalar("SELECT greatest(0,ceil(extract(epoch FROM expires-clock_timestamp())))::int
        FROM of_native_tickets WHERE digest=$1 AND kind='gift' AND expires>clock_timestamp() FOR UPDATE").bind(&digest).fetch_optional(&mut *tx).await?;
    let ttl=ttl.ok_or(AUTH)?;
    if !exists {return Err(Failure(409,"gift_character_required"))}
    let mut mac=Hmac::<Sha256>::new_from_slice(q.ticket.as_bytes()).expect("HMAC accepts arbitrary key length");
    mac.update(b"gift-next/");mac.update(q.request_id.as_bytes());
    let successor=format!("ofg_{}",URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()));
    let product=(q.request_id.clone(),i64::from(q.shop),i64::from(q.grid),i64::from(q.pool));
    let prior:Option<(String,i64,i64,i64)>=sqlx::query_as("SELECT request,shop,grid,pool FROM of_native_gift_ticket_uses WHERE ticket=$1")
        .bind(&digest).fetch_optional(&mut *tx).await?;
    let mut frames=Vec::new();
    if let Some(prior)=prior{
        if prior!=product{return Err(Failure(409,"gift_ticket_used"))}
    }else{
        frames=crate::economy::http_delivery(&mut tx,uid,q.shop,q.grid,q.pool,&q.request_id).await?.ok_or(Failure(409,"gift_unavailable"))?;
        sqlx::query("INSERT INTO of_native_gift_ticket_uses VALUES($1,$2,$3,$4,$5)").bind(&digest).bind(product.0).bind(product.1).bind(product.2).bind(product.3).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO of_native_tickets(digest,uid,kind,expires) SELECT $2,uid,'gift',expires FROM of_native_tickets WHERE digest=$1")
            .bind(&digest).bind(super::digest(&successor)).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    if let Some(peer)=scene.online_peer(uid as u32){
        for (id,no,body) in frames{if peer.send(id,no,body.into()).is_err(){break}}
    }
    Ok((200,json!({"ok":true,"claimed":true,"gift_ticket":successor,"gift_expires_in":ttl})))
}
