//! Directed friendship state. Mutations lock only the participating roles, in UID order.
use crate::{accounts::name_key,network::Peer,proto as pb,scene::Scene,wire::Packet};
use anyhow::Result;
use prost::Message;
use sqlx::{PgConnection,PgPool,Row,postgres::PgRow};
mod labels;
pub use labels::SocialRules;
pub async fn daily_gifts(pool:&PgPool,uid:i64)->Result<u32,sqlx::Error>{
    let count:Option<i32>=sqlx::query_scalar("SELECT used FROM of_native_friend_gifts WHERE uid=$1 AND gift_day=((now() AT TIME ZONE 'Asia/Shanghai')-make_interval(hours=>$2))::date")
        .bind(uid).bind(labels::refresh_hour()).fetch_optional(pool).await?;
    Ok(count.unwrap_or(0) as u32)
}

fn respond(p:&Peer,req:&Packet,body:impl Message)->Result<()> {
    Ok(p.send(req.msg_id+1,req.packet_id,body.encode_to_vec().into())?)
}

pub(crate) fn brief(row:&PgRow, scene:&Scene, viewer:Option<u32>)->Result<pb::PlayerBriefInfo>{
    let uid=row.get::<i64,_>("uid") as u32;
    let mut info=match row.get::<Option<Vec<u8>>,_>("brief"){
        Some(raw)=>pb::PlayerBriefInfo::decode(raw.as_slice())?,
        None=>pb::PlayerBriefInfo{phone_background:8000,phone_case:7000,account_type:9999,character_id:101001,..Default::default()}
    };
    info.player_id=uid;info.player_label=uid;info.nick_name=row.get("name");
    info.level=row.get::<i32,_>("level") as u32;info.head=row.get::<i64,_>("head") as u32;
    info.create_time=row.get::<i64,_>("registered_at") as u32;info.last_login_time=row.get("last_join");
    info.hide_value=row.get::<i32,_>("hide_value") as u32;
    info.sex=row.get("sex");info.is_online=scene.online_peer(uid).is_some();
    if let Some(v)=row.get::<Option<i64>,_>("phone_case"){info.phone_case=v as u32;}
    if let Some(v)=row.get::<Option<i64>,_>("wallpaper"){info.phone_background=v as u32;}
    if let Some(v)=row.get::<Option<i64>,_>("avatar_frame"){info.avatar_frame=v as u32;}
    if let Some(v)=row.get::<Option<i64>,_>("team_leader_badge"){info.team_leader_badge=v as u32;}
    if let Some(v)=row.get::<Option<Vec<u8>>,_>("party"){info.character_id=pb::Team::decode(v.as_slice())?.char1;}
    if info.hide_value & 1 !=0 {info.account_type=0;}
    info.sign=if viewer==Some(uid)||info.hide_value&2==0{row.get("sign")}else{String::new()};
    info.birthday=if row.get("hide_birthday"){String::new()}else{row.get("birthday")};
    Ok(info)
}
// Avoid fetching password verifiers and full game snapshots for a social lookup.
pub(crate) const FIELDS:&str="p.uid,p.brief,p.name,p.level,p.head,p.registered_at,p.last_join,p.hide_value,p.sex,p.sign,p.birthday,p.hide_birthday,p.phone_case,p.wallpaper,p.avatar_frame,p.team_leader_badge,p.party";

