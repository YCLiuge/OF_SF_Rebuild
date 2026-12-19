use super::*;
use crate::economy::payments::Receipt;

struct Award{keys:Vec<u32>,goods:Goods,system:&'static str}
async fn select(tx:&mut Tx<'_>,uid:i64,q:&pb::ActivityQuestRewardReq,s:&Snapshot,day:u32,reply:&mut pb::ActivityQuestRewardRsp)->Result<Result<Award,i32>,sqlx::Error>{
    let r=rules()?;
    if q.is_progress{
        let Some(t)=r.tiers.iter().find(|t|t.index==q.param) else{return Ok(Err(3))};
        if Trade::load(tx,uid,&[i64::from(t.token)]).await?.balance(t.token)<t.threshold{return Ok(Err(13))}
        reply.is_progress=true;reply.param=q.param;
        if s.mask&(1<<t.index)!=0{return Ok(Err(207))}
        return Ok(Ok(Award{keys:vec![t.index],goods:t.goods.clone(),system:"newcomer_tier"}))
    }
    if !(1..=7).contains(&q.param){
        let Some((i,g))=r.goals.iter().enumerate().find(|(_,g)|g.id==q.param)else{return Ok(Err(3))};
        if g.day>day || s.counts[i]<g.target{return Ok(Err(2))}
        reply.param=q.param;
        if s.claimed.contains(&g.id){return Ok(Err(207))}
        return Ok(Ok(Award{keys:vec![g.id],goods:g.goods.clone(),system:"newcomer_goal"}))
    }
    if q.param>day{return Ok(Err(2))}
    reply.param=q.param;
    let mut goods=Goods::new();let mut keys=vec![];let mut prior=false;
    for (g,&count) in r.goals.iter().zip(&s.counts).filter(|(g,_)|g.day==q.param){
        if s.claimed.contains(&g.id){prior=true;continue}
        if count<g.target{continue}
        keys.push(g.id);
        for &(id,n) in &g.goods{if let Some(x)=goods.iter_mut().find(|x|x.0==id){x.1+=n}else{goods.push((id,n))}}
    }
    if keys.is_empty(){return Ok(Err(if prior{207}else{2}))}
    Ok(Ok(Award{keys,goods,system:"newcomer_goal"}))
}
pub(crate) async fn request(pool:&PgPool,p:&Peer,packet:&Packet)->Result<Frames,sqlx::Error>{
    let q:pb::ActivityQuestRewardReq=decode(&packet.body)?;
    let uid=i64::from(p.player.uid);let mut tx=pool.begin().await?;
    let session=operation_session(&mut tx,uid,p.player.epoch).await?;
    let receipt=Receipt::new(uid,session,packet);
    let response=|raw|(1992,packet.packet_id,raw);
    if let Some(raw)=receipt.prior(&mut tx).await?{tx.commit().await?;return Ok(vec![response(raw)])}
    let stamp:i64=sqlx::query_scalar("SELECT floor(extract(epoch FROM now()))::bigint").fetch_one(&mut *tx).await?;
    let cfg=staged::policy(&mut tx).await?;let mut reply=pb::ActivityQuestRewardRsp::default();let mut out=vec![];let mut committed=None;
    if q.activity_id!=ID{reply.status=2}
    else if let Some(w)=window(stamp,&cfg)?.0{
        let mut s=snapshot(&mut tx,uid).await?;let day=age(&s,w,stamp);
        match select(&mut tx,uid,&q,&s,day,&mut reply).await?{
            Err(code)=>reply.status=code,
            Ok(a)=>match crate::economy::activity_rewards(&mut tx,uid,&a.goods).await?{
                Err(code)=>reply.status=code,
                Ok((items,notices))=>{
                    sqlx::query("INSERT INTO of_native_goal_claims SELECT $1,$2,unnest($3::bigint[])")
                        .bind(uid).bind(a.system).bind(a.keys.iter().copied().map(i64::from).collect::<Vec<_>>()).execute(&mut *tx).await?;
                    if q.is_progress{s.mask|=1<<q.param}else{s.claimed.extend(a.keys)}
                    reply.status=OK;reply.reward_id=s.mask;reply.rewards=items;out.extend(notices);out.extend(frames(&s,Some(w),stamp,&[])?);committed=Some(s.counts);
                }
            }
        }
    }else{reply.status=310}
    let raw=reply.encode_to_vec();if reply.status==OK{receipt.save(&mut tx,&raw).await?;}
    tx.commit().await?;
    if let Some(counts)=committed{*p.newcomer_counts.lock().unwrap()=counts;p.newcomer_next.store(stamp+15,Ordering::Release);}
    out.push(response(raw));Ok(out)
}
