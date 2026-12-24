use super::*;

fn normalize(p:&pb::EquipmentPreset)->Option<pb::EquipmentPreset>{
    if p.preset_index>=3{return None}
    fn fill<const N:usize>(entries:impl Iterator<Item=(i32,u32)>)->Option<[u32;N]>{
        let mut slots=[0;N];
        for (index,item) in entries{
            // Clients can send repeated zero-valued placeholders. They carry no equipment.
            if item==0 {continue}
            let slot=slots.get_mut(usize::try_from(index).ok()?)?;
            if *slot!=0 {return None}
            *slot=item;
        }
        Some(slots)
    }
    let armor=fill::<4>(p.armors.iter().map(|a|(a.equip_type,a.armor_id)))?;
    let posters=fill::<3>(p.posters.iter().map(|a|(a.poster_index,a.poster_id)))?;
    Some(pb::EquipmentPreset{preset_index:p.preset_index,weapon:p.weapon,
        armors:armor.into_iter().enumerate().map(|(i,armor_id)|pb::ArmorInfo{equip_type:i as i32,armor_id}).collect(),
        posters:posters.into_iter().enumerate().map(|(i,poster_id)|pb::PosterInfo{poster_index:i as i32,poster_id}).collect()})
}
pub(super) fn canonical(c:&mut pb::Character)->Option<()>{
    if c.in_use_equipment_preset_index>=3{return None}
    let mut presets:BTreeMap<_,_>=BTreeMap::new();
    for p in &c.equipment_presets{if presets.insert(p.preset_index,normalize(p)?).is_some(){return None}}
    c.equipment_presets=(0..3).map(|index|presets.remove(&index).unwrap_or_else(||normalize(&pb::EquipmentPreset{preset_index:index,..Default::default()}).unwrap())).collect();
    Some(())
}
fn wearer(item:&mut pb::ItemDetail)->Option<&mut u32>{
    match item.main_item.as_mut()?.item.as_mut()?{
        Item::Weapon(w)=>Some(&mut w.wearer_id),Item::Armor(a)=>Some(&mut a.wearer_id),Item::Poster(p)=>Some(&mut p.wearer_id),_=>None
    }
}
fn clear_preset(p: &mut pb::EquipmentPreset, keys: &BTreeSet<u32>) {
    if keys.contains(&p.weapon) { p.weapon = 0; }
    for armor in &mut p.armors {
        if keys.contains(&armor.armor_id) { armor.armor_id = 0; }
    }
    for poster in &mut p.posters {
        if keys.contains(&poster.poster_id) { poster.poster_id = 0; }
    }
}
fn clear(c:&mut pb::Character,keys:&BTreeSet<u32>){
    for preset in &mut c.equipment_presets {
        clear_preset(preset, keys);
    }
}
fn same_slot(old: &pb::EquipmentPreset, new: &pb::EquipmentPreset, id: u32, tag: i32) -> bool {
    match tag {
        2 => old.weapon == id && new.weapon == id,
        3 => old.armors.iter().zip(&new.armors).any(|(a, b)| a.armor_id == id && b.armor_id == id),
        5 => old.posters.iter().zip(&new.posters).any(|(a, b)| a.poster_id == id && b.poster_id == id),
        _ => false,
    }
}
pub(super) enum Request{Edit(Option<pb::EquipmentPreset>),Switch(u32)}
// Old clients see wearer_id = 0 for the unavailable explorer. Check both
// authoritative sources before switching or writing even an inactive preset.
// A migrated save may have only one of the two ownership markers.
fn reserved(
    keys: &BTreeSet<u32>,
    bag: &BTreeMap<u32, pb::ItemDetail>,
    hidden: Option<&pb::Character>,
) -> bool {
    use crate::profile::roster::EXPLORER;
    keys.iter().any(|id| match bag.get(id).and_then(kind) {
        Some((Item::Weapon(w), _, _)) => w.wearer_id == EXPLORER,
        Some((Item::Armor(a), _, _)) => a.wearer_id == EXPLORER,
        Some((Item::Poster(p), _, _)) => p.wearer_id == EXPLORER,
        _ => false,
    }) || hidden.is_some_and(|c| c.equipment_presets.iter()
        .filter(|p| p.preset_index == c.in_use_equipment_preset_index)
        .flat_map(slots)
        .any(|(id, _)| keys.contains(&id)))
}

