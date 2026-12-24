use super::*;

fn weapon(d:&mut pb::ItemDetail)->Option<&mut pb::WeaponInstance>{
    match d.main_item.as_mut()?.item.as_mut()?{Item::Weapon(w)=>Some(w),_=>None}
}
fn stone(d:&mut pb::ItemDetail)->Option<&mut pb::Inscription>{
    match d.main_item.as_mut()?.item.as_mut()?{Item::Inscription(i)=>Some(i),_=>None}
}
pub(super) async fn update(tx:&mut Tx<'_>,uid:i64,key:u32,incoming:Option<u32>,explorer:bool)->Result<ResultFrame,sqlx::Error>{
    let response=|code,target,detail:pb::WeaponInscriptionInlaidRsp| {
        if incoming.is_some(){ResultFrame::new(code,detail)}
        else{ResultFrame::new(code,pb::WeaponInscriptionRemoveRsp{weapon_instance_id:target,..Default::default()})}
    };
    let empty=pb::WeaponInscriptionInlaidRsp::default;
    let Some(mut target)=items(tx,uid,true,&[key].into()).await?.remove(&key) else{return Ok(response(3,0,empty()))};
    let Some(slot)=weapon(&mut target) else{return Ok(response(3,0,empty()))};
    if !explorer && slot.wearer_id == crate::profile::roster::EXPLORER { return Ok(response(3,key,empty())) }
    let prior=slot.inscription1;
    if incoming==Some(0){return Ok(response(3,key,empty()))}
    let dest=incoming.unwrap_or(0);
    if dest==prior{
        let mut detail=empty();
        if incoming.is_some(){detail.weapon_instances.push(slot.clone());}
        return Ok(response(1,key,detail))
    }
    slot.inscription1=dest;
    let ids=[prior,dest].into_iter().filter(|v|*v!=0).collect();
    let mut stones=items(tx,uid,false,&ids).await?;
    let mut changed=vec![(key,true,target)];
    let mut pack=pb::PackNotice{status:1,..Default::default()};
    if dest!=0{
        let Some(mut next)=stones.remove(&dest) else{return Ok(response(13,key,empty()))};
        let Some(ins)=stone(&mut next) else{return Ok(response(13,key,empty()))};
        let Some(costs)=equipment::get()?.inscription_cost(dest) else{return Ok(response(12,key,empty()))};
        if !costs.is_empty(){pack=match pay(tx,uid,costs).await?{Ok(p)=>p,Err(code)=>return Ok(response(code,key,empty()))};}
        let old_key=ins.weapon_instance_id;
        if old_key!=0 && old_key!=key{
            let Some(mut other)=items(tx,uid,true,&[old_key].into()).await?.remove(&old_key) else{return Ok(response(3,key,empty()))};
            let Some(previous)=weapon(&mut other).filter(|w|w.inscription1==dest) else{return Ok(response(3,key,empty()))};
            if !explorer && previous.wearer_id == crate::profile::roster::EXPLORER { return Ok(response(3,key,empty())) }
            previous.inscription1=0;changed.push((old_key,true,other));
        }
        ins.weapon_instance_id=key;changed.push((dest,false,next));
    }
    if prior!=0{
        let Some(mut old)=stones.remove(&prior) else{return Ok(response(3,key,empty()))};
        let Some(old_slot)=stone(&mut old).filter(|s|s.weapon_instance_id==key) else{return Ok(response(3,key,empty()))};
        old_slot.weapon_instance_id=0;changed.push((prior,false,old));
    }
    let mut detail=empty();let mut refresh=BTreeSet::new();
    for (id,instance,item) in changed{
        save_item(tx,uid,id,instance,&item).await?;
        if instance{refresh.insert(id);}
        if incoming.is_some(){
            match kind(&item){Some((Item::Inscription(s),_,_))=>detail.inscriptions.push(*s),
                Some((Item::Weapon(w),_,_))=>detail.weapon_instances.push(w.clone()),_=>{}}
            detail.items.push(item.clone());
        }
        pack.items.push(item);
    }
    let mut result=response(1,key,detail);result.pack=Some(pack);result.change=Change::Instances(refresh);
    Ok(result)
}
