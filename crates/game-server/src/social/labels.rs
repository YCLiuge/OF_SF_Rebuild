use super::*;
use anyhow::Context;
use serde_json::Value;
use std::{collections::HashMap,path::Path};
use std::sync::OnceLock;
static REFRESH_HOUR:OnceLock<i32>=OnceLock::new();
pub(super) fn refresh_hour()->i32{*REFRESH_HOUR.get().unwrap_or(&5)}

pub struct SocialRules{
    pub(super) apply_cap:i64,
    stages:Vec<(i64,u32)>,
    label_levels:HashMap<(u32,u32),u32>,
    gift_limit:u32,gift_daily:u32,gift_level:u32,gifts:HashMap<u32,u32>,
}
impl SocialRules{
    pub fn load(root:&Path)->Result<Self>{
        let load=|name:&str|->Result<Value>{Ok(serde_json::from_slice(&std::fs::read(root.join("data").join(name))?)?)};
        let global=load("GlobalConfig.json")?;
        let cfg=|name:&str|->Result<i64>{
            let row=global["config"]["datas"].as_array().context("GlobalConfig.config")?.iter().find(|v|v["key"]==name).context("missing social limit")?;
            Ok(row["values"][0].as_str().context("invalid social limit")?.parse()?)
        };
        let apply_cap=cfg("Player_Friend_Apply_Count")?;
        let floor=u32::try_from(cfg("IntimacyLevelUnLockTag")?)?;
        let data=load("Intimacy.json")?;
        let stages=data["intimacy_stage"]["datas"].as_array().context("Intimacy.intimacy_stage")?.iter().map(|r|
            (r["intimacy_condition_value"].as_i64().unwrap_or(0),r["intimacy_level"].as_u64().unwrap_or(0) as u32)).collect();
        let mut label_levels=HashMap::<(u32,u32),u32>::new();
        for r in data["intimacy_label"]["datas"].as_array().context("Intimacy.intimacy_label")?{
            for (kind,field) in [(2,"label_text_i_d"),(3,"icon_i_d")]{
                let Some(value)=r[field].as_u64().filter(|x|*x>0) else{continue};
                let level=floor.max(r["intimacy_level"].as_u64().context("invalid label level")? as u32);
                for id in [value,r["i_d"].as_u64().context("invalid label id")?]{
                    label_levels.entry((kind,id as u32)).and_modify(|old|*old=(*old).min(level)).or_insert(level);
                }
            }
        }
        let _=REFRESH_HOUR.set(i32::try_from(cfg("SystemRefreshTime")?)?);
        let items=load("Item.json")?;
        let gifts=items["item"]["datas"].as_array().context("Item.item")?.iter().filter(|r|r["new_bag_item_tag"].as_i64()==Some(pb::EBagItemTag::IntimacyGift as i64))
            .filter_map(|r|Some((r["i_d"].as_u64()? as u32,r["relate_i_d"].as_u64()? as u32))).collect();
        Ok(Self{apply_cap,stages,label_levels,gifts,gift_limit:u32::try_from(cfg("IntimacyMax")?)?,
            gift_daily:u32::try_from(cfg("IntimacyGiftMaxUseNumber")?)?,gift_level:u32::try_from(cfg("IntimacyLevelUnLockGift")?)?})
    }
    pub(super) async fn gift(&self,pool:&PgPool,p:&Peer,packet:&Packet)->Result<()>{
        use crate::economy::payments::{pay,Receipt};
        let q=pb::UseItemFriendIntimacyReq::decode(packet.body.clone())?;
        let a=i64::from(p.player.uid);let b=i64::from(q.friend_id);
        let mut reply=pb::UseItemFriendIntimacyRsp{status:780,friend_id:q.friend_id,..Default::default()};
        let mut tx=pool.begin().await?;
        let roles:Vec<(i64,i64,i64)>=sqlx::query_as("SELECT uid,epoch,coalesce(economic_session,epoch) FROM of_native_players WHERE uid IN ($1,$2) ORDER BY uid FOR NO KEY UPDATE")
            .bind(a).bind(b).fetch_all(&mut *tx).await?;
        let Some((_,_,session))=roles.iter().find(|(uid,e,_)|*uid==a && *e==p.player.epoch) else{return respond(p,packet,reply)};
        let receipt=Receipt::new(a,*session,packet);
        if let Some(raw)=receipt.prior(&mut tx).await?{return Ok(p.send(2652,packet.packet_id,raw.into())?)}
        let points:Option<i64>=sqlx::query_scalar("SELECT f.intimacy FROM of_native_friends f JOIN of_native_friends r ON r.owner=f.other_uid AND r.other_uid=f.owner WHERE f.owner=$1 AND f.other_uid=$2 AND f.status=2 AND r.status=2 AND f.owner<>f.other_uid")
            .bind(a).bind(b).fetch_optional(&mut *tx).await?;
        let Some(points)=points else{return respond(p,packet,reply)};
        reply.intimacy=points as u32;
        let (day,used):(String,i32)=sqlx::query_as("WITH d AS (SELECT ((transaction_timestamp() AT TIME ZONE 'Asia/Shanghai')-make_interval(hours=>$2))::date AS day) SELECT d.day::text,coalesce(g.used,0) FROM d LEFT JOIN of_native_friend_gifts g ON g.uid=$1 AND g.gift_day=d.day")
            .bind(a).bind(refresh_hour()).fetch_one(&mut *tx).await?;
        let gain=self.gifts.get(&q.item_id).copied().unwrap_or(0);
        let stage=self.stages.iter().filter(|(min,_)|*min<=points).map(|(_,n)|*n).max().unwrap_or(0);
        reply.status=if gain==0{3}else if reply.intimacy>=self.gift_limit{1665}else if stage<self.gift_level{1724}else if used as u32>=self.gift_daily{1666}else{1};
        if reply.status!=1{return respond(p,packet,reply)}
        let pack=match pay(&mut tx,a,&[(q.item_id,1)].into_iter().collect()).await?{
            Ok(pack)=>pack,Err(status)=>{reply.status=status;return respond(p,packet,reply)}
        };
        reply.intimacy=reply.intimacy.saturating_add(gain).min(self.gift_limit);
        sqlx::query("UPDATE of_native_friends SET intimacy=$3 WHERE (owner=$1 AND other_uid=$2) OR (owner=$2 AND other_uid=$1)")
            .bind(a).bind(b).bind(i64::from(reply.intimacy)).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO of_native_friend_gifts VALUES($1,$2::text::date,$3) ON CONFLICT(uid) DO UPDATE SET gift_day=EXCLUDED.gift_day,used=EXCLUDED.used")
            .bind(a).bind(&day).bind(used+1).execute(&mut *tx).await?;
        let raw=reply.encode_to_vec();receipt.save(&mut tx,&raw).await?;tx.commit().await?;
        p.send(2652,packet.packet_id,raw.into())?;
        p.send(1400,0,pack.encode_to_vec().into())?;
        Ok(p.send(2658,0,pb::IntimacyGiftDayCountNotice{status:1,count:(used+1) as u32}.encode_to_vec().into())?)
    }
    pub(super) async fn update(&self,pool:&PgPool,owner:u32,req:pb::SetFriendExtInfoReq)->Result<pb::SetFriendExtInfoRsp>{
        let fail=|status|pb::SetFriendExtInfoRsp{status,..Default::default()};
        let a=i64::from(owner);let b=i64::from(req.player_id);
        let mut tx=pool.begin().await?;
        let edge:Option<i64>=sqlx::query_scalar("SELECT f.intimacy FROM of_native_friends f JOIN of_native_friends r ON r.owner=f.other_uid AND r.other_uid=f.owner AND r.status=2 WHERE f.owner=$1 AND f.other_uid=$2 AND f.status=2 FOR UPDATE OF f")
            .bind(a).bind(b).fetch_optional(&mut *tx).await?;
        let Some(points)=edge else{return Ok(fail(780))};
        if req.data.is_empty()||req.data.len()>3{return Ok(fail(3))}
        let level=self.stages.iter().filter(|(min,_)|points>=*min).map(|(_,l)|*l).max().unwrap_or(0);
        let mut alias=None;let mut tag=None;let mut background=None;
        for f in &req.data{
            match f.r#type{
                1 if alias.is_none() && f.int_value==0 && f.value.chars().count()<=64 && !f.value.chars().any(char::is_control)=>alias=Some(f.value.as_str()),
                kind @ (2|3) if f.value.is_empty()=>{
                    let target=if kind==2{&mut tag}else{&mut background};
                    if target.is_some(){return Ok(fail(3))}
                    if f.int_value>0{
                        let Some(required)=self.label_levels.get(&(kind,f.int_value)) else{return Ok(fail(pb::StatusCode::CfgNotFound as i32))};
                        if level<*required{return Ok(fail(1724))}
                    }
                    *target=Some(i64::from(f.int_value));
                }
                _=>return Ok(fail(3))
            }
        }
        sqlx::query("UPDATE of_native_friends SET alias=coalesce($3,alias),tag=coalesce($4,tag),background=coalesce($5,background) WHERE owner=$1 AND other_uid=$2")
            .bind(a).bind(b).bind(alias).bind(tag).bind(background).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(pb::SetFriendExtInfoRsp{status:1,player_id:req.player_id,data:req.data})
    }
}