#[test]
fn explorer_equipped_instances_stay_reserved_after_owner_projection() {
    use crate::profile::roster::{inventory_view, EXPLORER};
    let mut bag: BTreeMap<_, _> = [
        (21, Item::Weapon(pb::WeaponInstance {
            instance_id: 21, wearer_id: EXPLORER, ..Default::default()
        })),
        (31, Item::Armor(pb::ArmorInstance {
            instance_id: 31, wearer_id: EXPLORER, ..Default::default()
        })),
        (51, Item::Poster(pb::PosterInstance { instance_id: 51, wearer_id: EXPLORER, ..Default::default() })),
    ].into_iter().map(|(id, item)| (id, pb::ItemDetail {
        main_item: Some(pb::ItemInfo { item: Some(item), ..Default::default() }),
        ..Default::default()
    })).collect();
    let mut visible: Vec<_> = bag.values().cloned().collect();
    inventory_view(&mut visible, "");
    assert!(visible.iter_mut().all(|d| *wearer(d).unwrap() == 0));
    let actor = pb::Character {
        character_id: EXPLORER, in_use_equipment_preset_index: 1,
        equipment_presets: vec![pb::EquipmentPreset {
            preset_index: 1, weapon: 21,
            armors: vec![pb::ArmorInfo { equip_type: 0, armor_id: 31 }],
            posters: vec![pb::PosterInfo { poster_index: 0, poster_id: 51 }],
        }], ..Default::default()
    };
    for key in [21, 31, 51] {
        let requested = BTreeSet::from([key]);
        assert!(reserved(&requested, &bag, None));
        // Imported pre-wearer saves can retain only the active preset.
        *wearer(bag.get_mut(&key).unwrap()).unwrap() = 0;
        assert!(reserved(&requested, &bag, Some(&actor)));
    }
    assert!(!reserved(&BTreeSet::from([22, 32, 52]), &bag, Some(&actor)));
}

