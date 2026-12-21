//! National-client recovery clocks and paid refills. Every debit, timer and
//! purchase counter shares the same transaction and per-role ownership fence.
use super::{catalog, decode, grants::delta, invalid, operation_session, payments::Receipt, settle::Trade, Tx};
use crate::{network::Peer, proto as pb, wire::Packet};
use prost::Message;
use serde_json::Value;
use sqlx::PgPool;
use std::{collections::BTreeMap, sync::{atomic::Ordering, OnceLock}, time::{SystemTime, UNIX_EPOCH}};

mod energy;
pub(crate) use energy::refresh as refresh_energy;

type Offer = (u32, i64, i64);
struct Config {
    caps: BTreeMap<i32, [i64; 2]>,
    offers: [Vec<Offer>; 2],
    refresh_hour: i64,
    vitality_interval: i64,
    coin_interval: i64,
    coin_max: i64,
    coin_initial: i64,
    coin_offer: Offer,
}
static CONFIG: OnceLock<Config> = OnceLock::new();
fn config() -> Result<&'static Config, sqlx::Error> {
    CONFIG.get().ok_or_else(|| invalid("recovery catalog missing"))
}
pub(super) fn configure(globals: &Value, levels: &Value) -> Result<(), sqlx::Error> {
    let rows = globals["config"]["datas"].as_array().ok_or_else(|| invalid("GlobalConfig.config"))?;
    let values = |key: &str| -> Result<Vec<&str>, sqlx::Error> {
        rows.iter().find(|r|r["key"]==key).and_then(|r|r["values"].as_array())
            .ok_or_else(||invalid(key))?.iter().map(|v|v.as_str().ok_or_else(||invalid(key))).collect()
    };
    let number = |s: &str| s.parse::<i64>().map_err(|_|invalid("invalid recovery number"));
    let scalar = |key: &str| -> Result<i64,sqlx::Error> { number(values(key)?.first().ok_or_else(||invalid(key))?) };
    let offer = |fields: &[&str]| -> Result<Offer,sqlx::Error> {
        let [item, price, units]=fields else{return Err(invalid("recovery offer requires three values"))};
        let item=u32::try_from(number(item)?).map_err(|_|invalid("recovery currency"))?;
        let (price,units)=(number(price)?,number(units)?);
        if item==0 || price<=0 || units<=0{return Err(invalid("invalid recovery offer"))}
        Ok((item,price,units))
    };
    let options = |key| -> Result<Vec<Offer>,sqlx::Error>{
        values(key)?.into_iter().map(|s|offer(&s.split(':').collect::<Vec<_>>())).collect()
    };
    let mut caps=BTreeMap::new();
    for row in levels["player_level"]["datas"].as_array().ok_or_else(||invalid("Level.player_level"))? {
        if let Some(l)=row["i_d"].as_i64(){caps.insert(l as i32,[row["player_vitality"].as_i64().unwrap_or(0),row["player_energy"].as_i64().unwrap_or(0)]);}
    }
    let cfg=Config{caps,offers:[options("Player_Vitality_Buy_Times")?,options("Player_Energy_Buy_Times")?],
        refresh_hour:scalar("SystemRefreshTime")?,vitality_interval:scalar("Player_Recover_Vitality_Second")?,
        coin_interval:scalar("GameCoinTimeRecover")?,coin_max:scalar("GameCoinMax")?,coin_initial:scalar("GameCoinIni")?,coin_offer:offer(&values("GameCoinBuy")?)?};
    if !(0..24).contains(&cfg.refresh_hour) {return Err(invalid("invalid daily reset hour"))}
    if cfg.coin_interval<=0 || cfg.vitality_interval<=0 {return Err(invalid("invalid recovery interval"))}
    let _=CONFIG.set(cfg);
    Ok(())
}
pub(super) fn now() -> i64 {SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64}

