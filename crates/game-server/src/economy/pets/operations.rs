use super::*;
use crate::{economy::{operation_session,payments::Receipt},network::Peer,proto as pb,scene::Scene,wire::Packet};
use std::collections::BTreeMap as Map;
use sqlx::Acquire;

pub(super) struct CaptureRules{
    monsters:Map<u32,u32>,catchers:Map<u32,u32>,areas:Map<u32,BTreeSet<u32>>,
    releases:Map<u32,Vec<u32>>,pools:Map<u32,Vec<(u32,i64)>>,
}
impl CaptureRules{
    pub(super) fn load(dir:&Path,pet:&Value)->Result<Self,sqlx::Error>{
        let read=|s:&str|->Result<Value,sqlx::Error>{serde_json::from_slice(&std::fs::read(dir.join("data").join(format!("{s}.json")))?).map_err(|_|invalid("invalid capture resources"))};
        let num=|r:&Value,k:&str|r[k].as_u64().unwrap_or_default() as u32;
        let monsters=read("PetCaptureMonsters")?["monsters"].as_object().ok_or_else(||invalid("missing capture manifest"))?.iter().map(|(k,v)|Ok((k.parse().map_err(|_|invalid("invalid monster"))?,v.as_u64().ok_or_else(||invalid("missing species"))? as u32))).collect::<Result<_,sqlx::Error>>()?;
        let catchers=read("Expression")?["catcher"]["datas"].as_array().ok_or_else(||invalid("missing catchers"))?.iter().map(|r|(num(r,"need_item_i_d"),num(r,"need_item_count"))).collect();
        let areas=read("Area")?["area_data"]["datas"].as_array().ok_or_else(||invalid("missing catch areas"))?.iter().map(|r|(num(r,"i_d"),r["area_data_group"].as_array().into_iter().flatten().map(|a|num(a,"area_i_d")).collect())).collect::<Map<_,_>>();
        let outdoors=read("Scene")?["scene"]["datas"].as_array().ok_or_else(||invalid("missing capture scenes"))?.iter().filter(|r|num(r,"new_scene_type")==1).map(|r|num(r,"i_d")).collect::<Vec<_>>();
        let areas=outdoors.into_iter().map(|s|(s,areas.get(&s).cloned().unwrap_or_default())).collect();
        let releases=pet["pet"]["datas"].as_array().unwrap().iter().map(|r|(num(r,"i_d"),r["release_reward"].as_array().into_iter().flatten().filter_map(|v|v.as_u64().map(|k|k as u32)).collect())).collect();
        let pools=pet["release_reward"]["datas"].as_array().ok_or_else(||invalid("missing pet releases"))?.iter().map(|r|(num(r,"i_d"),r["release_reward_item"].as_array().into_iter().flatten().map(|o|(num(o,"release_reward_i_d"),num(o,"release_reward_count").into())).collect())).collect();
        Ok(Self{monsters,catchers,areas,releases,pools})
    }
}
fn pet(d:&ItemDetail)->Option<&PetInstance>{match d.main_item.as_ref()?.item.as_ref()?{Item::Pet(p)=>Some(p),_=>None}}
async fn owned(tx:&mut Tx<'_>,uid:i64,id:u32)->Result<Option<ItemDetail>,sqlx::Error>{
    let raw:Option<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND instance AND item_key=$2").bind(uid).bind(i64::from(id)).fetch_optional(&mut **tx).await?;
    Ok(raw.as_deref().map(decode).transpose()?.filter(|d|pet(d).is_some_and(|p|p.instance_id==id)))
}
async fn store(tx:&mut Tx<'_>,uid:i64,key:u32,value:&ItemDetail)->Result<(),sqlx::Error>{
    sqlx::query("INSERT INTO of_native_econ_items(uid,instance,item_key,payload) VALUES($1,true,$2,$3) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload").bind(uid).bind(i64::from(key)).bind(value.encode_to_vec()).execute(&mut **tx).await?;Ok(())
}
fn pack(items:Vec<ItemDetail>)->(u32,u32,Vec<u8>){(1400,0,pb::PackNotice{status:OK,items,..Default::default()}.encode_to_vec())}
async fn capture(tx:&mut Tx<'_>,uid:i64,scene:u32,q:pb::PetCaptureReq,r:&mut pb::PetCaptureRsp,out:&mut Frames)->Result<i32,sqlx::Error>{
    let c=&rules()?.capture;let (Some(species),Some(qty),Some(tool),Some(areas))=(c.monsters.get(&q.monster_id),c.catchers.get(&q.catcher_id),catalog::get()?.items.get(&q.catcher_id),c.areas.get(&scene))else{return Ok(3)};
    if tool.tag!=55||q.hp==0||q.hp>q.max_hp||q.catch_area_id!=0&&!areas.contains(&q.catch_area_id){return Ok(3)}
    if !has_room(tx,uid,1).await?{return Ok(1812)}
    let mut trade=Trade::load(tx,uid,&[q.catcher_id.into()]).await?;if let Err(s)=trade.change(q.catcher_id,-i64::from(*qty)){return Ok(s)}
    let rate=match tool.quality{1=>0.3,2=>0.5,3=>0.7,4=>1.,_=>return Ok(12)};
    r.success=q.catcher_id==200100007||OsRng.gen_bool(rate);
    if r.success{
        let Some(rule)=catalog::get()?.items.get(species)else{return Ok(12)};let key=match super::super::equipment::next_id(&mut trade.high){Ok(k)=>k,Err(s)=>return Ok(s)};
        let stamp:i64=sqlx::query_scalar("SELECT floor(extract(epoch FROM transaction_timestamp()))::bigint").fetch_one(&mut **tx).await?;
        let mut d=match roll(*species,key,rule.quality,stamp){Ok(d)=>d,Err(s)=>return Ok(s)};
        let Some(Item::Pet(p))=d.main_item.as_mut().and_then(|m|m.item.as_mut())else{return Ok(12)};p.catch_scene_id=scene;p.catch_area_id=q.catch_area_id;
        store(tx,uid,key,&d).await?;sqlx::query("INSERT INTO of_native_econ_owned VALUES($1,$2) ON CONFLICT DO NOTHING").bind(uid).bind(i64::from(*species)).execute(&mut **tx).await?;r.items.push(d.clone());out.push(pack(vec![d]));
    }
    out.push((1400,0,trade.save(tx,uid).await?.encode_to_vec()));Ok(OK)
}
async fn release(tx:&mut Tx<'_>,uid:i64,active:u32,q:pb::PetDecomposeReq,r:&mut pb::PetDecomposeRsp,out:&mut Frames)->Result<i32,sqlx::Error>{
    let ids=&q.pet_instance_ids;let unique=ids.iter().copied().collect::<BTreeSet<_>>();if ids.is_empty()||unique.len()!=ids.len()||unique.contains(&active){return Ok(3)}
    let c=&rules()?.capture;let mut amounts:Vec<(u32,i64)>=vec![];
    for id in ids{let Some(d)=owned(tx,uid,*id).await?else{return Ok(1811)};let Some(groups)=c.releases.get(&d.main_item.as_ref().unwrap().item_id)else{return Ok(12)};
        for g in groups{let Some(&(key,n))=c.pools.get(g).and_then(|p|p.choose(&mut OsRng))else{return Ok(12)};if let Some(row)=amounts.iter_mut().find(|r|r.0==key){row.1+=n}else{amounts.push((key,n))}}
    }
    let mut t=Trade::load(tx,uid,&amounts.iter().map(|r|i64::from(r.0)).collect::<Vec<_>>()).await?;
    for &(key,n) in &amounts{if let Err(s)=t.change(key,n){return Ok(s)}let mut delta=t.current(key).unwrap().clone();if let Some(Item::BaseItem(b))=delta.main_item.as_mut().and_then(|m|m.item.as_mut()){b.num=n;}r.items.push(delta);}
    let ids=ids.iter().copied().map(i64::from).collect::<Vec<_>>();sqlx::query("WITH remove AS (DELETE FROM of_native_econ_items WHERE uid=$1 AND instance AND item_key=ANY($2)) INSERT INTO of_native_econ_removed SELECT $1,true,unnest($2::bigint[]) ON CONFLICT DO NOTHING").bind(uid).bind(&ids).execute(&mut **tx).await?;
    r.pet_instance_ids=q.pet_instance_ids;let mut p=t.save(tx,uid).await?;p.items.sort_by_key(|i|amounts.iter().position(|r|Some(r.0)==i.main_item.as_ref().map(|m|m.item_id)));out.push((1400,0,p.encode_to_vec()));Ok(OK)
}
pub(crate) async fn pet_request(db:&PgPool,scene:&Scene,p:&Peer,q:&Packet)->Result<Frames,sqlx::Error>{
    let uid=i64::from(p.player.uid);let mut tx=db.begin().await?;let session=operation_session(&mut tx,uid,p.player.epoch).await?;let receipt=Receipt::new(uid,session,q);
    if let Some(raw)=receipt.prior(&mut tx).await?{tx.commit().await?;return Ok(vec![(q.msg_id+1,q.packet_id,raw)])}
    let active:i64=sqlx::query_scalar("SELECT exploration_pet FROM of_native_players WHERE uid=$1").bind(uid).fetch_one(&mut *tx).await?;let mut out=vec![];let mut visual=None;
    let mut save=tx.begin().await?;let (status,bytes)=match q.msg_id{
        4531=>{let mut r=pb::PetCaptureRsp::default();r.status=capture(&mut save,uid,scene.location(p).map(|s|s.0).unwrap_or_default(),decode(&q.body)?,&mut r,&mut out).await?;(r.status,r.encode_to_vec())}
        4533=>{let v:pb::PetRenameReq=decode(&q.body)?;let mut r=pb::PetRenameRsp::default();r.status='check:{let Some(mut d)=owned(&mut save,uid,v.pet_instance_id).await?else{break 'check 1811};
            let Some(name)=names::prepare(&v.name,|value|p.permits_profile_text(value))else{break 'check 3};let Some(Item::Pet(pet))=d.main_item.as_mut().and_then(|m|m.item.as_mut())else{break 'check 1811};
            pet.name=name.clone();if active==i64::from(v.pet_instance_id){visual=Some((pet.item_id,name.clone()));}r.name=name;r.pet_instance_id=v.pet_instance_id;store(&mut save,uid,v.pet_instance_id,&d).await?;out.push(pack(vec![d]));OK};(r.status,r.encode_to_vec())}
        4535=>{let mut r=pb::PetDecomposeRsp::default();r.status=release(&mut save,uid,active as u32,decode(&q.body)?,&mut r,&mut out).await?;(r.status,r.encode_to_vec())}
        4541=>{let v:pb::ChangePetReq=decode(&q.body)?;let mut r=pb::ChangePetRsp::default();r.status='check:{let target=if v.pet_instance_id==0{(0,String::new())}else{let Some(d)=owned(&mut save,uid,v.pet_instance_id).await?else{break 'check 1811};let v=pet(&d).unwrap();(v.item_id,v.name.clone())};
            if active!=i64::from(v.pet_instance_id){sqlx::query("UPDATE of_native_players SET exploration_pet=$2 WHERE uid=$1").bind(uid).bind(i64::from(v.pet_instance_id)).execute(&mut *save).await?;visual=Some(target);}r.pet_instance_id=v.pet_instance_id;OK};(r.status,r.encode_to_vec())}
        _=>return Err(invalid("unknown companion operation"))
    };
    if status==OK{receipt.save(&mut save,&bytes).await?;save.commit().await?;}else{save.rollback().await?;out.clear();}
    tx.commit().await?;
    if let Some((id,name))=visual{for (i,no,b) in out.drain(..){p.send(i,no,b.into())?;}scene.update_equipment_view(p,26,false,|actor|{actor.pet_item_id=id;actor.pet_name=name;true})?;}
    out.push((q.msg_id+1,q.packet_id,bytes));Ok(out)
}
