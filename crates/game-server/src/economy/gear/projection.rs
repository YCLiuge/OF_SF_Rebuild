use super::*;

pub(super) async fn build(tx:&mut Tx<'_>,uid:i64,fresh:bool,change:&Change)->Result<BTreeMap<u32,pb::SceneCharacter>,sqlx::Error>{
    if !matches!(change,Change::Instances(_)|Change::Actors(_)){return Ok(BTreeMap::new())}
    let mut selected=Vec::new();let mut keys=BTreeSet::new();
    for c in roster(tx,uid,fresh).await?.into_values(){
        let active=c.equipment_presets.iter().find(|p|p.preset_index==c.in_use_equipment_preset_index);
        let relevant=match change{
            Change::Actors(ids)=>ids.contains(&c.character_id),
            Change::Instances(ids)=>active.is_some_and(|p|slots(p).any(|(id,_)|ids.contains(&id))),
            _=>false
        };
        if relevant{
            keys.extend(active.into_iter().flat_map(slots).map(|(id,_)|id));
            selected.push(c);
        }
    }
    let gear=items(tx,uid,true,&keys).await?;
    let inscriptions=gear.values().filter_map(|d|match kind(d)?{(Item::Weapon(w),_,_) if w.inscription1!=0=>Some(w.inscription1),_=>None}).collect();
    let mut details:Vec<_>=gear.into_values().collect();
    details.extend(items(tx,uid,false,&inscriptions).await?.into_values());
    let mut result=BTreeMap::new();
    for actor in selected{
        let character_id=actor.character_id;
        let profile=pb::PlayerMainDataRsp{team:Some(pb::Team{char1:character_id,..Default::default()}),characters:vec![actor],..Default::default()};
        if let Some(slot)=Scene::appearance(&profile,&details).team.and_then(|team|team.char1){result.insert(character_id,slot);}
    }
    Ok(result)
}
pub(super) fn apply(c:&mut pb::SceneCharacter,g:&pb::SceneCharacter)->bool{
    let current=(c.weapon_id,c.weapon_star,c.inscription_id,c.inscription_lv);
    let next=(g.weapon_id,g.weapon_star,g.inscription_id,g.inscription_lv);
    if current==next && c.armors==g.armors && c.posters==g.posters{return false}
    (c.weapon_id,c.weapon_star,c.inscription_id,c.inscription_lv)=next;
    c.armors.clone_from(&g.armors);c.posters.clone_from(&g.posters);true
}

/// Only reward handlers call this, after commit. Avoid scanning player inventory
/// or publishing an actor for duplicate rewards and unequipped inscriptions.
pub(crate) fn sync_rewarded_inscriptions(
    scene: &Scene, p: &Peer, frames: &super::super::Frames,
) -> std::io::Result<()> {
    let mut levels = BTreeMap::<u32, u32>::new();
    for (id, _, body) in frames {
        if *id != 1400 { continue; }
        let pack = pb::PackNotice::decode(body.as_slice()).map_err(std::io::Error::other)?;
        for d in pack.items {
            if let Some(Item::Inscription(i)) = d.main_item.and_then(|m| m.item) {
                if i.weapon_instance_id != 0 {
                    let level = levels.entry(i.inscription_id).or_default();
                    *level = (*level).max(i.level);
                }
            }
        }
    }
    if levels.is_empty() || scene.location(p).is_none() {
        return Ok(());
    }
    scene.update_actor_if(p, pb::SceneActionType::UpdateInscription as i32, |view| {
        let Some(team) = view.team.as_mut() else { return false };
        let mut changed = false;
        for c in [&mut team.char1, &mut team.char2, &mut team.char3].into_iter().flatten() {
            if let Some(&level) = levels.get(&c.inscription_id) {
                if c.inscription_lv < level {
                    c.inscription_lv = level;
                    changed = true;
                }
            }
        }
        changed
    })
}
