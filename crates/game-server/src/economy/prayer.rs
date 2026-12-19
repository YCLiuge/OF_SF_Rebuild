//! Daily prayer objectives and prayer-fragment exchange share the 05:00 China reset.
use super::{decode, invalid, operation_session, payments::Receipt, recovery, settle::Trade, Frames, Tx};
use crate::{network::Peer, proto as pb, wire::Packet};
use prost::Message;
use serde_json::Value;
use sqlx::PgPool;
use std::{collections::BTreeMap,path::Path,sync::{atomic::Ordering,OnceLock}};

// PlayerUnlock maps this ID to DailyTask (47), which also gates authored moons.
const DAILY_TASK_FUNCTION: u32 = 100000046;

struct Goal{condition:u32,event:u32,params:Vec<i64>,target:u32}
struct Rules{goals:BTreeMap<u32,Goal>,costs:Vec<i64>}
static RULES:OnceLock<Rules>=OnceLock::new();
fn rules()->Result<&'static Rules,sqlx::Error>{RULES.get().ok_or_else(||invalid("prayer catalog"))}
pub(super) fn configure(root:&Path)->Result<(),sqlx::Error>{
    fn data(root:&Path,name:&str)->Result<Value,sqlx::Error>{
        serde_json::from_slice(&std::fs::read(root.join("data").join(format!("{name}.json")))?).map_err(|_|invalid(name))
    }
    fn rows<'a>(v:&'a Value,key:&str)->Result<&'a [Value],sqlx::Error>{
        v[key]["datas"].as_array().map(Vec::as_slice).ok_or_else(||invalid(key))
    }
    let daily=data(root,"DailyTask")?;
    let mut ordered=BTreeMap::new();
    for r in rows(&daily,"daily_task_reward")?{
        let id=r["i_d"].as_u64().ok_or_else(||invalid("daily tier"))?;
        let cost=r["cost_item_num"].as_i64().filter(|n|*n>0).ok_or_else(||invalid("daily fragment cost"))?;
        ordered.insert(id,cost);
    }
    if ordered.is_empty() || !ordered.keys().copied().eq(1..=ordered.len() as u64){return Err(invalid("daily reward tiers"))}
    let quests=data(root,"Quest")?;
    let achievements=data(root,"Achieve")?;
    let table=|r:&Value|r["i_d"].as_u64().unwrap_or_default() as u32;
    let groups:BTreeMap<_,_>=rows(&quests,"condition_set_group")?.iter().map(|r|(table(r),r)).collect();
    let conditions:BTreeMap<_,_>=rows(&achievements,"achieve")?.iter().map(|r|(table(r),r)).collect();
    let mut goals=BTreeMap::new();
    for q in rows(&quests,"quest")?.iter().filter(|r|r["new_type"]==7 && r["reward"]==2000600){
        let group=groups.get(&(q["condition_set_group_i_d"].as_u64().unwrap_or(0) as u32)).ok_or_else(||invalid("prayer group"))?;
        let ids:Vec<_>=group["quest_condition_set"].as_array().into_iter().flatten().flat_map(|p|p["achieve_condition_i_d"].as_array().into_iter().flatten()).filter_map(Value::as_u64).collect();
        let [id]=ids.as_slice() else{continue};
        let r=conditions.get(&(*id as u32)).ok_or_else(||invalid("prayer goal"))?;
        goals.insert(table(q),Goal{condition:*id as u32,event:r["new_achieve_condition"].as_u64().unwrap_or_default() as u32,
            params:r["param"].as_array().into_iter().flatten().filter_map(Value::as_i64).collect(),target:r["count_param"].as_u64().unwrap_or_default() as u32});
    }
    let _=RULES.set(Rules{costs:ordered.into_values().collect(),goals});
    Ok(())
}
use super::game_day::next_reset;
async fn day(tx:&mut Tx<'_>)->Result<String,sqlx::Error>{
    sqlx::query_scalar("SELECT to_char(transaction_timestamp() AT TIME ZONE 'Asia/Shanghai' - interval '5 hours','YYYY-MM-DD')").fetch_one(&mut **tx).await
}
fn plan(held:i64,converted:i64)->Result<(i64,i64),sqlx::Error>{
    let costs=&rules()?.costs;
    let mut left=held;
    let mut units=0;
    for &cost in costs.iter().skip(converted.max(0) as usize).take(costs.len().saturating_sub(1).saturating_sub(converted.max(0) as usize)){
        if left<cost{return Ok((units,left))}
        left-=cost;units+=1;
    }
    let last=costs[costs.len()-1];
    Ok((units+left/last,left%last))
}
struct Wallet{key:String,converted:i64,ready:i64,units:i64,left:i64}
impl Wallet{
    async fn read(tx:&mut Tx<'_>,uid:i64,day:&str,held:i64)->Result<Self,sqlx::Error>{
        let key=format!("exchange:{day}");
        let counts:Vec<(String,String)>=sqlx::query_as("SELECT key,value FROM of_native_recovery WHERE uid=$1 AND kind='pc_daily_wallet' AND (key='prayer_ready' OR key=$2)")
            .bind(uid).bind(&key).fetch_all(&mut **tx).await?;
        let count=|k:&str|counts.iter().find(|(s,_)|s==k).and_then(|(_,v)|v.parse::<i64>().ok()).unwrap_or(0);
        let converted=count(&key);
        let (units,left)=plan(held,converted)?;
        Ok(Self{converted:converted+units,ready:count("prayer_ready")+units,units,left,key})
    }
}
fn selected(uid:i64,day:&str)->Result<Vec<u32>,sqlx::Error>{
    let choices=rules()?.goals.keys().copied().filter(|v|!matches!(v,522007|523011|523012|523013|523014|523015|523018)).collect();
    Ok(super::shop_shuffle::sample_four(&format!("OF_SF/prayer/{uid}/{day}"),choices))
}
fn quest(id:u32)->Result<pb::Quest,sqlx::Error>{
    Ok(pb::Quest{quest_id:id,status:1,bonus_times:1,conditions:vec![pb::Condition{condition_id:rules()?.goals[&id].condition,status:1,..Default::default()}],..Default::default()})
}
fn repair(q:&mut pb::Quest,goal:&Goal){
    let claimed=q.status==3 || q.complete_count!=0;
    let progress=if claimed || q.status==2{goal.target}else{q.conditions.iter().find(|c|c.condition_id==goal.condition).map_or(0,|c|c.progress.min(goal.target))};
    q.status=if claimed{3}else if progress>=goal.target{2}else{1};
    q.conditions=vec![pb::Condition{condition_id:goal.condition,progress,status:q.status}];
}
async fn save(tx:&mut Tx<'_>,uid:i64,q:&pb::Quest)->Result<(),sqlx::Error>{
    sqlx::query("INSERT INTO of_native_prayer_quests VALUES($1,$2,$3) ON CONFLICT(uid,quest) DO UPDATE SET payload=excluded.payload WHERE of_native_prayer_quests.payload<>excluded.payload")
        .bind(uid).bind(i64::from(q.quest_id)).bind(q.encode_to_vec()).execute(&mut **tx).await?;Ok(())
}
async fn quests(tx:&mut Tx<'_>,uid:i64,ids:&[u32])->Result<BTreeMap<u32,pb::Quest>,sqlx::Error>{
    let rows:Vec<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_prayer_quests WHERE uid=$1 AND quest=ANY($2)")
        .bind(uid).bind(ids.iter().copied().map(i64::from).collect::<Vec<_>>()).fetch_all(&mut **tx).await?;
    let mut out=BTreeMap::new();
    for raw in rows{let q:pb::Quest=decode(&raw)?;out.insert(q.quest_id,q);}
    Ok(out)
}
async fn rewards(tx:&mut Tx<'_>,uid:i64)->Result<BTreeMap<u32,i64>,sqlx::Error>{
    let (level,world,main):(i32,Option<i32>,Option<Vec<u8>>)=sqlx::query_as("SELECT level,world_selected,CASE WHEN world_selected IS NULL THEN main_snapshot END FROM of_native_players WHERE uid=$1")
        .bind(uid).fetch_one(&mut **tx).await?;
    let tier=match world{Some(n)=>n as u32,None=>main.as_deref().map(decode::<pb::PlayerMainDataRsp>).transpose()?.map_or(0,|m|m.world_level)};
    super::roll_reward(2000600,tier,level as u32)
}
async fn rotate(tx:&mut Tx<'_>,uid:i64,today:&str,login:bool)->Result<(Vec<u32>,Frames),sqlx::Error>{
    let saved:Option<(String,Vec<i64>)>=sqlx::query_as("SELECT day,selected FROM of_native_prayer WHERE uid=$1").bind(uid).fetch_optional(&mut **tx).await?;
    let Some((prior,ids))=saved else{return Ok((vec![],vec![]))};
    let mut ids:Vec<u32>=ids.into_iter().map(|v|v as u32).filter(|v|rules().is_ok_and(|r|r.goals.contains_key(v))).collect();
    if prior==today && !login{return Ok((ids,vec![]))}
    let mut out=Vec::new();
    let mut current=quests(tx,uid,&ids).await?;
    if prior!=today{
        let mut mail=BTreeMap::<u32,i64>::new();
        for _ in current.values().filter(|q|q.status==2){
            for (item,count) in rewards(tx,uid).await?{*mail.entry(item).or_default()+=count;}
        }
        if !mail.is_empty(){
            let items=mail.into_iter().map(|(item_id,num)|pb::BaseItem{item_id,num}).collect();
            let mut m=super::letter(tx,uid,"系统","祈愿任务奖励".into(),"你似乎忘记领取昨天的祈愿奖励，其他探索队的好心人给你寄了过来。",items,false).await?;
            m.model_id=20;
            sqlx::query("UPDATE of_native_econ_mail SET payload=$3 WHERE uid=$1 AND mail_id=$2").bind(uid).bind(i64::from(m.mail_id)).bind(m.encode_to_vec()).execute(&mut **tx).await?;
            out.push((1128,0,pb::ReceiveMailNotice{status:1,mail:Some(m),..Default::default()}.encode_to_vec()));
        }
        sqlx::query("DELETE FROM of_native_prayer_quests WHERE uid=$1").bind(uid).execute(&mut **tx).await?;
        ids.clear();current.clear();
    }
    for id in selected(uid,today)?{
        if ids.len()<4 && !ids.contains(&id){ids.push(id);}
    }
    let mut list=Vec::new();
    for &id in &ids{
        let mut q=current.remove(&id).unwrap_or(quest(id)?);
        repair(&mut q,&rules()?.goals[&id]);
        save(tx,uid,&q).await?;list.push(q);
    }
    sqlx::query("UPDATE of_native_prayer SET day=$2,selected=$3 WHERE uid=$1 AND (day,selected) IS DISTINCT FROM ($2,$3)")
        .bind(uid).bind(today).bind(ids.iter().copied().map(i64::from).collect::<Vec<_>>()).execute(&mut **tx).await?;
    if !list.is_empty(){out.push((1718,0,pb::QuestNotice{status:1,quests:list,..Default::default()}.encode_to_vec()));}
    Ok((ids,out))
}
async fn snapshot(tx:&mut Tx<'_>,uid:i64,today:&str,ids:&[u32])->Result<pb::PlayerDailyTask,sqlx::Error>{
    let bag=Trade::load_raw(tx,uid,&[124]).await?;
    let w=Wallet::read(tx,uid,today,bag.balance(124)).await?;
    Ok(pb::PlayerDailyTask{tasks:ids.iter().enumerate().map(|(i,&id)|(1+i as u32,id)).collect(),today_converted:w.converted as u32,exchange_times_left:w.ready as u32})
}
fn update(hud:pb::PlayerDailyTask)->(u32,u32,Vec<u8>){
    (2601,0,pb::DailyTaskUpdateNotice{status:1,tasks:hud.tasks,today_converted:hud.today_converted,exchange_times_left:hud.exchange_times_left,..Default::default()}.encode_to_vec())
}
pub(crate) async fn login(db:&PgPool,peer:&Peer,unchanged:bool,main:&mut pb::PlayerMainDataRsp)->anyhow::Result<Frames>{
    let unlocked=main.quest_detail.as_ref().is_some_and(|d|d.quests.iter().any(|q|q.quest_id==101011 && matches!(q.status,2|3)) ||
        d.chapters.iter().any(|c|c.chapter_id==10001 && c.rewarded_story_ids.contains(&1000101)));
    peer.prayer_check_after.store(next_reset(),Ordering::Relaxed);
    if unchanged && !unlocked {return Ok(vec![])}
    let uid=i64::from(peer.player.uid);
    let mut tx=db.begin().await?;
    operation_session(&mut tx,uid,peer.player.epoch).await?;
    if unlocked{sqlx::query("INSERT INTO of_native_prayer(uid) VALUES($1) ON CONFLICT DO NOTHING").bind(uid).execute(&mut *tx).await?;}
    let today=day(&mut tx).await?;
    let (ids,out)=rotate(&mut tx,uid,&today,true).await?;
    if (unlocked || !ids.is_empty()) && !main.unlock_functions.contains(&DAILY_TASK_FUNCTION) {
        main.unlock_functions.push(DAILY_TASK_FUNCTION);
    }
    // Login replays the current quest and wallet snapshots. Consume old
    // notifications queued before the previous socket disconnected.
    sqlx::query("DELETE FROM of_native_prayer_notices WHERE uid=$1").bind(uid).execute(&mut *tx).await?;
    if let Some(d)=main.quest_detail.as_mut(){
        d.quests.retain(|q|!rules().is_ok_and(|r|r.goals.contains_key(&q.quest_id)));
        let mut current=quests(&mut tx,uid,&ids).await?;
        d.quests.extend(ids.iter().filter_map(|id|current.remove(id)));
    }
    main.daily_task=Some(snapshot(&mut tx,uid,&today,&ids).await?);
    tx.commit().await?;
    peer.prayer_active.store(!ids.is_empty(),Ordering::Relaxed);
    Ok(out)
}
pub(crate) async fn unlock(tx:&mut Tx<'_>,p:&Peer)->Result<Frames,sqlx::Error>{
    activate(tx, p, false).await
}

