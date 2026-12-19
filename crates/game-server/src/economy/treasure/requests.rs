use super::*;
use crate::{economy::{decode,grants,operation_session,payments::Receipt,shop,Frames},network::Peer,proto as pb,scene::Scene,wire::Packet};
use prost::Message;
use rand::Rng;
use sqlx::{Acquire,PgPool};
async fn instance(tx:&mut Tx<'_>,uid:i64,id:u32)->Result<Option<ItemDetail>,sqlx::Error>{
    let raw:Option<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND instance AND item_key=$2").bind(uid).bind(i64::from(id)).fetch_optional(&mut **tx).await?;raw.as_deref().map(decode).transpose()
}
async fn dig(tx:&mut Tx<'_>,uid:i64,scene:&Scene,p:&Peer,q:pb::TreasureDigReq,r:&mut pb::TreasureDigRsp,out:&mut Frames)->Result<i32,sqlx::Error>{
    let Some(m)=instance(tx,uid,q.treasure_id).await?.and_then(|d|d.main_item)else{return Ok(13)};
    let Some(Item::Treasure(t))=m.item else{return Ok(13)};
    if t.item_id!=m.item_id||!matches!(t.item_id,5070001|5070002)||scene.location(p).is_none_or(|k|k.0!=t.scene_id)||scene.dungeon(p).is_some()||p.room_team()!=0{return Ok(3)}
    let Some(&(x,z,size))=CELLS.get().and_then(|c|c.get(&(t.scene_id,t.gather_point_index,t.life_gather_point_index)))else{return Ok(3)};
    let Some(actor)=scene.actor_snapshot(p).and_then(|a|a.team).and_then(|s|s.char1)else{return Ok(3)};
    let pos=actor.pos.unwrap_or_default();if !(x-size..=x+2.*size).contains(&(f64::from(pos.x)/100.))||!(z-size..=z+2.*size).contains(&(f64::from(pos.z)/100.)){return Ok(3)}
    let key=actor.character_appearance.map_or(0,|a|a.shovel_instance_id);if actor.is_dead||key==0{return Ok(13)}
    let Some(tool)=instance(tx,uid,key).await?.and_then(|d|d.main_item)else{return Ok(13)};
    let Some(Item::Weapon(w))=tool.item else{return Ok(13)};let Some(&(template,rate))=archaeology::get()?.shovels.get(&w.weapon_id)else{return Ok(13)};
    if template!=tool.item_id||w.durability==0{return Ok(13)}
    let level:i32=sqlx::query_scalar("SELECT level FROM of_native_players WHERE uid=$1").bind(uid).fetch_one(&mut **tx).await?;
    let success=OsRng.gen_range(1..=1000)<=rate;let pools:&[u32]=match(t.item_id,success){(_,false)=>&[7000010],(5070001,true)=>&[7000030,7000040,7000050,7000060],_=>&[7000080,7000090,7000100]};
    let Some(prize)=shop::dig_reward(level as u32,*pools.choose(&mut OsRng).unwrap())?else{return Ok(12)};
    let (items,notices)=match grants::activity_rewards(tx,uid,&[prize]).await?{Ok(v)=>v,Err(s)=>return Ok(s)};
    sqlx::query("WITH del AS (DELETE FROM of_native_econ_items WHERE uid=$1 AND instance AND item_key=$2) INSERT INTO of_native_econ_removed VALUES($1,true,$2) ON CONFLICT DO NOTHING").bind(uid).bind(i64::from(q.treasure_id)).execute(&mut **tx).await?;
    r.treasure_id=q.treasure_id;r.success=success;r.rewards=items;out.extend(notices);Ok(1)
}
pub(crate) async fn treasure_request(db:&PgPool,scene:&Scene,p:&Peer,q:&Packet)->Result<Frames,sqlx::Error>{
    let uid=i64::from(p.player.uid);let mut tx=db.begin().await?;let session=operation_session(&mut tx,uid,p.player.epoch).await?;
    if q.msg_id==4523{let _:pb::TreasureIllustrationInfoReq=decode(&q.body)?;let r=archaeology::info(&mut tx,uid).await?;tx.commit().await?;return Ok(vec![(4524,q.packet_id,r.encode_to_vec())])}
    let receipt=Receipt::new(uid,session,q);if let Some(raw)=receipt.prior(&mut tx).await?{tx.commit().await?;return Ok(vec![(q.msg_id+1,q.packet_id,raw)])}
    let mut out=vec![];let mut sp=tx.begin().await?;
    let (status,raw)=match q.msg_id{
        4521=>{let mut r=pb::TreasureDigRsp::default();r.status=dig(&mut sp,uid,scene,p,decode(&q.body)?,&mut r,&mut out).await?;(r.status,r.encode_to_vec())}
        4525=>{let mut r=pb::TreasureIllustrationRewardRsp::default();r.status=archaeology::claim(&mut sp,uid,decode(&q.body)?,&mut r,&mut out).await?;(r.status,r.encode_to_vec())}
        4527=>{let mut r=pb::GetTreasureAchieveRewardRsp::default();r.status=archaeology::milestone(&mut sp,uid,decode(&q.body)?,&mut r,&mut out).await?;(r.status,r.encode_to_vec())}
        _=>return Err(invalid("unknown archaeology message"))
    };
    if status==1{receipt.save(&mut sp,&raw).await?;sp.commit().await?;}else{sp.rollback().await?;out.clear();}tx.commit().await?;out.push((q.msg_id+1,q.packet_id,raw));Ok(out)
}