pub(super) async fn update(tx:&mut Tx<'_>,uid:i64,cid:u32,fresh:bool,req:Request,explorer:bool)->Result<ResultFrame,sqlx::Error>{
    use crate::profile::roster::EXPLORER;
    let switch=matches!(req,Request::Switch(_));
    let failure=||if switch{ResultFrame::new(3,pb::CharacterEquipPresetSwitchRsp::default())}else{ResultFrame::new(3,pb::CharacterEquipUpdateRsp::default())};
    if !explorer && cid == EXPLORER { return Ok(failure()) }
    let mut actors=roster(tx,uid,fresh).await?;
    let Some(mut actor)=actors.remove(&cid) else{return Ok(failure())};
    if canonical(&mut actor).is_none(){return Ok(failure())}
    let active=actor.in_use_equipment_preset_index;
    let previous:BTreeMap<_,_>=slots(&actor.equipment_presets[active as usize]).collect();
    let (index, edited) = match req {
        Request::Switch(index) if index<3 => (index, None),
        Request::Edit(Some(p)) => {
            let Some(p) = normalize(&p) else { return Ok(failure()) };
            (p.preset_index, Some(p))
        }
        _=>return Ok(failure())
    };
    let stored = &actor.equipment_presets[index as usize];
    let mut dest = edited.unwrap_or_else(|| stored.clone());
    let all_keys=slots(&dest).map(|(id,_)|id).chain(previous.keys().copied())
        .chain(poster_compat::referenced(actors.values().chain(std::iter::once(&actor)))).collect();
    let mut bag=items(tx,uid,true,&all_keys).await?;
    let omitted=poster_compat::omitted(bag.values());
    poster_compat::restore(stored,&mut dest,&omitted);
    let mut expected:Vec<_>=slots(&dest).collect();
    let mut keys:BTreeSet<_>=expected.iter().map(|(id,_)|*id).collect();
    if keys.len()!=expected.len(){return Ok(failure())}
    if !explorer && reserved(&keys, &bag, actors.get(&EXPLORER)) { return Ok(failure()) }
    let catalog=equipment::get()?;
    let mut obsolete = BTreeSet::new();
    for &(id,k) in &expected{
        if k==5 && omitted.contains(&id) {
            if !same_slot(stored,&dest,id,k) {return Ok(failure())}
            continue;
        }
        let Some(info) = bag.get(&id).and_then(|v| v.main_item.as_ref()) else {
            // The wire sends the complete preset back when changing one slot.
            // A removed instance in the very same stored slot must not block
            // another slot's change or restore an item that no longer exists.
            if same_slot(stored, &dest, id, k) {
                obsolete.insert(id);
                continue;
            }
            return Ok(failure());
        };
        let Some((_,actual,template))=info.item.as_ref().map(|v|match v{
            Item::Weapon(w)=>(w.instance_id,2,w.weapon_id),Item::Armor(a)=>(a.instance_id,3,a.armor_id),
            Item::Poster(p)=>(p.instance_id,5,p.poster_id),_=>(0,0,0)
        }) else{return Ok(failure())};
        let slot=dest.armors.iter().find(|s|s.armor_id==id).map_or(0,|s|s.equip_type);
        if actual!=k || !catalog.instance_matches(k,info.item_id,template) || !catalog.compatible(cid,k,template,slot){return Ok(failure())}
    }
    clear_preset(&mut dest, &obsolete);
    expected.retain(|(id, _)| !obsolete.contains(id));
    keys.retain(|id| !obsolete.contains(id));
    actor.equipment_presets[index as usize] = dest;
    if !switch && active!=index{
        save_actor(tx,uid,&actor).await?;
        poster_compat::mask(std::slice::from_mut(&mut actor),&omitted);
        return Ok(ResultFrame::new(1,pb::CharacterEquipUpdateRsp{character:vec![actor],..Default::default()}))
    }
    actor.in_use_equipment_preset_index=index;
    let mut changes=vec![actor];
    let mut transfers=BTreeMap::<u32,BTreeSet<u32>>::new();
    let mut changed_items=Vec::new();
    let mut acquired=BTreeSet::new();
    for &(key,k) in &expected{
        let owner=wearer(bag.get_mut(&key).expect("validated instance")).expect("validated equipment type");
        if *owner!=cid{
            if actors.contains_key(owner){transfers.entry(*owner).or_default().insert(key);}
            *owner=cid;changed_items.push(key);acquired.insert(k);
        }
    }
    for (other,mut c) in actors{
        let mut stale=transfers.remove(&other).unwrap_or_default();
        if let Some(p)=c.equipment_presets.iter().find(|p|p.preset_index==c.in_use_equipment_preset_index){
            stale.extend(slots(p).filter_map(|(key,_)|keys.contains(&key).then_some(key)));
        }
        if !stale.is_empty(){
            if canonical(&mut c).is_none(){return Ok(failure())}
            clear(&mut c,&stale);changes.push(c);
        }
    }
    for (&key,&k) in previous.iter().filter(|(key,_)|!keys.contains(key)){
        if let Some(item)=bag.get_mut(&key){
            if kind(item).is_some_and(|(_,_,tag)|tag==k) && wearer(item).is_some_and(|v|{if *v==cid{*v=0;true}else{false}}){changed_items.push(key);}
        }
    }
    for c in &changes{save_actor(tx,uid,c).await?;}
    for &key in &changed_items{save_item(tx,uid,key,true,&bag[&key]).await?;}
    // Only project the response copies, after saving the original presets.
    poster_compat::mask(&mut changes,&omitted);
    expected.retain(|(id,_)| !omitted.contains(id));
    changed_items.retain(|id| !omitted.contains(id));
    let changed_actors=changes.iter().map(|c|c.character_id).collect();
    let mut response=if switch{
        let list=expected.iter().map(|(id,_)|*id).chain(changed_items.iter().copied().filter(|v|!keys.contains(v)))
            .map(|id|bag[&id].clone()).collect();
        let mut reply=ResultFrame::new(1,pb::CharacterEquipPresetSwitchRsp{preset_index:index,items:list,..Default::default()});
        if changes.len()>1 || !obsolete.is_empty(){
            let cards=changes.into_iter().skip(usize::from(obsolete.is_empty())).map(|c|pb::ItemDetail{main_item:Some(pb::ItemInfo{
                item_id:c.character_id,item_tag:pb::EBagItemTag::Card as i32,item:Some(Item::Character(c)),..Default::default()}),..Default::default()}).collect();
            reply.pack=Some(pb::PackNotice{status:1,items:cards,..Default::default()});
        }
        reply
    }else{ResultFrame::new(1,pb::CharacterEquipUpdateRsp{character:changes,items:changed_items.into_iter().map(|key|bag[&key].clone()).collect(),..Default::default()})};
    response.change=Change::Actors(changed_actors);
    response.events=acquired.into_iter().map(|tag|match tag{2=>145,3=>122,_=>155}).collect();
    Ok(response)
}
