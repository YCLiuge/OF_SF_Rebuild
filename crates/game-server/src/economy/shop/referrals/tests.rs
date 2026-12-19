use super::*;
use actions::transaction;
pub(in crate::economy) async fn native_referrals(pool:&PgPool)->Result<(),Box<dyn std::error::Error>>{
    let mut tx=pool.begin().await?;let stamp:i64=sqlx::query_scalar("SELECT floor(extract(epoch FROM transaction_timestamp()))::bigint").fetch_one(&mut *tx).await?;
    let cfg=staged::policy(&mut tx).await?;let r=rules()?;let recall=r.entries.iter().filter(|r|r.kind==10).find_map(|r|r.open(stamp,&cfg,false)).unwrap();
    let mut members=Vec::new();for i in 0..3{
        let name=format!("refer{i}");let id:i64=sqlx::query_scalar("INSERT INTO of_native_players(slot,username,name,name_key,salt,verifier,main_snapshot) VALUES($1,$1,$1,$1,'a','b',decode('','hex')) RETURNING uid").bind(name).fetch_one(&mut *tx).await?;
        let data=if i==0{serde_json::json!({"referral_codes":[[6001,"ABC0123456"],[recall.key,"CDEF123456"]]})}else if i==1{serde_json::json!({"referral_presence":[stamp-16*86400,0],"referral_codes":[[6001,"ABCDEF1234"]]})}else{Value::Null};
        let mut seed=serde_json::json!({"mails":[],"items":[],"instances":[]});if let Some(m)=data.as_object(){for (k,v) in m{seed[k]=v.clone()}}
        crate::economy::seed_role(&mut tx,id,&seed).await?;members.push(id);
    }tx.commit().await?;
    let [owner,guest,new]:[i64;3]=members.try_into().unwrap();
    let login=super::super::offer_login(pool,guest,0,"","").await?;
    assert_eq!(login.iter().filter(|p|p.0==4510).count(),2);
    let new_login=super::super::offer_login(pool,new,0,"","").await?;
    assert_eq!(new_login.iter().filter(|p|p.0==4510).count(),1);
    let q=|code:&str|pb::InviteCodeUseReq{code:code.into()}.encode_to_vec();
    let prize=|id,goal|pb::ActivityInviteRewardClaimReq{activity_id:id,condition_id:goal}.encode_to_vec();
    for (msg, code, status) in [(2254, " ABC0123456 ", 1515), (4513, "cdef123456", 1515),
                                (2254, "INVALID", 1512), (4513, "INVALID", 1512)] {
        let (frames, notify) = transaction(pool,owner,0,msg,1,&q(code)).await?;
        assert_eq!(frames.len(), 1);
        assert!(notify.is_none());
        assert_eq!(frames[0].0, msg+1);
        let reply = pb::InviteCodeUseRsp::decode(frames[0].2.as_slice())?;
        assert_eq!(reply.status, status);
        assert!(reply.rewards.is_empty());
    }
    let call_a=q("abcdef1234");let call_b=q(" abc0123456 ");
    let (a,b)=tokio::join!(transaction(pool,owner,0,2254,2,&call_a),transaction(pool,guest,0,2254,2,&call_b));
    for done in [a?,b?]{assert_eq!(pb::InviteCodeUseRsp::decode(done.0.last().unwrap().2.as_slice())?.status,OK);assert!(done.1.is_some());}
    let replay=transaction(pool,guest,0,2254,2,&call_b).await?.0;assert_eq!(replay.len(),1);assert_eq!(pb::InviteCodeUseRsp::decode(replay[0].2.as_slice())?.rewards.len(),3);
    let stale=transaction(pool,guest,0,2254,3,&call_b).await?.0;assert_eq!(pb::InviteCodeUseRsp::decode(stale[0].2.as_slice())?.status,1511);
    let pre=transaction(pool,owner,0,2252,4,&prize(6001,80601002)).await?.0;assert_eq!(pb::ActivityInviteRewardClaimRsp::decode(pre.last().unwrap().2.as_slice())?.status,1514);
    let first=transaction(pool,owner,0,2252,4,&prize(6001,80601001)).await?.0;assert_eq!(pb::ActivityInviteRewardClaimRsp::decode(first.last().unwrap().2.as_slice())?.status,OK);
    let denied=transaction(pool,new,0,4513,5,&q("CDEF123456")).await?.0;assert_eq!(pb::RecallCodeUseRsp::decode(denied.last().unwrap().2.as_slice())?.status,1510);
    let bound=transaction(pool,guest,0,4513,5,&q("CDEF123456")).await?.0;assert_eq!(pb::RecallCodeUseRsp::decode(bound.last().unwrap().2.as_slice())?.rewards.len(),2);
    let paid=transaction(pool,owner,0,4511,6,&prize(recall.row.id,80509001)).await?.0;assert_eq!(pb::ActivityRecallRewardClaimRsp::decode(paid.last().unwrap().2.as_slice())?.status,OK);
    let paid=transaction(pool,owner,0,4511,7,&prize(recall.row.id,80509001)).await?.0;assert_eq!(pb::ActivityRecallRewardClaimRsp::decode(paid.last().unwrap().2.as_slice())?.status,1513);
    let days:i64=sqlx::query_scalar("SELECT count(*) FROM of_native_referral_days WHERE guest=$1 AND event=$2").bind(guest).bind(recall.key).fetch_one(pool).await?;assert_eq!(days,1);Ok(())
}