/// The full-save profile already publishes DailyTask with its other unlocks.
/// Replay today's actual assignments and refresh the newly completed moon map.
pub(crate) async fn unlock_for_full_save(tx: &mut Tx<'_>, p: &Peer) -> Result<Frames, sqlx::Error> {
    activate(tx, p, true).await
}

async fn activate(tx: &mut Tx<'_>, p: &Peer, full_save: bool) -> Result<Frames, sqlx::Error> {
    let uid=i64::from(p.player.uid);
    let first = sqlx::query("INSERT INTO of_native_prayer(uid) VALUES($1) ON CONFLICT DO NOTHING")
        .bind(uid)
        .execute(&mut **tx)
        .await?
        .rows_affected() != 0;
    let today = day(tx).await?;
    let (ids, mut frames) = rotate(tx, uid, &today, full_save).await?;
    if first && !full_save {
        frames.push((
            1600,
            0,
            pb::PlayerUnlockFunctionNotice {
                status: 1,
                unlock_functions: vec![DAILY_TASK_FUNCTION],
            }.encode_to_vec(),
        ));
    }
    if first || full_save {
        frames.push(super::permanent::moon_refresh_notice());
    }
    if !frames.is_empty(){frames.push(update(snapshot(tx,uid,&today,&ids).await?));}
    // Later effects in this same transaction must see the unlock. This
    // positive hint only enables a database lookup. The durable quest and
    // ledger still govern every award, including after a rolled-back unlock.
    if !ids.is_empty(){p.prayer_active.store(true,Ordering::Relaxed);}
    Ok(frames)
}
pub(crate) async fn tick(db:&PgPool,p:&Peer)->anyhow::Result<()> {
    if recovery::now()<p.prayer_check_after.load(Ordering::Relaxed){return Ok(())}
    let uid=i64::from(p.player.uid);
    let mut tx=db.begin().await?;
    operation_session(&mut tx,uid,p.player.epoch).await?;
    let today=day(&mut tx).await?;
    let (ids,mut out)=rotate(&mut tx,uid,&today,false).await?;
    if !out.is_empty(){out.push(update(snapshot(&mut tx,uid,&today,&ids).await?));}
    tx.commit().await?;
    p.prayer_active.store(!ids.is_empty(),Ordering::Relaxed);
    p.prayer_check_after.store(next_reset(),Ordering::Relaxed);
    for (id,n,bytes) in out{p.send(id,n,bytes.into())?;}Ok(())
}
pub(crate) async fn exchange(db:&PgPool,p:&Peer,req:&Packet)->anyhow::Result<bool>{
    let q:pb::DailyTaskExchangeReq=decode(&req.body)?;
    let uid=i64::from(p.player.uid);
    let mut tx=db.begin().await?;
    let session=operation_session(&mut tx,uid,p.player.epoch).await?;
    let receipt=Receipt::new(uid,session,req);
    if let Some(raw)=receipt.prior(&mut tx).await?{tx.commit().await?;p.send(2603,req.packet_id,raw.into())?;return Ok(true)}
    let today=day(&mut tx).await?;
    let (ids,mut out)=rotate(&mut tx,uid,&today,false).await?;
    let mut bag=Trade::load_raw(&mut tx,uid,&[124,125]).await?;
    let w=Wallet::read(&mut tx,uid,&today,bag.balance(124)).await?;
    let mut rsp=pb::DailyTaskExchangeRsp::default();
    if w.ready==0{rsp.status=1701}else{
        let gained=if q.exchange_all{w.ready}else{1};
        match bag.change(125,gained){
            Err(c)=>rsp.status=c,
            Ok(item)=>{
                if w.units>0{
                    let debit=w.left-bag.balance(124);
                    bag.change(124,debit).map_err(|_|invalid("inconsistent prayer fragment stock"))?;
                    recovery::put(&mut tx,uid,"pc_daily_wallet",&w.key,w.converted.to_string()).await?;
                }
                recovery::put(&mut tx,uid,"pc_daily_wallet","prayer_ready",(w.ready-gained).to_string()).await?;
                let pack=bag.save(&mut tx,uid).await?;
                out.push((1400,0,pack.encode_to_vec()));
                rsp.status=1;rsp.rewards.push(item);rsp.today_converted=w.converted as u32;rsp.exchange_times_left=(w.ready-gained) as u32;
                out.push(update(pb::PlayerDailyTask{tasks:ids.iter().enumerate().map(|(i,&id)|(i as u32+1,id)).collect(),
                    today_converted:rsp.today_converted,exchange_times_left:rsp.exchange_times_left}));
                receipt.save(&mut tx,&rsp.encode_to_vec()).await?;
            }
        }
    }
    tx.commit().await?;
    p.prayer_active.store(!ids.is_empty(),Ordering::Relaxed);
    for (id,n,bytes) in out{p.send(id,n,bytes.into())?;}
    p.send(2603,req.packet_id,rsp.encode_to_vec().into())?;Ok(true)
}
pub(crate) async fn claim(db:&PgPool,p:&Peer,req:&Packet)->anyhow::Result<bool>{
    let q:pb::ClaimQuestRewardReq=decode(&req.body)?;
    if q.quest_type!=7 || !rules()?.goals.contains_key(&q.quest_id){return Ok(false)}
    let uid=i64::from(p.player.uid);
    let mut tx=db.begin().await?;
    operation_session(&mut tx,uid,p.player.epoch).await?;
    let today=day(&mut tx).await?;
    let (ids,mut frames)=rotate(&mut tx,uid,&today,false).await?;
    let mut rsp=pb::ClaimQuestRewardRsp{status:1450,..Default::default()};
    if ids.contains(&q.quest_id){
        if let Some(mut quest)=quests(&mut tx,uid,&[q.quest_id]).await?.remove(&q.quest_id){
            if quest.status==3{rsp.status=207;}
            if quest.status==2{
                let prizes=rewards(&mut tx,uid).await?;
                if prizes.is_empty(){rsp.status=12;}else{
                    let amounts:Vec<_>=prizes.into_iter().collect();
                    let (items,notices)=super::story_grant(&mut tx,uid,&amounts,false).await?;
                    frames.extend(notices);
                    quest.status=3;quest.complete_count=1;
                    for cond in &mut quest.conditions{cond.status=3;}
                    save(&mut tx,uid,&quest).await?;
                    frames.push((1718,0,pb::QuestNotice{status:1,quests:vec![quest.clone()],..Default::default()}.encode_to_vec()));
                    frames.extend(super::regular_record(&mut tx,uid,84,1,None,super::steam(&p.resource_version,&p.client_version)).await?);
                    rsp.status=1;rsp.quest=Some(quest);rsp.items=items;
                }
            }
        }
    }
    tx.commit().await?;
    for (id,n,body) in frames{p.send(id,n,body.into())?;}
    p.send(1726,req.packet_id,rsp.encode_to_vec().into())?;Ok(true)
}
pub(crate) async fn record(tx:&mut Tx<'_>,uid:i64,event:u32,params:&[i64],amount:u32)->Result<Vec<(u32,Vec<u8>)>,sqlx::Error>{
    record_one(tx,uid,event,params,amount,None).await
}
pub(crate) async fn record_one(tx:&mut Tx<'_>,uid:i64,event:u32,params:&[i64],amount:u32,only:Option<u32>)->Result<Vec<(u32,Vec<u8>)>,sqlx::Error>{
    if amount==0{return Ok(vec![])}
    let Some(p)=crate::network::current_peer(uid as u32) else{return Ok(vec![])};
    let season=super::regular_record(tx,uid,event,i64::from(amount),params.first().and_then(|v|u32::try_from(*v).ok()),super::steam(&p.resource_version,&p.client_version)).await?;
    let mut frames:Vec<_>=season.into_iter().map(|(id,_,body)|(id,body)).collect();
    if !p.prayer_active.load(Ordering::Relaxed) || !rules()?.goals.values().any(|g|g.event==event && g.params==params){return Ok(frames)}
    let today=day(tx).await?;
    let (ids,out)=rotate(tx,uid,&today,false).await?;
    frames.extend(out.into_iter().map(|(id,_,body)|(id,body)));
    let defs=rules()?;
    let applicable:Vec<_>=ids.iter().copied().filter(|id|{let g=&defs.goals[id];only.is_none_or(|q|q==*id) && g.event==event && g.params==params}).collect();
    if let Some(notice) = advance(tx, uid, &applicable, amount).await? {
        frames.push((1718, notice));
    }
    Ok(frames)
}

