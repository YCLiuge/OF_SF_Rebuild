//! Achievement counts and first completion dates commit with the gameplay action.
pub(crate) mod book;
use crate::proto as pb;
use anyhow::{Context,Result};
use prost::Message;
use serde_json::Value;
use sqlx::{Postgres,Transaction};
use std::{collections::{BTreeMap,BTreeSet},path::Path,sync::OnceLock};

struct Rule { id:i64, target:i64, params:Vec<i64>, newcomer:bool, book:bool }
struct Rules { by_event:BTreeMap<u32,Vec<Rule>>, thresholds:BTreeMap<u32,(i64,bool)>, newcomer_open:String }
static RULES:OnceLock<Rules>=OnceLock::new();
pub(crate) fn load(root:&Path)->Result<()>{
    let data=|name:&str|->Result<Value>{Ok(serde_json::from_slice(&std::fs::read(root.join("data").join(format!("{name}.json")))?)?)};
    let table=|v:Value,key:&str|->Result<Vec<Value>>{v[key]["datas"].as_array().cloned().with_context(||format!("missing {key}"))};
    let definitions=crate::economy::explorer::achievements(data("Achieve")?)?;let book_defs=data("AchieveQuest")?;
    book::load(&definitions,&book_defs,&data("Scene")?)?;
    let authored:BTreeSet<_>=table(book_defs,"achieve_quest_group")?.iter().filter_map(|r|r["achieve_quest_group_info"].as_array()).flatten()
        .filter_map(|row|row["achieve_condition_i_d"].as_i64()).collect();
    let newcomers:BTreeSet<_>=table(data("ActivityQuest")?,"activity_quest")?.iter().find(|r|r["i_d"]==1001)
        .and_then(|r|r["activity_quest_achieve_items"].as_array()).context("newcomer entries")?.iter()
        .filter_map(|r|r["achieve_i_d"].as_i64()).collect();
    let mut events=BTreeMap::<_,Vec<Rule>>::new();
    for entry in table(definitions,"achieve")?{
        let Some(params)=entry["param"].as_array().into_iter().flatten().map(Value::as_i64).collect::<Option<Vec<_>>>()else{continue};
        if let (Some(id),Some(event),Some(target))=(entry["i_d"].as_i64(),entry["new_achieve_condition"].as_u64(),entry["count_param"].as_i64()){
            if target>0{events.entry(event as u32).or_default().push(Rule{id,target,params,newcomer:newcomers.contains(&id),book:authored.contains(&id)});}
        }
    }
    let opening=table(data("Activity")?,"activity")?.iter().find(|r|r["i_d"]==1001).and_then(|r|r["opening_time"].as_str()).context("newcomer opening")?.to_owned();
    let thresholds=events.values().flatten().map(|r|(r.id as u32,(r.target,r.book))).collect();
    RULES.set(Rules{by_event:events,thresholds,newcomer_open:opening}).map_err(|_|anyhow::anyhow!("duplicate progress catalog"))
}
pub(crate) fn book_threshold(key:u32)->Option<i64>{
    RULES.get()?.thresholds.get(&key).filter(|r|r.1).map(|r|r.0)
}
/// Publish increases computed from durable gameplay facts and stamp the first
/// book completion in the same transaction as the discovery.
pub(crate) async fn observe(tx:&mut Tx<'_>,uid:i64,counts:Vec<(u32,u64)>)->Result<Frames,sqlx::Error>{
    if counts.is_empty(){return Ok(vec![])}
    let rules=RULES.get().ok_or_else(||sqlx::Error::Protocol("achievement catalog not loaded".into()))?;
    let (mut ids,mut values,mut finished)=(vec![],vec![],vec![]);
    for (id,count) in counts{
        if count==0{continue}
        ids.push(i64::from(id));values.push(count as i64);
        finished.push(rules.thresholds.get(&id).is_some_and(|&(goal,book)|book && count>=goal as u64));
    }
    if ids.is_empty(){return Ok(vec![])}
    let changes:Vec<(i64,i64,Option<i64>)>=sqlx::query_as("WITH input AS (
        SELECT * FROM unnest($2::bigint[],$3::bigint[],$4::boolean[]) WITH ORDINALITY v(id,n,stamp,ord)),
        updated AS (INSERT INTO of_native_econ_achievements AS a SELECT $1,id,n FROM input ON CONFLICT(uid,achievement)
        DO UPDATE SET count=excluded.count WHERE a.count<excluded.count RETURNING achievement,count),
        dates AS (INSERT INTO of_native_achievement_dates(uid,achievement,finished) SELECT $1,u.achievement,extract(epoch FROM now())::bigint
        FROM updated u JOIN input i ON i.id=u.achievement WHERE i.stamp ON CONFLICT(uid,achievement) DO UPDATE SET finished=excluded.finished
        WHERE of_native_achievement_dates.finished IS NULL RETURNING achievement,finished)
        SELECT u.achievement,u.count,d.finished FROM updated u JOIN input i ON i.id=u.achievement LEFT JOIN dates d USING(achievement) ORDER BY i.ord")
        .bind(uid).bind(ids).bind(values).bind(finished).fetch_all(&mut **tx).await?;
    if changes.is_empty(){return Ok(vec![])}
    let mut out=vec![(1720,pb::AchieveNotice{status:1,achieves:changes.iter().map(|&(id,n,_)|pb::Achieve{achieve_id:id as u32,count:n as u64}).collect()}.encode_to_vec())];
    for (id,_,stamp) in changes{
        if let Some(t)=stamp{out.push((1764,pb::AchieveFinishNotice{status:1,finish_info:Some(pb::FinishAchieveInfo{achieve_id:id as u32,finish_time:t})}.encode_to_vec()));}
    }
    Ok(out)
}
pub(crate) enum Audience{Book,Newcomer,PublishedBook}
type Tx<'a>=Transaction<'a,Postgres>;
type Frames=Vec<(u32,Vec<u8>)>;
pub(crate) async fn increment(tx:&mut Tx<'_>,uid:i64,event:u32,audience:Audience)->Result<Frames,sqlx::Error>{
    increment_with_params(tx,uid,event,&[],audience).await
}
pub(crate) async fn increment_with_params(tx:&mut Tx<'_>,uid:i64,event:u32,params:&[i64],audience:Audience)->Result<Frames,sqlx::Error>{
    let rules=RULES.get().ok_or_else(||sqlx::Error::Protocol("achievement catalog not loaded".into()))?;
    let mut prayer=if matches!(audience,Audience::Newcomer) && matches!(event,127|129){
        crate::economy::prayer::record(tx,uid,event,params,1).await?
    }else if matches!(audience,Audience::Newcomer) && event==156{
        crate::economy::prayer::record_one(tx,uid,74,&[],1,Some(522002)).await?
    }else{vec![]};
    let filtered=rules.by_event.get(&event).into_iter().flatten().filter(|r|r.params==params && (match audience {Audience::Book=>true,Audience::Newcomer=>r.newcomer,Audience::PublishedBook=>r.book}));
    let mut ids=Vec::new();let mut targets=Vec::new();let mut dates=Vec::new();
    for r in filtered{ids.push(r.id);targets.push(r.target);dates.push(r.book);}
    if ids.is_empty(){return Ok(prayer)}
    let changed:Vec<(i64,i64,Option<i64>)>=sqlx::query_as(
        "WITH rules AS (SELECT * FROM unnest($2::bigint[],$3::bigint[],$4::boolean[]) AS t(id,target,book)),
        updated AS (INSERT INTO of_native_econ_achievements AS a(uid,achievement,count) SELECT $1,id,1 FROM rules
            ON CONFLICT(uid,achievement) DO UPDATE SET count=a.count+1 WHERE a.count < (SELECT target FROM rules WHERE id=a.achievement)
            RETURNING achievement,count),
        done AS (INSERT INTO of_native_achievement_dates(uid,achievement,finished) SELECT $1,u.achievement,floor(extract(epoch FROM transaction_timestamp()))::bigint
            FROM updated u JOIN rules ON rules.id=u.achievement WHERE book AND u.count=target
            ON CONFLICT(uid,achievement) DO UPDATE SET finished=excluded.finished WHERE of_native_achievement_dates.finished IS NULL RETURNING achievement,finished)
        SELECT u.achievement,u.count,done.finished FROM updated u LEFT JOIN done USING(achievement) ORDER BY u.achievement")
        .bind(uid).bind(ids).bind(targets).bind(dates).fetch_all(&mut **tx).await?;
    if changed.is_empty(){return Ok(prayer)}
    let visible=match audience{
        Audience::Book|Audience::PublishedBook=>true,
        Audience::Newcomer=>sqlx::query_scalar("WITH event AS (SELECT e FROM of_native_econ_event_policy p CROSS JOIN LATERAL
            jsonb_array_elements(coalesce(p.settings::jsonb->'events','[]'::jsonb)) e WHERE e->>'id'='1001')
            SELECT coalesce((SELECT (e->>'enabled')::boolean FROM event),true)
            AND localtime_cn>=coalesce((SELECT nullif(e->>'opens_at','')::timestamp FROM event),$1::timestamp)
            AND localtime_cn<=coalesce((SELECT nullif(e->>'closes_at','')::timestamp FROM event),'infinity'::timestamp)
            FROM (SELECT transaction_timestamp() AT TIME ZONE 'Asia/Shanghai' AS localtime_cn) clock")
            .bind(&rules.newcomer_open).fetch_one(&mut **tx).await?
    };
    if !visible{return Ok(prayer)}
    let notice=pb::AchieveNotice{status:1,achieves:changed.iter().map(|&(id,count,_)|pb::Achieve{achieve_id:id as u32,count:count as u64}).collect()};
    let mut out=vec![(1720,notice.encode_to_vec())];
    if matches!(audience,Audience::Book|Audience::PublishedBook){
        out.extend(changed.into_iter().filter_map(|(id,_,stamp)|Some((1764,pb::AchieveFinishNotice{
            status:1,finish_info:Some(pb::FinishAchieveInfo{achieve_id:id as u32,finish_time:stamp?})}.encode_to_vec()))));
    }
    prayer.extend(out);
    Ok(prayer)
}
