//! The achievement book shares progress across authored goals with the same
//! condition and parameters, including proof from historic reward claims.
use super::*;
use crate::{economy::{payments::Trade,roll_reward},network::Peer,wire::Packet};
use sqlx::{PgPool,Row};

type Scope=(u32,Vec<i64>);
struct Goal{target:i64,scope:Scope,reward:u32}
struct Group{goals:Vec<u32>,reward:u32}
struct Book{goals:BTreeMap<u32,Goal>,groups:BTreeMap<u32,Group>,map_totals:BTreeMap<i64,i64>}
static BOOK:OnceLock<Book>=OnceLock::new();
fn id(v:&Value,key:&str)->u32{v[key].as_u64().unwrap_or(0) as u32}
fn entries<'a>(v:&'a Value,key:&str)->&'a [Value]{v[key].as_array().map(Vec::as_slice).unwrap_or_default()}
pub(super) fn load(defs:&Value,source:&Value,scenes:&Value)->Result<()>{
    let rules:BTreeMap<_,_>=entries(&defs["achieve"],"datas").iter().map(|r|(id(r,"i_d"),r)).collect();
    let rewards:BTreeMap<_,_>=entries(&source["achieve_quest"],"datas").iter().map(|r|(id(r,"achieve_group_i_d"),id(r,"reward_i_d"))).collect();
    let mut goals=BTreeMap::new();let mut groups=BTreeMap::new();
    for row in entries(&source["achieve_quest_group"],"datas"){
        let gid=id(row,"i_d");let mut ordered=Vec::new();
        for entry in entries(row,"achieve_quest_group_info"){
            let key=id(entry,"achieve_condition_i_d");
            let Some(r)=rules.get(&key) else{continue};
            let target=r["count_param"].as_i64().unwrap_or(1);
            if target<=0{continue}
            let scope=(id(r,"new_achieve_condition"),entries(r,"param").iter().filter_map(Value::as_i64).collect());
            goals.entry(key).or_insert(Goal{target,scope,reward:id(entry,"reward_i_d")});ordered.push(key);
        }
        groups.insert(gid,Group{goals:ordered,reward:rewards.get(&gid).copied().unwrap_or(0)});
    }
    anyhow::ensure!(!goals.is_empty() && !groups.is_empty(),"missing achievement book");
    let map_totals=entries(&scenes["scene_progress"],"datas").iter().map(|scene|{
        let groups:BTreeMap<_,_>=entries(scene,"scene_progress_info").iter().map(|r|(id(r,"new_progress_type"),i64::from(id(r,"total")))).collect();
        (i64::from(id(scene,"i_d")),groups.values().sum())
    }).collect();
    BOOK.set(Book{goals,groups,map_totals}).map_err(|_|anyhow::anyhow!("duplicate achievement book"))
}
struct State{counts:BTreeMap<u32,i64>,singles:BTreeSet<u32>,groups:BTreeSet<u32>}
pub(crate) async fn merge_import_history(tx:&mut Tx<'_>,uid:i64,observed:Option<i64>)->Result<(),sqlx::Error>{
    let book=BOOK.get().ok_or_else(||sqlx::Error::Protocol("achievement book not loaded".into()))?;
    let level:i32=sqlx::query_scalar("SELECT level FROM of_native_players WHERE uid=$1").bind(uid).fetch_one(&mut **tx).await?;
    let ids=book.goals.keys().copied().collect::<Vec<_>>();
    let state=book.state(tx,uid,&ids,i64::from(level)).await?;
    let completed=state.counts.iter().filter_map(|(id,v)|(*v>=book.goals[id].target).then_some(i64::from(*id))).collect::<Vec<_>>();
    let (keys,counts):(Vec<_>,Vec<_>)=state.counts.into_iter().filter(|(_,n)|*n>0).map(|(k,n)|(i64::from(k),n)).unzip();
    sqlx::query("INSERT INTO of_native_econ_achievements SELECT $1,* FROM unnest($2::bigint[],$3::bigint[]) ON CONFLICT(uid,achievement) DO UPDATE SET count=greatest(of_native_econ_achievements.count,excluded.count)")
        .bind(uid).bind(keys).bind(counts).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO of_native_achievement_dates(uid,achievement,observed) SELECT $1,unnest($2::bigint[]),coalesce($3,floor(extract(epoch FROM now()))::bigint) ON CONFLICT(uid,achievement) DO UPDATE SET observed=excluded.observed WHERE of_native_achievement_dates.finished IS NULL AND of_native_achievement_dates.observed IS NULL")
        .bind(uid).bind(completed).bind(observed).execute(&mut **tx).await?;Ok(())
}
impl Book{
    async fn state(&self,tx:&mut Tx<'_>,uid:i64,keys:&[u32],level:i64)->Result<State,sqlx::Error>{
        let scopes:BTreeSet<_>=keys.iter().filter_map(|k|self.goals.get(k).map(|g|&g.scope)).collect();
        let candidates:Vec<_>=self.goals.iter().filter_map(|(&k,g)|scopes.contains(&g.scope).then_some(i64::from(k))).collect();
        let facts:Vec<(i64,i64)>=sqlx::query_as("SELECT achievement,count FROM of_native_econ_achievements WHERE uid=$1 AND achievement=ANY($2)")
            .bind(uid).bind(candidates).fetch_all(&mut **tx).await?;
        let mut amounts=BTreeMap::<&Scope,i64>::new();
        let mut update=|key,count:i64|{if let Some(g)=self.goals.get(&key).filter(|g|scopes.contains(&g.scope)){
            let current=amounts.entry(&g.scope).or_default();*current=(*current).max(count.min(g.target));
        }};
        for (k,count) in facts{update(k as u32,count);}
        let claimed:Vec<(String,i64)>=sqlx::query_as("SELECT system,key FROM of_native_goal_claims WHERE uid=$1 AND system IN('achieve_one','achieve_group')")
            .bind(uid).fetch_all(&mut **tx).await?;
        let mut singles=BTreeSet::new();let mut groups=BTreeSet::new();
        for (kind,key) in claimed{let key=key as u32;
            if kind=="achieve_one"{singles.insert(key);update(key,i64::MAX);}
            else{groups.insert(key);if let Some(group)=self.groups.get(&key).filter(|g|g.reward!=0){for &k in &group.goals{update(k,i64::MAX);}}}
        }
        let maps:Vec<_>=scopes.iter().filter_map(|(kind,params)|(*kind==113 && params.len()==1).then(||params[0])).collect();
        let maps:BTreeMap<i64,i64>=if maps.is_empty(){BTreeMap::new()}else{
            sqlx::query_as::<_,(i64,i64)>("SELECT scene,points FROM of_native_map_progress WHERE uid=$1 AND scene=ANY($2)")
                .bind(uid).bind(maps).fetch_all(&mut **tx).await?.into_iter().collect()
        };
        let counts=keys.iter().filter_map(|k|{let g=self.goals.get(k)?;let (condition,params)=&g.scope;
            let derived=if *condition==36 && params.is_empty(){level}
              else if *condition==113 && params.len()==1{
                let total=self.map_totals.get(&params[0]).copied().unwrap_or(0);
                if total>0{maps.get(&params[0]).copied().unwrap_or(0).saturating_mul(10_000).div_euclid(total).min(10_000)}else{0}
              }else{0};
            Some((*k,amounts.get(&g.scope).copied().unwrap_or(0).max(derived).min(g.target)))
        }).collect();
        Ok(State{counts,singles,groups})
    }
}
async fn view(tx:&mut Tx<'_>,uid:i64,gid:u32,group:&Group,state:&State,book:&Book)->Result<pb::GetAchieveOneGroupRsp,sqlx::Error>{
    let finished:Vec<i64>=group.goals.iter().filter(|k|state.counts[k]>=book.goals[k].target).map(|k|i64::from(*k)).collect();
    let mut stamps=BTreeMap::new();
    if !finished.is_empty(){
        sqlx::query("INSERT INTO of_native_achievement_dates(uid,achievement,observed) SELECT $1,unnest($2::bigint[]),floor(extract(epoch FROM now()))::bigint
            ON CONFLICT(uid,achievement) DO UPDATE SET observed=excluded.observed WHERE of_native_achievement_dates.finished IS NULL AND of_native_achievement_dates.observed IS NULL")
            .bind(uid).bind(&finished).execute(&mut **tx).await?;
        stamps=sqlx::query_as::<_,(i64,i64)>("SELECT achievement,coalesce(finished,observed) FROM of_native_achievement_dates WHERE uid=$1 AND achievement=ANY($2)")
            .bind(uid).bind(finished).fetch_all(&mut **tx).await?.into_iter().collect();
    }
    let mut info=pb::OneGroupAchieveInfo{group_id:gid,..Default::default()};
    for &key in &group.goals{
        let count=state.counts[&key];if count>0{info.achieve_lst.push(pb::Achieve{achieve_id:key,count:count as u64});}
        if state.singles.contains(&key){info.rewarded_achieve_id_lst.push(key);}
        if let Some(&stamp)=stamps.get(&i64::from(key)){info.finish_achieve_lst.push(pb::FinishAchieveInfo{achieve_id:key,finish_time:stamp});}
    }
    Ok(pb::GetAchieveOneGroupRsp{status:1,current_group_achieve_info:Some(info),is_reward:state.groups.contains(&gid)})
}
pub(crate) async fn handle(db:&PgPool,p:&Peer,r:&Packet)->Result<bool>{
    let book=BOOK.get().context("achievement book not loaded")?;
    let uid=i64::from(p.player.uid);
    let send=|bytes:Vec<u8>|->Result<bool>{p.send(r.msg_id+1,r.packet_id,bytes.into())?;Ok(true)};
    if r.msg_id==1757{
        pb::GetAchieveGroupListReq::decode(r.body.clone())?;
        let claimed:Vec<i64>=sqlx::query_scalar("SELECT key FROM of_native_goal_claims WHERE uid=$1 AND system='achieve_group' ORDER BY key")
            .bind(uid).fetch_all(db).await?;
        return send(pb::GetAchieveGroupListRsp{status:1,rewarded_group_id_lst:claimed.into_iter().map(|k|k as u32).collect()}.encode_to_vec())
    }
    let (key,single)=match r.msg_id{
        1759=>(pb::GetOneAchieveAwardReq::decode(r.body.clone())?.achieve_id,true),
        1755=>(pb::GetAchieveGroupAwardReq::decode(r.body.clone())?.group_id,false),
        1761=>(pb::GetAchieveOneGroupReq::decode(r.body.clone())?.group_id,false),
        _=>return Ok(false)
    };
    let failure=|status|send(pb::GetOneAchieveAwardRsp{status,..Default::default()}.encode_to_vec());
    let (keys,reward)=if single{
        let Some(g)=book.goals.get(&key) else{return failure(12)};(std::slice::from_ref(&key),g.reward)
    }else{
        let Some(g)=book.groups.get(&key).filter(|g|!g.goals.is_empty()) else{return failure(12)};(g.goals.as_slice(),g.reward)
    };
    let mut tx=db.begin().await?;
    let owner=sqlx::query("SELECT level,world_selected,CASE WHEN world_selected IS NULL THEN main_snapshot END AS base FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE")
        .bind(uid).bind(p.player.epoch).fetch_one(&mut *tx).await?;
    let level=owner.get::<i32,_>("level") as u32;let state=book.state(&mut tx,uid,keys,i64::from(level)).await?;
    if r.msg_id==1761{
        let result=view(&mut tx,uid,key,&book.groups[&key],&state,book).await?;
        tx.commit().await?;return send(result.encode_to_vec())
    }
    if !keys.iter().all(|k|state.counts[k]>=book.goals[k].target){return failure(2)}
    let world=match owner.get::<Option<i32>,_>("world_selected"){
        Some(v)=>v as u32,None=>owner.get::<Option<Vec<u8>>,_>("base").as_deref().map(pb::PlayerMainDataRsp::decode).transpose()?.map_or(0,|m|m.world_level)
    };
    let rewards=roll_reward(reward,world,level)?;if rewards.is_empty(){return failure(12)}
    let system=if single{"achieve_one"}else{"achieve_group"};
    if sqlx::query("INSERT INTO of_native_goal_claims VALUES($1,$2,$3) ON CONFLICT DO NOTHING").bind(uid).bind(system).bind(i64::from(key)).execute(&mut *tx).await?.rows_affected()==0{return failure(207)}
    let ids:Vec<_>=rewards.keys().copied().map(i64::from).collect();let mut trade=Trade::load(&mut tx,uid,&ids).await?;
    let mut result=pb::GetOneAchieveAwardRsp{status:1,..Default::default()};
    for (item,count) in rewards{match trade.grant_many(item,count,None){Ok(mut granted)=>result.rewards.append(&mut granted),Err(_)=>return failure(12)}}
    let pack=trade.save(&mut tx,uid).await?;tx.commit().await?;
    if !pack.items.is_empty(){p.send(1400,0,pack.encode_to_vec().into())?;}
    send(result.encode_to_vec())
}