/// Credit only a prayer that was already assigned when the action succeeded.
/// In particular, an encounter can itself unlock the daily list later in this
/// transaction. Neither an unlock nor a day rollover should backdate that win.
pub(crate) async fn record_assigned(
    tx: &mut Tx<'_>,
    p: &Peer,
    event: u32,
    params: &[i64],
) -> Result<Frames, sqlx::Error> {
    if !p.prayer_active.load(Ordering::Relaxed) {
        return Ok(vec![]);
    }
    let uid = i64::from(p.player.uid);
    let saved: Option<Vec<i64>> = sqlx::query_scalar(
        "SELECT selected FROM of_native_prayer WHERE uid=$1 AND
         day=to_char(transaction_timestamp() AT TIME ZONE 'Asia/Shanghai' - interval '5 hours','YYYY-MM-DD')",
    )
    .bind(uid)
    .fetch_optional(&mut **tx)
    .await?;
    let defs = rules()?;
    let applicable: Vec<_> = saved
        .into_iter()
        .flatten()
        .filter_map(|key| u32::try_from(key).ok())
        .filter(|id| defs.goals.get(id).is_some_and(|g| g.event == event && g.params == params))
        .collect();
    Ok(advance(tx, uid, &applicable, 1)
        .await?
        .into_iter()
        .map(|body| (1718, 0, body))
        .collect())
}

