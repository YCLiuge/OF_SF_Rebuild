//! Original seven-day newcomer panel. A role's achievements, claim and bag commit together.
use super::*;
use crate::{network::Peer, proto as pb, wire::Packet};
use sqlx::Row;
use std::sync::atomic::Ordering;

pub(super) const ID:u32=1001;
const CN:i64=28800;
type Goods=Vec<(u32,i64)>;
struct Goal { id:u32, day:u32, event:u32, param:u32, target:u64, goods:Goods }
struct Tier { index:u32, token:u32, threshold:i64, goods:Goods }
struct Rules { goals:Vec<Goal>, tiers:Vec<Tier>, start:Option<i64>, end:Option<i64>, team:pb::Team, roster:Map<u32,(u32,u32)>, max_pulls:i64, quests:Vec<i64> }
static RULES:OnceLock<Rules>=OnceLock::new();
fn rules()->Result<&'static Rules,sqlx::Error>{RULES.get().ok_or_else(||invalid("newcomer catalog missing"))}
pub(super) fn load(dir:&Path)->Result<(),sqlx::Error>{
    let read=|name:&str|->Result<Value,sqlx::Error>{serde_json::from_slice(&std::fs::read(dir.join("data").join(format!("{name}.json")))?).map_err(|_|invalid("invalid newcomer catalog"))};
    let activity=read("Activity")?;let sheet=read("ActivityQuest")?; let achievements=read("Achieve")?;
    let row=|v:&Value,k:&str,id:u32|->Result<Value,sqlx::Error>{list(&v[k],"datas").iter().find(|r|n(r,"i_d",0)==id).cloned().ok_or_else(||invalid("newcomer catalog entry missing"))};
    let header=row(&activity,"activity",ID)?;let panel=row(&sheet,"activity_quest",ID)?;
    let defs:Map<_,_>=list(&achievements["achieve"],"datas").iter().map(|r|(n(r,"i_d",0),r)).collect();
    let mut goals=Vec::new();
    for entry in list(&panel,"activity_quest_achieve_items"){
        let id=n(entry,"achieve_i_d",0);let def=defs.get(&id).ok_or_else(||invalid("missing newcomer achievement"))?;
        goals.push(Goal{id,day:n(entry,"days",0),event:n(def,"new_achieve_condition",0),param:list(def,"param").first().and_then(Value::as_u64).unwrap_or(0) as u32,
            target:u64::from(n(def,"count_param",0)),goods:list(entry,"activity_quest_item").iter().map(|r|(n(r,"item_i_d",0),i64::from(n(r,"item_num",0)))).collect()});
    }
    let rewards=row(&sheet,"activity_quest_reward",n(&panel,"activity_quest_reward_i_d",0))?;
    let tiers=list(&rewards,"activity_quest_reward_item").iter().map(|r|Tier{index:n(r,"index",0),token:n(r,"condition_item_i_d",0),threshold:i64::from(n(r,"condition_item_num",0)),goods:vec![(n(r,"reward_item_i_d",0),i64::from(n(r,"reward_item_num",0)))]}).collect();
    let starter:pb::PlayerMainDataRsp=decode(include_bytes!("../../../content/starter-main.pb"))?;
    let quests=goals.iter().filter(|g|g.event==136).map(|g|i64::from(g.param)).collect();
    let max_pulls=goals.iter().filter(|g|g.event==38).map(|g|g.target as i64).max().unwrap_or(0);
    RULES.set(Rules{goals,tiers,quests,max_pulls,roster:starter.characters.into_iter().map(|c|(c.character_id,(c.level,c.star))).collect(),team:starter.team.unwrap_or_default(),
        start:header["opening_time"].as_str().and_then(calendar::parse),end:header["closing_time"].as_str().and_then(calendar::parse)}).map_err(|_|invalid("duplicate newcomer catalog"))
}
#[derive(Clone,Copy)]
pub(super) struct Window{ start:Option<i64>,end:Option<i64> }
/// Both the visible notice and the claim handler use this effective activity window.
pub(super) fn window(stamp:i64,cfg:&Value)->Result<(Option<Window>,i64),sqlx::Error>{
    let r=rules()?;let now=stamp+CN;
    let manual=list(cfg,"events").iter().find(|e|n(e,"id",0)==ID);
    let at=|e:&Value,k:&str|e[k].as_str().and_then(calendar::parse);
    let plaza=&cfg["plaza"];let a=at(plaza,"opens_at");let z=at(plaza,"closes_at");
    let nominated=list(plaza,"activities").iter().any(|v|v.as_u64()==Some(u64::from(ID)));
    let controlled=nominated && a.zip(z).is_some_and(|(a,z)|a<=now && now<=z);
    let override_row=if controlled{Some(plaza)}else{manual};
    let start=override_row.and_then(|e|at(e,"opens_at")).or(r.start);
    let end=override_row.and_then(|e|at(e,"closes_at")).or(r.end);
    let due=[start,end.map(|x|x+1),a.filter(|_|nominated),z.filter(|_|nominated).map(|x|x+1)].into_iter().flatten().filter(|&x|x>now).min().unwrap_or(i64::MAX);
    let enabled=controlled || manual.is_none_or(|e|e["enabled"]==true);
    Ok(((enabled && start.is_none_or(|s|s<=now) && end.is_none_or(|s|now<=s)).then_some(Window{start,end}),due))
}
struct Snapshot{ counts:Vec<u64>, created:i64, claimed:Set<u32>, mask:u32 }
async fn snapshot(tx:&mut Tx<'_>,uid:i64)->Result<Snapshot,sqlx::Error>{
    let rules=rules()?;
    let row=sqlx::query("SELECT registered_at, party, main_snapshot IS NULL AS fresh, CASE WHEN party IS NULL THEN main_snapshot END AS fallback,
        ARRAY(SELECT payload FROM of_native_econ_characters WHERE uid=p.uid) AS actors,
        ARRAY(SELECT achievement FROM of_native_econ_achievements WHERE uid=p.uid AND achievement BETWEEN 80100101 AND 80100710 ORDER BY achievement) AS ids,
        ARRAY(SELECT count FROM of_native_econ_achievements WHERE uid=p.uid AND achievement BETWEEN 80100101 AND 80100710 ORDER BY achievement) AS counts,
        (SELECT count(*) FROM (SELECT 1 FROM of_native_econ_recruit_log WHERE uid=p.uid LIMIT $2) pulls) AS pulls,
        ARRAY(SELECT coalesce(sum(b.count),0)::bigint FROM unnest(ARRAY[4,3,5]) WITH ORDINALITY k(kind,ord) LEFT JOIN of_native_life_book b ON b.uid=p.uid AND b.kind=k.kind
            AND CASE k.kind WHEN 4 THEN b.item<>ALL($4::bigint[]) WHEN 5 THEN b.item<>ALL($5::bigint[]) ELSE true END
            GROUP BY k.ord ORDER BY k.ord) AS crafts,
        ARRAY(SELECT quest FROM of_native_regular_finished WHERE uid=p.uid AND quest=ANY($3)) AS finished,
        ARRAY(SELECT key FROM of_native_goal_claims WHERE uid=p.uid AND system='newcomer_goal') AS claimed,
        ARRAY(SELECT key FROM of_native_goal_claims WHERE uid=p.uid AND system='newcomer_tier') AS tiers FROM of_native_players p WHERE p.uid=$1")
        .bind(uid).bind(rules.max_pulls).bind(&rules.quests)
        .bind(crate::economy::life::processing_outputs(4)?)
        .bind(crate::economy::life::processing_outputs(5)?)
        .fetch_one(&mut **tx).await?;
    let team=match (row.get::<Option<Vec<u8>>,_>("party"),row.get::<Option<Vec<u8>>,_>("fallback")){
        (Some(raw),_)=>decode(&raw)?,
        (_,Some(raw))=>{
            let team=decode::<pb::PlayerMainDataRsp>(&raw)?.team.unwrap_or_default();
            // Old imports only contain this roster in the large main snapshot.
            // Materialize its original value once while the role is locked.
            sqlx::query("UPDATE of_native_players SET party=$2 WHERE uid=$1 AND party IS NULL")
                .bind(uid).bind(team.encode_to_vec()).execute(&mut **tx).await?;
            team
        }
        _=>rules.team
    };
    let team_size=[team.char1,team.char2,team.char3].into_iter().filter(|&c|c!=0).collect::<Set<_>>().len() as u64;
    let mut roster=if row.get::<bool,_>("fresh"){rules.roster.clone()}else{Map::new()};
    for raw in row.get::<Vec<Vec<u8>>,_>("actors"){let c:pb::Character=decode(&raw)?;roster.insert(c.character_id,(c.level,c.star));}
    let ids=row.get::<Vec<i64>,_>("ids");let amounts=row.get::<Vec<i64>,_>("counts");
    let saved:Map<_,_>=ids.into_iter().zip(amounts).collect();
    let pulls=row.get::<i64,_>("pulls") as u64;let crafts=row.get::<Vec<i64>,_>("crafts");
    let finished=row.get::<Vec<i64>,_>("finished");
    let mut counts=Vec::with_capacity(rules.goals.len());let mut changes=vec![];
    for g in &rules.goals{
        let old=saved.get(&i64::from(g.id)).copied().unwrap_or(0).max(0) as u64;
        let derived=match g.event{79=>roster.values().filter(|c|c.0>=g.param).count() as u64,120=>roster.values().filter(|c|c.1>=g.param).count() as u64,
            135=>team_size,38=>pulls,46..=48=>crafts[(g.event-46)as usize] as u64,136=>u64::from(finished.contains(&i64::from(g.param))),_=>0};
        let count=old.max(derived).min(g.target);counts.push(count);
        if count>old{changes.push((g.id,count));}
    }
    crate::progress::observe(tx,uid,changes).await?;
    let claimed=row.get::<Vec<i64>,_>("claimed").into_iter().map(|k|k as u32).collect();
    let mask=row.get::<Vec<i64>,_>("tiers").into_iter().filter_map(|k|1u32.checked_shl(k as u32)).fold(0,|a,b|a|b);
    Ok(Snapshot{counts,created:row.get("registered_at"),claimed,mask})
}
fn age(s:&Snapshot,w:Window,stamp:i64)->u32{
    let start=w.start.map_or(s.created,|v|s.created.max(v-CN));
    ((stamp+CN-18000).div_euclid(86400)-(start+CN-18000).div_euclid(86400)+1).clamp(1,7) as u32
}
fn frames(s:&Snapshot,w:Option<Window>,stamp:i64,previous:&[u64])->Result<Frames,sqlx::Error>{
    let mut out=vec![];let achieves=rules()?.goals.iter().zip(&s.counts).enumerate().filter(|(i,(_,n))|**n>0 && (w.is_some() || previous.get(*i)!=Some(*n))).map(|(_, (g,&count))|pb::Achieve{achieve_id:g.id,count}).collect::<Vec<_>>();
    if !achieves.is_empty(){out.push((1720,0,pb::AchieveNotice{status:OK,achieves}.encode_to_vec()));}
    if let Some(w)=w{out.push((1990,0,pb::ActivityQuestDataNotice{status:OK,info:vec![pb::PlayerActivityQuest{activity_id:ID,open_day:age(s,w,stamp),progress_reward:s.mask,reward_achieve:s.claimed.iter().copied().collect(),
        open_time:w.start.map_or(0,|v|(v-CN)*1000),close_time:w.end.map_or(0,|v|(v-CN)*1000)}]}.encode_to_vec()));}
    Ok(out)
}
pub(super) async fn login(tx:&mut Tx<'_>,uid:i64,stamp:i64,cfg:&Value)->Result<(Frames,Vec<u64>),sqlx::Error>{
    let Some(w)=window(stamp,cfg)?.0 else{return Ok((vec![],vec![]))};
    let s=snapshot(tx,uid).await?;Ok((frames(&s,Some(w),stamp,&[])?,s.counts))
}
pub(super) async fn heartbeat(pool:&PgPool,p:&Peer,now:i64)->std::io::Result<()>{
    if now<p.newcomer_next.load(Ordering::Acquire) || p.newcomer_counts.lock().unwrap().is_empty(){return Ok(())}
    let run=async{
        let uid=i64::from(p.player.uid);let mut tx=pool.begin().await?;operation_session(&mut tx,uid,p.player.epoch).await?;
        let s=snapshot(&mut tx,uid).await?;let out=frames(&s,None,now,&p.newcomer_counts.lock().unwrap())?;
        tx.commit().await?;Ok::<_,sqlx::Error>((s.counts,out))
    }.await.map_err(std::io::Error::other)?;
    *p.newcomer_counts.lock().unwrap()=run.0;p.newcomer_next.store(now+15,Ordering::Release);
    for (id,pid,data) in run.1{p.send(id,pid,data.into())?;}Ok(())
}
mod claim;
pub(crate) use claim::request;