pub(super) async fn value(tx:&mut Tx<'_>,uid:i64,kind:&str,key:&str)->Result<Option<String>,sqlx::Error>{
    sqlx::query_scalar("SELECT value FROM of_native_recovery WHERE uid=$1 AND kind=$2 AND key=$3")
        .bind(uid).bind(kind).bind(key).fetch_optional(&mut **tx).await
}
pub(super) async fn put(tx:&mut Tx<'_>,uid:i64,kind:&str,key:&str,v:String)->Result<(),sqlx::Error>{
    sqlx::query("INSERT INTO of_native_recovery VALUES($1,$2,$3,$4)
        ON CONFLICT(uid,kind,key) DO UPDATE SET value=excluded.value WHERE of_native_recovery.value<>excluded.value")
        .bind(uid).bind(kind).bind(key).bind(v).execute(&mut **tx).await?;
    Ok(())
}
fn clock(item:u32)->(&'static str,&'static str){
    if item==10 {("recovery_clock","vitality")} else {("pc_daily_wallet","last_coin")}
}
async fn cap(tx:&mut Tx<'_>,uid:i64,item:u32)->Result<i64,sqlx::Error>{
    let cfg=config()?;
    if item==117{return Ok(cfg.coin_max)}
    let level=sqlx::query_scalar::<_,i32>("SELECT level FROM of_native_players WHERE uid=$1").bind(uid).fetch_one(&mut **tx).await?;
    Ok(cfg.caps.get(&level).map_or(0,|v|v[usize::from(item==11)]))
}
/// Runs only for inventory mutations including a regenerating resource.
pub(crate) async fn note(tx:&mut Tx<'_>,uid:i64,items:&[pb::ItemDetail])->Result<(),sqlx::Error>{
    for detail in items {
        let Some(m)=detail.main_item.as_ref().filter(|m|matches!(m.item_id,10|117)) else{continue};
        let Some(pb::item_info::Item::BaseItem(b))=&m.item else{continue};
        let max=cap(tx,uid,m.item_id).await?;
        if max==0{continue}
        let (kind,key)=clock(m.item_id);
        if b.num>=max{
            sqlx::query("DELETE FROM of_native_recovery WHERE uid=$1 AND kind=$2 AND key=$3")
                .bind(uid).bind(kind).bind(key).execute(&mut **tx).await?;
        }else{
            sqlx::query("INSERT INTO of_native_recovery VALUES($1,$2,$3,$4)
                ON CONFLICT(uid,kind,key) DO UPDATE SET value=excluded.value WHERE of_native_recovery.value='0'")
                .bind(uid).bind(kind).bind(key).bind(now().to_string()).execute(&mut **tx).await?;
        }
    }
    Ok(())
}
/// A missing legacy anchor starts now. Balances above the natural cap are preserved.
async fn settle(tx:&mut Tx<'_>,uid:i64,item:u32)->Result<(i64,Option<pb::PackNotice>),sqlx::Error>{
    let cfg=config()?;
    let stamp=now();
    let interval=if item==10{cfg.vitality_interval}else{cfg.coin_interval};
    let max=cap(tx,uid,item).await?;
    let mut trade=Trade::load_raw(tx,uid,&[i64::from(item)]).await?;
    let missing=trade.current(item).is_none();
    if max<=0 || (missing && item==10){return Ok((stamp+interval,None))}
    let (kind,key)=clock(item);
    let saved=value(tx,uid,kind,key).await?.and_then(|s|s.parse::<i64>().ok()).unwrap_or(0);
    let held=if missing{cfg.coin_initial}else{trade.balance(item)};
    let anchor=if saved==0{stamp}else{saved};
    let units=((stamp.saturating_sub(anchor)).max(0)/interval).min(max.saturating_sub(held).max(0));
    let pack=if missing || units>0{
        trade.change(item,if missing{held+units}else{units}).map_err(|_|invalid("invalid recovery inventory"))?;
        Some(trade.save(tx,uid).await?)
    }else{None};
    let next=if held+units>=max{
        if saved!=0 && pack.is_none(){
            sqlx::query("DELETE FROM of_native_recovery WHERE uid=$1 AND kind=$2 AND key=$3").bind(uid).bind(kind).bind(key).execute(&mut **tx).await?;
        }
        stamp+interval
    }else{
        let last=anchor.saturating_add(units*interval);
        if last!=saved{put(tx,uid,kind,key,last.to_string()).await?}
        last.saturating_add(interval)
    };
    Ok((next,pack))
}
pub(super) async fn settle_vitality(tx:&mut Tx<'_>,uid:i64)->Result<(),sqlx::Error>{settle(tx,uid,10).await.map(|_|())}
pub(crate) async fn on_login(pool:&PgPool,p:&Peer,fresh_inventory:bool)->anyhow::Result<()>{
    let uid=i64::from(p.player.uid);
    let mut tx=pool.begin().await?;
    operation_session(&mut tx,uid,p.player.epoch).await?;
    // Profile entry sends one authoritative inventory after this transaction.
    let cycle=energy::Cycle::current()?;
    energy::settle(&mut tx,uid,cycle).await?;
    let (next,pack)=if fresh_inventory {
        // A starter can remain untouched for days. Refresh its BP marker even
        // when the bundled balances need no timed regeneration.
        (now()+config()?.coin_interval,None)
    } else {
        settle_vitality(&mut tx,uid).await?;
        settle(&mut tx,uid,117).await?
    };
    tx.commit().await?;
    cycle.arm(p);
    p.coin_check_after.store(next,Ordering::Relaxed);
    if let Some(pack)=pack{p.send(1400,0,pack.encode_to_vec().into())?}
    Ok(())
}
pub(crate) async fn heartbeat(pool:&PgPool,p:&Peer)->anyhow::Result<()>{
    if now()<p.coin_check_after.load(Ordering::Relaxed){return Ok(())}
    let uid=i64::from(p.player.uid);
    let mut tx=pool.begin().await?;
    operation_session(&mut tx,uid,p.player.epoch).await?;
    let (next,pack)=settle(&mut tx,uid,117).await?;
    tx.commit().await?;
    p.coin_check_after.store(next,Ordering::Relaxed);
    if let Some(pack)=pack{p.send(1400,0,pack.encode_to_vec().into())?}
    Ok(())
}
struct Reply{bytes:Vec<u8>,pack:Option<pb::PackNotice>,paid:bool}
async fn refill(tx:&mut Tx<'_>,uid:i64,id:u32)->Result<Reply,sqlx::Error>{
    let cfg=config()?;
    let energy=id==1051 || id==1053;
    let buying=id==1053 || id==1623;
    let item=if energy{11}else{10};
    let key=if energy{"energy"}else{"vitality"};
    if !energy{settle_vitality(tx,uid).await?}
    let day:String=sqlx::query_scalar("SELECT to_char((transaction_timestamp() AT TIME ZONE 'Asia/Shanghai')-$1::bigint*interval '1 hour','YYYY-MM-DD')")
        .bind(cfg.refresh_hour).fetch_one(&mut **tx).await?;
    let raw=value(tx,uid,"recovery_buy",key).await?;
    let count=raw.as_deref().and_then(|s|s.split_once('/')).filter(|(d,_)|*d==day).and_then(|(_,s)|s.parse::<u32>().ok()).unwrap_or(0);
    let offer=cfg.offers[usize::from(energy)].get(count as usize).copied();
    let currency=offer.map_or(0,|o|o.0);
    let mut trade=Trade::load_raw(tx,uid,&[i64::from(item),i64::from(currency)]).await?;
    let template=catalog::get()?.items.get(&item).ok_or_else(||invalid("recovery item"))?;
    let mut current=trade.current(item).cloned().unwrap_or_else(||delta(item,0,template.tag,template.quality));
    let mut pack=None;
    let mut paid=false;
    let mut status=1;
    if !matches!(current.main_item.as_ref().and_then(|m|m.item.as_ref()),Some(pb::item_info::Item::BaseItem(_))){status=12}
    if buying && status==1{
        let max=cap(tx,uid,item).await?;
        let held=trade.balance(item);
        status=match offer{
            _ if max<=0 || cfg.offers[usize::from(energy)].is_empty()=>12,
            None=>if energy{865}else{1361},
            Some(_) if held>=max=>if energy{2}else{1360},
            Some((money,_,_)) if money==item=>12,
            Some((_,cost,_)) if trade.balance(currency)<cost=>13,
            Some((_,cost,amount))=>{
                trade.change(currency,-cost).map_err(|_|invalid("recovery currency type"))?;
                trade.change(item,amount.min(max-held)).map_err(|_|invalid("recovery inventory type"))?;
                let wallet=trade.current(currency).unwrap().clone();
                current=trade.current(item).unwrap().clone();
                trade.save(tx,uid).await?;
                put(tx,uid,"recovery_buy",key,format!("{day}/{}",count+1)).await?;
                pack=Some(pb::PackNotice{status:1,items:vec![wallet,current.clone()],..Default::default()});
                paid=true;
                1
            }
        };
    }
    // These three original replies use the same wire fields for status, count and item.
    let bytes=if id==1051{pb::PlayerEnergyInfoRsp{status,energy_buy_num:count,energy_item:(status==1).then_some(current)}.encode_to_vec()}
        else{pb::PlayerVitalityRsp{status,vitality_buy_num:count+u32::from(paid),items:if status==1{vec![current]}else{vec![]}}.encode_to_vec()};
    Ok(Reply{bytes,pack,paid})
}
async fn buy_coins(tx:&mut Tx<'_>,uid:i64,count:u32)->Result<Reply,sqlx::Error>{
    let cfg=config()?;
    let (currency,price,units)=cfg.coin_offer;
    let mut trade=Trade::load_raw(tx,uid,&[i64::from(currency),117]).await?;
    let left=cfg.coin_max-trade.balance(117);
    let mut rsp=pb::BuyGameCoinRsp::default();
    let mut pack=None;
    rsp.status=if count==0{3}else if left<=0{2}else{
        let quantity=i64::from(count).min((left+units-1)/units);
        if trade.balance(currency)<quantity*price{13}else{
            trade.change(currency,-quantity*price).map_err(|_|invalid("coin currency type"))?;
            trade.change(117,left.min(quantity*units)).map_err(|_|invalid("coin inventory type"))?;
            let items=vec![trade.current(currency).unwrap().clone(),trade.current(117).unwrap().clone()];
            rsp.item_details=items.iter().map(|d|pb::ItemDetail{main_item:d.main_item.clone(),..Default::default()}).collect();
            trade.save(tx,uid).await?;
            pack=Some(pb::PackNotice{status:1,items,..Default::default()});1
        }
    };
    Ok(Reply{bytes:rsp.encode_to_vec(),pack,paid:rsp.status==1})
}
pub(crate) async fn handle(db:&PgPool,p:&Peer,req:&Packet)->anyhow::Result<bool>{
    let coins=req.msg_id==2531;
    let count=if coins{decode::<pb::BuyGameCoinReq>(&req.body)?.buy_count}else{
        decode::<pb::PlayerVitalityReq>(&req.body)?;0
    };
    let uid=i64::from(p.player.uid);
    let mut tx=db.begin().await?;
    let session=operation_session(&mut tx,uid,p.player.epoch).await?;
    let receipt=Receipt::new(uid,session,req);
    let buying=matches!(req.msg_id,1053|1623|2531);
    if buying{
        if let Some(raw)=receipt.prior(&mut tx).await?{
            tx.commit().await?;p.send(req.msg_id+1,req.packet_id,raw.into())?;return Ok(true)
        }
    }
    let recovery=if coins && count!=0{Some(settle(&mut tx,uid,117).await?)}else{None};
    let reply=if coins{buy_coins(&mut tx,uid,count).await?}else{refill(&mut tx,uid,req.msg_id).await?};
    if reply.paid{receipt.save(&mut tx,&reply.bytes).await?}
    tx.commit().await?;
    if let Some((next,pack))=recovery{
        p.coin_check_after.store(next,Ordering::Relaxed);
        if let Some(pack)=pack{p.send(1400,0,pack.encode_to_vec().into())?}
    }
    if let Some(pack)=reply.pack{p.send(1400,0,pack.encode_to_vec().into())?}
    p.send(req.msg_id+1,req.packet_id,reply.bytes.into())?;
    Ok(true)
}

pub(crate) async fn potion(tx:&mut Tx<'_>,uid:i64,q:pb::ItemUseReq,packet:u32)->Result<super::Frames,sqlx::Error>{
    let response=|status,items| (1960,packet,pb::ItemUseRsp{status,items,..Default::default()}.encode_to_vec());
    if q.choose_item_id!=0 || q.num==0{return Ok(vec![response(3,vec![])])}
    let rule=&catalog::get()?.items[&q.item_id];
    let item=if rule.tag==32{10}else{11};
    let Some(amount)=rule.related.checked_mul(i64::from(q.num)).filter(|n|*n>0) else{return Ok(vec![response(3,vec![])])};
    let mut trade=Trade::load(tx,uid,&[i64::from(q.item_id),i64::from(item)]).await?;
    if let Err(c)=trade.change(q.item_id,-i64::from(q.num)){return Ok(vec![response(c,vec![])])}
    let gain=match trade.change(item,amount){
        Ok(d)=>d,Err(c)=>return Ok(vec![response(if c==1350{3}else{c},vec![])]),
    };
    let pack=trade.save(tx,uid).await?;
    let mut out=vec![(1400,0,pack.encode_to_vec())];
    out.extend(crate::progress::increment(tx,uid,if item==10{146}else{147},crate::progress::Audience::Newcomer).await?.into_iter().map(|(id,data)|(id,0,data)));
    out.push(response(1,vec![gain]));
    Ok(out)
}