async fn advance(
    tx: &mut Tx<'_>,
    uid: i64,
    applicable: &[u32],
    amount: u32,
) -> Result<Option<Vec<u8>>, sqlx::Error> {
    if applicable.is_empty() {
        return Ok(None);
    }
    let mut changed = vec![];
    for (_, mut q) in quests(tx, uid, applicable).await? {
        if q.status != 1 {
            continue;
        }
        let def = &rules()?.goals[&q.quest_id];
        repair(&mut q, def);
        if q.status == 1 {
            let cond = &mut q.conditions[0];
            cond.progress = cond.progress.saturating_add(amount).min(def.target);
            if cond.progress >= def.target {
                cond.status = 2;
                q.status = 2;
            }
        }
        save(tx, uid, &q).await?;
        changed.push(q);
    }
    Ok((!changed.is_empty()).then(|| {
        pb::QuestNotice {
            status: 1,
            quests: changed,
            ..Default::default()
        }
        .encode_to_vec()
    }))
}

pub(super) async fn grant_events(tx:&mut Tx<'_>,uid:i64,rewards:&[pb::ItemDetail])->Result<(),sqlx::Error>{
    let changes=rewards.iter().filter_map(|d|{
        let main=d.main_item.as_ref()?;
        if !matches!(main.item_id,101|124|6019|6030|6053){return None}
        if let Some(pb::item_info::Item::BaseItem(b))=&main.item{Some((main.item_id,b.num))}else{None}
    });
    wallet_events(tx,uid,changes).await
}
pub(super) async fn wallet_events(tx:&mut Tx<'_>,uid:i64,changes:impl Iterator<Item=(u32,i64)>+Send)->Result<(),sqlx::Error>{
    let relevant:Vec<_>=changes.filter_map(|(id,d)|match (id,d){
        (10|11|101,d) if d<0=>Some((match id{10=>80,11=>81,_=>85},vec![],d.unsigned_abs().min(u64::from(u32::MAX)) as u32)),
        (101|124|6019|6030|6053,d) if d>0=>Some((2,vec![i64::from(id)],d.min(i64::from(u32::MAX)) as u32)),
        _=>None,
    }).collect();
    if relevant.is_empty(){return Ok(())}
    let Some(peer)=crate::network::current_peer(uid as u32) else{return Ok(())};
    let mut frames=vec![];
    let preview=relevant.iter().any(|(event,params,_)|*event==2 && params==&[124]);
    for (event,params,n) in relevant{
        if event==80{frames.extend(crate::dungeon::part_time::record(tx,uid,80,n).await?.into_iter().map(|(id,_,b)|(id,b)));}
        frames.extend(record(tx,uid,event,&params,n).await?);
    }
    if preview{
        let today=day(tx).await?;
        let (ids,rolled)=rotate(tx,uid,&today,false).await?;
        frames.extend(rolled.into_iter().map(|(id,_,body)|(id,body)));
        let (id,_,body)=update(snapshot(tx,uid,&today,&ids).await?);
        frames.push((id,body));
    }
    queue(tx,&peer,frames).await
}
pub(crate) async fn queue(tx:&mut Tx<'_>,peer:&Peer,frames:Vec<(u32,Vec<u8>)>)->Result<(),sqlx::Error>{
    if !frames.is_empty(){
        let (ids,payloads):(Vec<i32>,Vec<Vec<u8>>)=frames.into_iter().map(|(id,b)|(id as i32,b)).unzip();
        sqlx::query("INSERT INTO of_native_prayer_notices(uid,msg,payload) SELECT $1,* FROM unnest($2::int[],$3::bytea[])")
            .bind(i64::from(peer.player.uid)).bind(ids).bind(payloads).execute(&mut **tx).await?;
        peer.prayer_notices.store(true,Ordering::Release);
    }
    Ok(())
}
pub(crate) async fn flush(db:&PgPool,p:&Peer)->anyhow::Result<()>{
    let uid=i64::from(p.player.uid);
    let mut tx=db.begin().await?;
    operation_session(&mut tx,uid,p.player.epoch).await?;
    // All producers hold this same role lock, including operator grants.
    p.prayer_notices.store(false,Ordering::Release);
    let rows:Vec<(i32,Vec<u8>)>=sqlx::query_as("WITH removed AS (DELETE FROM of_native_prayer_notices WHERE uid=$1 RETURNING seq,msg,payload)
        SELECT msg,payload FROM removed ORDER BY seq").bind(uid).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    for (id,bytes) in rows{p.send(id as u32,0,bytes.into())?;}Ok(())
}