pub(crate) async fn public_briefs(pool:&PgPool,scene:&Scene,ids:&[i64])->Result<std::collections::HashMap<u32,pb::PlayerBriefInfo>>{
    if ids.is_empty(){return Ok(Default::default())}
    let query=format!("SELECT {FIELDS} FROM of_native_players p WHERE uid=ANY($1)");
    let rows=sqlx::query(&query).bind(ids).fetch_all(pool).await?;
    rows.iter().map(|r|{let info=brief(r,scene,None)?;Ok((info.player_id,info))}).collect()
}
async fn search(pool: &PgPool, scene: &Scene, owner: u32, query: &str) -> Result<pb::FriendSearchRsp> {
    let query = query.trim();
    let digest = query.strip_prefix("~ofn1-").filter(|s| {
        s.len() == 64 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
    });
    let (digest, name, label) = if let Some(digest) = digest {
        (Some(hex::decode(digest)?), None, None)
    } else {
        let Some(name) = name_key(query)
            .ok()
            .filter(|_| crate::profile::visible_nickname(query))
        else {
            return Ok(pb::FriendSearchRsp {
                status: pb::StatusCode::BadReq as i32,
                ..Default::default()
            });
        };
        let label = if query.chars().all(|c| c.is_ascii_digit() || ('０'..='９').contains(&c)) {
            name.parse::<u32>().ok().filter(|&n| n != 0)
        } else {
            None
        };
        (None, Some(name), label)
    };
    // During an alias transfer the database can be ahead of the published packet map.
    // Require agreement before returning a numeric match, never expose a private key.
    let key = label.and_then(crate::identities::key_for_public);
    let sql = format!(
        "SELECT {FIELDS},CASE WHEN r.status=3 THEN 3 ELSE coalesce(f.status,0) END AS relationship
         FROM of_native_players p
         LEFT JOIN of_native_friends f ON f.owner=$1 AND f.other_uid=p.uid
         LEFT JOIN of_native_friends r ON r.owner=p.uid AND r.other_uid=$1
         WHERE p.name_digest=$2 OR p.name_key=$3 OR (p.uid=$4 AND coalesce(p.public_label,p.uid)=$5)
         ORDER BY (p.uid=$4 AND coalesce(p.public_label,p.uid)=$5) DESC NULLS LAST LIMIT 1"
    );
    let Some(row) = sqlx::query(&sql)
        .bind(i64::from(owner))
        .bind(digest)
        .bind(name)
        .bind(key.map(i64::from))
        .bind(label.map(i64::from))
        .fetch_optional(pool)
        .await?
    else {
        return Ok(pb::FriendSearchRsp {
            status: pb::StatusCode::PlayerNotFound as i32,
            ..Default::default()
        });
    };
    Ok(pb::FriendSearchRsp {
        status: pb::StatusCode::Ok as i32,
        friend_status: row.get("relationship"),
        data: Some(brief(&row, scene, None)?),
    })
}
async fn roster(pool:&PgPool,scene:&Scene,uid:i64,kind:i32)->Result<pb::FriendRsp>{
    if !(0..=3).contains(&kind){return Ok(pb::FriendRsp{status:3,..Default::default()})}
    let sql=format!("SELECT {FIELDS},f.alias,f.tag,f.intimacy,f.background FROM of_native_friends f JOIN of_native_players p ON p.uid=f.other_uid WHERE owner=$1 AND ($2=0 OR status=$2) ORDER BY p.uid");
    let rows=sqlx::query(&sql).bind(uid).bind(kind).fetch_all(pool).await?;
    let mut info=Vec::with_capacity(rows.len());
    for r in rows{info.push(pb::FriendBriefInfo{info:Some(brief(&r,scene,None)?),alias:r.get("alias"),
        friend_tag:r.get::<i64,_>("tag") as u32,friend_intimacy:r.get::<i64,_>("intimacy") as u32,friend_background:r.get::<i64,_>("background") as u32});}
    Ok(pb::FriendRsp{status:1,info})
}
async fn details(pool:&PgPool,scene:&Scene,uid:u32,other:u32)->Result<pb::OtherPlayerInfoRsp>{
    let sql=format!("SELECT {FIELDS},CASE WHEN r.status=3 THEN 3 ELSE coalesce(f.status,0) END AS relationship,coalesce(f.alias,'') AS alias,coalesce(f.tag,0) AS tag,coalesce(f.intimacy,0) AS intimacy,coalesce(f.background,0) AS background
        FROM of_native_players p LEFT JOIN of_native_friends f ON f.owner=$1 AND f.other_uid=p.uid
        LEFT JOIN of_native_friends r ON r.owner=p.uid AND r.other_uid=$1 WHERE p.uid=$2");
    let Some(r)=sqlx::query(&sql).bind(i64::from(uid)).bind(i64::from(other)).fetch_optional(pool).await? else{
        return Ok(pb::OtherPlayerInfoRsp{status:211,..Default::default()})
    };
    Ok(pb::OtherPlayerInfoRsp{status:1,other_info:Some(brief(&r,scene,Some(uid))?),friend_status:r.get("relationship"),
        alias:r.get("alias"),friend_tag:r.get::<i64,_>("tag") as u32,friend_intimacy:r.get::<i64,_>("intimacy") as u32,
        friend_background:r.get::<i64,_>("background") as u32})
}
async fn set(tx:&mut PgConnection,who:i64,other:i64,status:i32)->Result<()>{
    if status==0{
        sqlx::query("DELETE FROM of_native_friends WHERE owner=$1 AND other_uid=$2").bind(who).bind(other).execute(tx).await?;
    }else{
        sqlx::query("INSERT INTO of_native_friends(owner,other_uid,status) VALUES($1,$2,$3) ON CONFLICT(owner,other_uid) DO UPDATE SET status=EXCLUDED.status")
            .bind(who).bind(other).bind(status).execute(tx).await?;
    }
    Ok(())
}
#[derive(Clone,Copy)]
enum Action{Add,Accept,Decline,Delete,Block,Unblock}
async fn edit(pool:&PgPool,scene:&Scene,p:&Peer,other:u32,action:Action,rules:&SocialRules)->Result<i32>{
    let a=i64::from(p.player.uid);let b=i64::from(other);
    let mut tx=pool.begin().await?;
    let ids:Vec<(i64,i64)>=sqlx::query_as("SELECT uid,epoch FROM of_native_players WHERE uid=ANY($1) ORDER BY uid FOR NO KEY UPDATE")
        .bind([a,b].as_slice()).fetch_all(&mut *tx).await?;
    if !ids.contains(&(a,p.player.epoch)){return Ok(2)}
    if ids.len()!=2{return Ok(match action{Action::Add=>212,Action::Accept|Action::Decline=>789,Action::Delete=>780,_=>3})}
    let rows:Vec<(i64,i32)>=sqlx::query_as("SELECT owner,status FROM of_native_friends WHERE (owner=$1 AND other_uid=$2) OR (owner=$2 AND other_uid=$1)")
        .bind(a).bind(b).fetch_all(&mut *tx).await?;
    let state=|id|rows.iter().find(|(owner,_)|*owner==id).map_or(0,|v|v.1);
    let own=state(a);let reverse=state(b);
    let pair=[own,reverse];
    match action{
        Action::Add if pair.contains(&3)=>return Ok(790),
        Action::Add if pair.contains(&2)=>return Ok(782),
        Action::Add if pair.contains(&1)=>return Ok(791),
        Action::Accept|Action::Decline if own!=1=>return Ok(789),
        Action::Accept if reverse==3=>return Ok(790),
        Action::Delete if own!=2=>return Ok(780),
        _=>{}
    }
    if matches!(action,Action::Add|Action::Accept){
        let (ours,theirs,pending):(i64,i64,i64)=sqlx::query_as("SELECT count(*) FILTER (WHERE owner=$1 AND status=2),count(*) FILTER (WHERE owner=$2 AND status=2),count(*) FILTER (WHERE owner=$2 AND status=1) FROM of_native_friends WHERE owner IN ($1,$2)")
            .bind(a).bind(b).fetch_one(&mut *tx).await?;
        if ours>=500{return Ok(783)}
        if theirs>=500{return Ok(786)}
        if matches!(action,Action::Add)&&pending>=rules.apply_cap{return Ok(784)}
    }
    let mut changes=Vec::new();
    match action{
        Action::Add=>changes.push((b,a,1,2)),
        Action::Accept=>changes.extend([(a,b,2,1),(b,a,2,1)]),
        Action::Decline=>changes.push((a,b,0,3)),
        Action::Delete=>{changes.push((a,b,0,3));if reverse==2{changes.push((b,a,0,3));}},
        Action::Block=>{if matches!(reverse,1|2){changes.push((b,a,0,3));}changes.push((a,b,3,3));},
        Action::Unblock=>if own==3{changes.push((a,b,0,0));}
    }
    for &(who,target,status,_) in &changes{set(&mut tx,who,target,status).await?;}
    if !changes.is_empty(){crate::economy::wishes::friendship(&mut tx,a,b,matches!(action,Action::Accept)).await?;}
    let mut prayer=Vec::new();
    if matches!(action,Action::Accept){
        for uid in [a,b]{if let Some(peer)=scene.online_peer(uid as u32){
            prayer.push((peer,crate::economy::prayer::record(&mut tx,uid,177,&[],1).await?));
        }}
    }
    tx.commit().await?;
    for (who,target,_,kind) in changes{
        if kind==0{continue}
        if let Some(peer)=scene.online_peer(who as u32){
            let notice=pb::FriendHandleNotice{status:1,r#type:kind,target_player_id:target as u32};
            if peer.send(1738,0,notice.encode_to_vec().into()).is_err(){peer.disconnect();}
        }
    }
    for (peer,frames) in prayer{for (id,body) in frames{if peer.send(id,0,body.into()).is_err(){peer.disconnect();break}}}
    Ok(1)
}
async fn privacy(pool:&PgPool,p:&Peer,r:&Packet)->Result<()> {
    let value=match r.msg_id{
        2313=>{pb::ChangeIsHideBirthdayReq::decode(r.body.clone())?;0}
        2317=>pb::ChangeHideTypeReq::decode(r.body.clone())?.hide_type,
        _=>pb::ChangePlayerSexReq::decode(r.body.clone())?.sex,
    };
    if (r.msg_id==2317 && !matches!(value,1|2|4)) || (r.msg_id==1521 && pb::ESexType::try_from(value).is_err()){
        return respond(p,r,pb::ChangeIsHideBirthdayRsp{status:3})
    }
    let uid=i64::from(p.player.uid);
    let mut tx=pool.begin().await?;
    let session:i64=sqlx::query_scalar("SELECT coalesce(economic_session,epoch) FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE")
        .bind(uid).bind(p.player.epoch).fetch_one(&mut *tx).await?;
    let msg=r.msg_id as i32;let packet=i64::from(r.packet_id);
    let prior:Option<i32>=if packet==0{None}else{
        sqlx::query_scalar("SELECT result FROM of_native_privacy_receipts WHERE (owner,session,msg,packet,value)=($1,$2,$3,$4,$5)")
            .bind(uid).bind(session).bind(msg).bind(packet).bind(value).fetch_optional(&mut *tx).await?
    };
    let result=if let Some(previous)=prior{previous}else{
        let result=match msg{
            2313=>{sqlx::query("UPDATE of_native_players SET hide_birthday=NOT hide_birthday WHERE uid=$1").bind(uid).execute(&mut *tx).await?;0}
            2317=>sqlx::query_scalar("UPDATE of_native_players SET hide_value=hide_value # $2 WHERE uid=$1 RETURNING hide_value").bind(uid).bind(value).fetch_one(&mut *tx).await?,
            _=>{sqlx::query("UPDATE of_native_players SET sex=$2 WHERE uid=$1").bind(uid).bind(value).execute(&mut *tx).await?;value}
        };
        if packet!=0 {
            sqlx::query("INSERT INTO of_native_privacy_receipts(owner,session,msg,packet,value,result) VALUES($1,$2,$3,$4,$5,$6)")
                .bind(uid).bind(session).bind(msg).bind(packet).bind(value).bind(result).execute(&mut *tx).await?;
            sqlx::query("DELETE FROM of_native_privacy_receipts WHERE owner=$1 AND seq IN (SELECT seq FROM of_native_privacy_receipts WHERE owner=$1 ORDER BY seq DESC OFFSET 128)")
                .bind(uid).execute(&mut *tx).await?;
        }
        result
    };
    tx.commit().await?;
    match msg{
        2313=>respond(p,r,pb::ChangeIsHideBirthdayRsp{status:1}),
        2317=>respond(p,r,pb::ChangeHideTypeRsp{status:1,hide_value:result as u32}),
        _=>respond(p,r,pb::ChangePlayerSexRsp{status:1,sex:result})
    }
}
pub async fn handle(pool:&PgPool,scene:&Scene,p:&Peer,r:&Packet,rules:&SocialRules)->Result<bool>{
    let body=r.body.clone();let owner=p.player.uid;
    let mutation=match r.msg_id{
        2651=>{rules.gift(pool,p,r).await?;None}
        1781=>{let q=pb::SetFriendExtInfoReq::decode(body)?;respond(p,r,rules.update(pool,owner,q).await?)?;None}
        2313|2317|1521=>{privacy(pool,p,r).await?;None}
        1727=>{let text=pb::FriendSearchReq::decode(body)?.search_args;respond(p,r,search(pool,scene,owner,&text).await?)?;None}
        1739=>{let k=pb::FriendReq::decode(body)?.r#type;respond(p,r,roster(pool,scene,i64::from(owner),k).await?)?;None}
        1965=>{let b=pb::OtherPlayerInfoReq::decode(body)?.player_id;respond(p,r,details(pool,scene,owner,b).await?)?;None}
        1729=>Some((pb::FriendAddReq::decode(body)?.player_id,Action::Add)),
        1731=>Some((pb::FriendDelReq::decode(body)?.player_id,Action::Delete)),
        1733=>{let q=pb::FriendBlackReq::decode(body)?;Some((q.player_id,if q.is_remove{Action::Unblock}else{Action::Block}))}
        1735=>{let q=pb::FriendHandleReq::decode(body)?;Some((q.player_id,if q.is_agree{Action::Accept}else{Action::Decline}))}
        _=>return Ok(false)
    };
    if let Some((b,action))=mutation{respond(p,r,pb::FriendAddRsp{status:edit(pool,scene,p,b,action,rules).await?})?;}
    Ok(true)
}
