//! Character XP, level breaks and skill ranks share one transaction with the paid items.
mod stars;
use crate::{economy::payments::{Receipt,pay},network::Peer,proto as pb,scene::Scene,wire::Packet};
use anyhow::{Context,Result};
use prost::Message;
use serde_json::Value;
use sqlx::{PgPool,Row};
use std::{collections::{BTreeMap,HashMap},path::Path};

type Index=HashMap<u32,Value>;
type Costs=BTreeMap<u32,i64>;
pub struct Training{roles:Index,curves:Index,breaks:Index,skills:Value,stars:stars::Stars,books:[i64;3],starter:HashMap<u32,pb::Character>}
fn table(root:&Value,name:&str)->Result<Index>{
    root[name]["datas"].as_array().with_context(||format!("missing {name}"))?.iter().map(|r|
        Ok((u32::try_from(r["i_d"].as_u64().context("catalog row ID")?)?,r.clone()))).collect()
}
fn id(v:&Value)->u32{v.as_u64().unwrap_or(0) as u32}
enum Action{Level(Vec<i64>),Skill(u32),Break,Star}
enum Reply{Level(pb::CharacterLevelUpRsp),Skill(pb::CharacterSkillLevelUpRsp),Break(pb::CharacterLevelBreakRsp),Star(pb::CharacterStarUpRsp)}
impl Reply{
    fn new(action:&Action,char_id:u32)->Self{match action{
        Action::Level(_)=>Self::Level(pb::CharacterLevelUpRsp{char_id,..Default::default()}),
        Action::Break=>Self::Break(pb::CharacterLevelBreakRsp{char_id,..Default::default()}),
        Action::Star=>Self::Star(pb::CharacterStarUpRsp::default()),
        Action::Skill(_)=>Self::Skill(pb::CharacterSkillLevelUpRsp{char_id,..Default::default()}),
    }}
    fn bytes(mut self,status:i32)->Vec<u8>{match &mut self{
        Self::Level(r)=>{r.status=status;r.encode_to_vec()},
        Self::Skill(r)=>{r.status=status;r.encode_to_vec()},
        Self::Break(r)=>{r.status=status;r.encode_to_vec()},
        Self::Star(r)=>{r.status=status;r.encode_to_vec()},
    }}
}
impl Training{
    pub fn load(root:&Path)->Result<Self>{
        let load=|name:&str|->Result<Value>{Ok(serde_json::from_slice(&std::fs::read(root.join("data").join(name))?)?)};
        let data=crate::economy::explorer::characters(load("Character.json")?)?;
        let items=table(&crate::economy::explorer::items(load("Item.json")?)?,"item")?;
        let mut books=[0;3];
        for (i,book) in books.iter_mut().enumerate(){*book=items[&(190+i as u32)]["relate_i_d"].as_i64().context("XP book")?;}
        let starter=pb::PlayerMainDataRsp::decode(include_bytes!("../content/starter-main.pb").as_slice())?.characters.into_iter().map(|c|(c.character_id,c)).collect();
        let stars=stars::Stars::load(&data,&load("GlobalConfig.json")?,&items)?;
        Ok(Self{roles:table(&data,"character")?,curves:table(&data,"level")?,breaks:table(&data,"level_rule")?,skills:load("CharacterSkills.json")?,stars,starter,books})
    }
    fn level(&self,role:&Value,c:&mut pb::Character,counts:&[i64])->Result<Costs,i32>{
        if counts.is_empty()||counts.len()>3||counts.iter().any(|v|*v<0)||counts.iter().all(|v|*v==0)||c.level>=c.max_level{return Err(3)}
        let curve=self.curves.get(&id(&role["growth_level_i_d"])).and_then(|r|r["level_info"].as_array()).ok_or(12)?;
        let tier=|level|curve.iter().find(|r|id(&r["level"])==level).ok_or(12);
        let mut costs=Costs::new();let mut xp=0i64;
        for (i,&quantity) in counts.iter().enumerate(){
            if quantity>0{costs.insert(190+i as u32,quantity);xp=xp.checked_add(self.books[i].checked_mul(quantity).ok_or(13)?).ok_or(13)?;}
        }
        let rate=tier(c.level)?["exp_to_coin"].as_number().ok_or(12)?.to_string();
        let (whole,fraction)=rate.split_once('.').unwrap_or((&rate,""));
        let numerator=format!("{whole}{fraction}").parse::<i128>().map_err(|_|12)?;
        let denominator=10i128.checked_pow(fraction.len() as u32).ok_or(12)?;
        let fee=i64::try_from(i128::from(xp)*numerator/denominator).map_err(|_|13)?;
        if fee>0{costs.insert(101,fee);}
        let mut left=i128::from(c.exp)+i128::from(xp);
        while c.level<c.max_level{
            let need=id(&tier(c.level)?["need_exp"]);if need==0{return Err(12)}
            if left<i128::from(need){break}
            left-=i128::from(need);c.level+=1;
        }
        c.exp=if c.level==c.max_level{0}else{u32::try_from(left).map_err(|_|3)?};
        Ok(costs)
    }
    fn level_break(&self,role:&Value,c:&mut pb::Character)->Result<Costs,i32>{
        if c.level!=c.max_level{return Err(3)}
        let tier=self.breaks.get(&id(&role["rule_i_d"])).and_then(|v|v["level_rule_info"].as_array()).and_then(|list|list.iter().find(|r|id(&r["top_level"])==c.max_level)).ok_or(3)?;
        c.max_level=id(&tier["top_max_level"]);
        tier["rule_need_item"].as_array().ok_or(12)?.iter().map(|row|Ok((id(&row["need_item_i_d"]),row["need_item_count"].as_i64().ok_or(12)?))).collect()
    }
    fn skill(&self,role:&Value,c:&mut pb::Character,skill:u32)->Result<(Costs,pb::CharacterSkill),i32>{
        let active=["spell_i_ds","ex_spell_i_ds"].iter().filter_map(|f|role[*f].as_array()).flatten().any(|v|id(v)==skill);
        if !active{return Err(3)}
        let steps=self.skills["steps"][skill.to_string()].as_array().filter(|v|!v.is_empty()).ok_or(12)?;
        let old=c.character_skill_list.iter().position(|s|s.skill_id==skill);
        let level=old.map_or(1,|i|c.character_skill_list[i].skill_level.max(1)) as usize;
        if level>=steps.len(){return Err(853)}
        let cost=self.skills["costs"][id(&steps[level-1]).to_string()].as_object().filter(|m|!m.is_empty()).ok_or(3)?;
        let costs=cost.iter().map(|(k,v)|Ok((k.parse().map_err(|_|12)?,v.as_i64().ok_or(12)?))).collect::<Result<Costs,i32>>()?;
        let mut slot=old.map_or_else(pb::CharacterSkill::default,|i|c.character_skill_list[i]);
        slot.skill_id=skill;slot.skill_level=(level+1) as u32;
        if let Some(i)=old{c.character_skill_list[i]=slot}else{c.character_skill_list.push(slot)}
        Ok((costs,slot))
    }
    pub async fn handle(&self,db:&PgPool,scene:&Scene,p:&Peer,r:&Packet)->Result<bool>{
        let (cid,action)=match r.msg_id{
            1035=>{let q=pb::CharacterSkillLevelUpReq::decode(r.body.clone())?;(q.char_id,Action::Skill(q.skill_id))}
            1037=>(pb::CharacterStarUpReq::decode(r.body.clone())?.char_id,Action::Star),
            1039=>{let q=pb::CharacterLevelUpReq::decode(r.body.clone())?;(q.char_id,Action::Level(q.nums))}
            1041=>(pb::CharacterLevelBreakReq::decode(r.body.clone())?.char_id,Action::Break),
            _=>return Ok(false)
        };
        let mut reply=Reply::new(&action,cid);
        let send=|bytes:Vec<u8>|->Result<bool>{p.send(r.msg_id+1,r.packet_id,bytes.into())?;Ok(true)};
        let uid=i64::from(p.player.uid);let mut tx=db.begin().await?;
        let row=sqlx::query("SELECT coalesce(economic_session,epoch) AS session,main_snapshot IS NULL AS starter,
            (SELECT payload FROM of_native_econ_characters WHERE uid=p.uid AND character_id=$3) AS actor
            FROM of_native_players p WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE")
            .bind(uid).bind(p.player.epoch).bind(i64::from(cid)).fetch_one(&mut *tx).await?;
        let receipt=Receipt::new(uid,row.get("session"),r);
        if let Some(raw)=receipt.prior(&mut tx).await?{return send(raw)}
        let mut actor=if let Some(raw)=row.get::<Option<Vec<u8>>,_>("actor"){pb::Character::decode(raw.as_slice())?}
            else if let Some(c)=self.starter.get(&cid).filter(|_|row.get::<bool,_>("starter")){c.clone()}
            else{return send(reply.bytes(430))};
        let Some(role)=self.roles.get(&cid) else{return send(reply.bytes(12))};
        let old_star=actor.star;
        let pack=if let Reply::Star(result)=&mut reply{
            match self.stars.advance(&mut tx,uid,&mut actor,result).await?{
                Ok(pack)=>pack,Err(code)=>return send(Reply::new(&action,cid).bytes(code))
            }
        }else{
          let costs=match (&action,&mut reply){
            (Action::Level(n),_)=>self.level(role,&mut actor,n),
            (Action::Break,_)=>self.level_break(role,&mut actor),
            (Action::Skill(s),Reply::Skill(r))=>self.skill(role,&mut actor,*s).map(|(cost,slot)|{r.skill=Some(slot);cost}),
            _=>unreachable!()
        };
        let costs=match costs{Ok(c)=>c,Err(status)=>return send(Reply::new(&action,cid).bytes(status))};
          match pay(&mut tx,uid,&costs).await?{Ok(pack)=>pack,Err(status)=>return send(Reply::new(&action,cid).bytes(status))}
        };
        match &mut reply{
            Reply::Level(r)=>{r.level=actor.level;r.exp=actor.exp;}
            Reply::Break(r)=>{r.level=actor.level;r.exp=actor.exp;r.max_level=actor.max_level;}
            Reply::Skill(r)=>r.items.clone_from(&pack.items),
            Reply::Star(_)=>{}
        }
        sqlx::query("INSERT INTO of_native_econ_characters(uid,character_id,payload) VALUES($1,$2,$3) ON CONFLICT(uid,character_id) DO UPDATE SET payload=EXCLUDED.payload")
            .bind(uid).bind(i64::from(cid)).bind(actor.encode_to_vec()).execute(&mut *tx).await?;
        let bytes=reply.bytes(1);
        let progress=if matches!(action,Action::Break){crate::progress::increment(&mut tx,uid,134,crate::progress::Audience::Newcomer).await?}else{Vec::new()};
        receipt.save(&mut tx,&bytes).await?;tx.commit().await?;
        if matches!(action,Action::Star){
            p.send(1400,0,pack.encode_to_vec().into())?;
            send(bytes)?;
            if actor.star!=old_star{
                scene.update_actor_if(p,pb::SceneActionType::UpdateEquip as i32,|player|{
                    let Some(team)=player.team.as_mut() else{return false};
                    let mut worn=false;
                    for c in [&mut team.char1,&mut team.char2,&mut team.char3].into_iter().flatten().filter(|c|c.char_id==cid){
                        c.char_star=actor.star;worn=true;
                    }
                    worn
                })?;
            }
        }else{
            send(bytes)?;p.send(1400,0,pack.encode_to_vec().into())?;
            if !matches!(action,Action::Skill(_)){scene.update_training(p,cid,actor.level,actor.max_level);}
        }
        for (id,bytes) in progress{p.send(id,0,bytes.into())?;}
        Ok(true)
    }
}
