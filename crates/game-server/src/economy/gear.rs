//! Roster equipment reads and mutations use the same instance keys as the bag.
mod projection;
pub(crate) use projection::sync_rewarded_inscriptions;
mod exploration;
pub(crate) use exploration::wear_exploration;
mod inscription;
mod loadouts;
mod posters;
pub(crate) use posters::gallery;
#[cfg(test)]
pub(super) use posters::gallery_claims_regression;
mod disassemble;
use super::{
    decode, equipment, poster_compat,
    payments::{pay, Receipt},
    Tx,
};
use crate::{network::Peer, proto as pb, scene::Scene, wire::Packet};
use pb::item_info::Item;
use prost::Message;
use sqlx::{PgPool, Row};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
};

type Roster = BTreeMap<u32, pb::Character>;
pub(crate) async fn team_inventory(tx:&mut Tx<'_>,uid:i64,main:&pb::PlayerMainDataRsp)->Result<Vec<pb::ItemDetail>,sqlx::Error>{
    let team=main.team.unwrap_or_default();let members=[team.char1,team.char2,team.char3];
    let mut instances=BTreeSet::new();let mut stacks=BTreeSet::new();
    for actor in main.characters.iter().filter(|a|members.contains(&a.character_id)){
        instances.extend(actor.equipment_presets.iter().find(|p|p.preset_index==actor.in_use_equipment_preset_index).into_iter().flat_map(slots).map(|(key,_)|key));
        if actor.gather_weapon!=0{instances.insert(actor.gather_weapon);}
        if let Some(o)=actor.outfit_presets.get(actor.in_use_outfit_preset_index as usize).or_else(||actor.outfit_presets.first()){
            stacks.extend([o.hat,o.hair,o.clothes,o.ornament,o.pend_top,o.pend_chest,o.pend_pelvis,o.pend_up_face,o.pend_down_face,
                          o.pend_left_hand,o.pend_right_hand,o.pend_left_foot,o.pend_right_foot].into_iter().filter(|id|*id!=0).map(i64::from));
        }
    }
    let gear=items(tx,uid,true,&instances).await?;
    for item in gear.values(){
        if let Some((Item::Weapon(w),_,_))=kind(item){if w.inscription1!=0{stacks.insert(i64::from(w.inscription1));}}
    }
    let mut details:Vec<_>=gear.into_values().collect();
    if !stacks.is_empty(){
        let raw:Vec<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND NOT instance AND item_key=ANY($2)")
            .bind(uid).bind(stacks.into_iter().collect::<Vec<_>>()).fetch_all(&mut **tx).await?;
        for bytes in raw{details.push(decode(&bytes)?);}
    }
    Ok(details)
}
fn starter_roster() -> &'static Roster {
    static FRESH: OnceLock<Roster> = OnceLock::new();
    FRESH.get_or_init(|| {
        pb::PlayerMainDataRsp::decode(include_bytes!("../../content/starter-main.pb").as_slice())
            .expect("bundled roster")
            .characters
            .into_iter()
            .map(|c| (c.character_id, c))
            .collect()
    })
}

// A scene character carries a tool template. Only the saved character identifies
// the individual tool and its durability. An explicit cleared slot stays empty.
pub(super) async fn saved_actor(
    tx: &mut Tx<'_>,
    uid: i64,
    id: u32,
) -> Result<Option<pb::Character>, sqlx::Error> {
    let (delta, snapshot): (Option<Vec<u8>>, Option<Vec<u8>>) = sqlx::query_as(
        "SELECT c.payload, CASE WHEN c.uid IS NULL THEN p.main_snapshot END
         FROM of_native_players p LEFT JOIN of_native_econ_characters c
         ON c.uid=p.uid AND c.character_id=$2 WHERE p.uid=$1",
    )
    .bind(uid)
    .bind(i64::from(id))
    .fetch_one(&mut **tx)
    .await?;
    if let Some(raw) = delta {
        return decode(&raw).map(Some);
    }
    if let Some(raw) = snapshot {
        return Ok(decode::<pb::PlayerMainDataRsp>(&raw)?
            .characters
            .into_iter()
            .find(|c| c.character_id == id));
    }
    Ok(starter_roster().get(&id).cloned())
}

pub(crate) async fn roster(tx: &mut Tx<'_>, uid: i64, fresh: bool) -> Result<Roster, sqlx::Error> {
    let (snapshot, rows): (Option<Vec<u8>>, Vec<Vec<u8>>) = sqlx::query_as(
        "SELECT CASE WHEN $2 THEN NULL ELSE main_snapshot END,
                ARRAY(SELECT payload FROM of_native_econ_characters WHERE uid=$1)
         FROM of_native_players WHERE uid=$1",
    )
    .bind(uid)
    .bind(fresh)
    .fetch_one(&mut **tx)
    .await?;
    let mut out = if fresh {
        starter_roster().clone()
    } else if let Some(raw) = snapshot {
        // Older imports may still keep characters only in the main profile.
        decode::<pb::PlayerMainDataRsp>(&raw)?
            .characters
            .into_iter()
            .map(|c| (c.character_id, c))
            .collect()
    } else {
        Roster::new()
    };
    for raw in rows {
        let c = decode::<pb::Character>(&raw)?;
        out.insert(c.character_id, c);
    }
    Ok(out)
}
fn slots(p: &pb::EquipmentPreset) -> impl Iterator<Item = (u32, i32)> + '_ {
    std::iter::once((p.weapon, 2))
        .chain(p.armors.iter().map(|a| (a.armor_id, 3)))
        .chain(p.posters.iter().map(|o| (o.poster_id, 5)))
        .filter(|(id, _)| *id != 0)
}
fn kind(d: &pb::ItemDetail) -> Option<(&Item, u32, i32)> {
    let item = d.main_item.as_ref()?.item.as_ref()?;
    let (id, k) = match item {
        Item::Weapon(w) => (w.instance_id, 2),
        Item::Armor(a) => (a.instance_id, 3),
        Item::Poster(p) => (p.instance_id, 5),
        Item::Inscription(i) => (i.inscription_id, 17),
        _ => return None,
    };
    Some((item, id, k))
}
pub(super) async fn items(
    tx: &mut Tx<'_>,
    uid: i64,
    instance: bool,
    keys: &BTreeSet<u32>,
) -> Result<BTreeMap<u32, pb::ItemDetail>, sqlx::Error> {
    if keys.is_empty() {
        return Ok(BTreeMap::new());
    }
    let ids: Vec<_> = keys.iter().copied().map(i64::from).collect();
    let rows:Vec<(i64,Vec<u8>)>=sqlx::query_as("SELECT item_key,payload FROM of_native_econ_inventory WHERE uid=$1 AND instance=$2 AND item_key=ANY($3)")
        .bind(uid).bind(instance).bind(ids).fetch_all(&mut **tx).await?;
    let mut out = BTreeMap::new();
    for (id, raw) in rows {
        let item: pb::ItemDetail = decode(&raw)?;
        if kind(&item).is_some_and(|(_, key, k)| i64::from(key) == id && (k != 17) == instance) {
            out.insert(id as u32, item);
        }
    }
    Ok(out)
}
async fn save_item(
    tx: &mut Tx<'_>,
    uid: i64,
    id: u32,
    instance: bool,
    item: &pb::ItemDetail,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO of_native_econ_items(uid,item_key,instance,payload) VALUES($1,$2,$3,$4) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=EXCLUDED.payload")
        .bind(uid).bind(i64::from(id)).bind(instance).bind(item.encode_to_vec()).execute(&mut **tx).await?;
    Ok(())
}
pub(super) async fn save_actor(tx: &mut Tx<'_>, uid: i64, actor: &pb::Character) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO of_native_econ_characters(uid,character_id,payload) VALUES($1,$2,$3) ON CONFLICT(uid,character_id) DO UPDATE SET payload=EXCLUDED.payload")
        .bind(uid).bind(i64::from(actor.character_id)).bind(actor.encode_to_vec()).execute(&mut **tx).await?;
    Ok(())
}
async fn equipped(
    tx: &mut Tx<'_>,
    uid: i64,
    actors: &Roster,
) -> Result<pb::GetAllCharacterEquipRsp, sqlx::Error> {
    let mut expected = BTreeMap::<u32, BTreeSet<i32>>::new();
    for (id, k) in actors
        .values()
        .flat_map(|a| &a.equipment_presets)
        .flat_map(slots)
    {
        expected.entry(id).or_default().insert(k);
    }
    let keys = expected.keys().copied().collect();
    let result = items(tx, uid, true, &keys)
        .await?
        .into_iter()
        .filter(|(_,d)| poster_compat::deliver(d))
        .filter_map(|(id, d)| {
            let (_, _, k) = kind(&d)?;
            expected[&id].contains(&k).then_some(d)
        })
        .collect();
    Ok(pb::GetAllCharacterEquipRsp {
        status: 1,
        items: result,
    })
}
enum Change {
    None,
    Instances(BTreeSet<u32>),
    Actors(BTreeSet<u32>),
    Gather(u32, u32),
}
struct ResultFrame {
    status: i32,
    fields: Vec<u8>,
    pack: Option<pb::PackNotice>,
    change: Change,
    events: Vec<u32>,
    notices: Vec<(u32,Vec<u8>)>,
}
impl ResultFrame {
    fn new(status: i32, fields: impl Message) -> Self {
        Self {
            status,
            fields: fields.encode_to_vec(),
            pack: None,
            change: Change::None,
            events:Vec::new(),
            notices:Vec::new(),
        }
    }
    fn bytes(&self) -> Vec<u8> {
        let mut result = Vec::with_capacity(6 + self.fields.len());
        prost::encoding::int32::encode(1, &self.status, &mut result);
        result.extend_from_slice(&self.fields);
        result
    }
}
async fn lock_item(
    tx: &mut Tx<'_>,
    uid: i64,
    q: pb::LockEquipReq,
) -> Result<ResultFrame, sqlx::Error> {
    let reply = |code| ResultFrame::new(code, pb::LockEquipRsp::default());
    let Some(mut item) = items(tx, uid, true, &[q.instance_id].into())
        .await?
        .remove(&q.instance_id)
    else {
        return Ok(reply(3));
    };
    match (
        q.equip_type,
        item.main_item.as_mut().and_then(|v| v.item.as_mut()),
    ) {
        (0, Some(Item::Weapon(w))) => w.is_lock = !w.is_lock,
        (1, Some(Item::Armor(a))) => a.is_lock = !a.is_lock,
        _ => return Ok(reply(3)),
    }
    save_item(tx, uid, q.instance_id, true, &item).await?;
    let mut response = reply(1);
    response.pack = Some(pb::PackNotice {
        status: 1,
        items: vec![item],
        ..Default::default()
    });
    Ok(response)
}
async fn strengthen(
    tx: &mut Tx<'_>,
    uid: i64,
    key: u32,
    weapon: bool,
) -> Result<ResultFrame, sqlx::Error> {
    let response = |code, rank| {
        if weapon {
            ResultFrame::new(
                code,
                pb::WeaponStrengthRsp {
                    weapon_instance_id: key,
                    strength_level: rank,
                    ..Default::default()
                },
            )
        } else {
            ResultFrame::new(
                code,
                pb::ArmorStrengthRsp {
                    armor_instance_id: key,
                    strength_level: rank,
                    ..Default::default()
                },
            )
        }
    };
    let Some(mut item) = items(tx, uid, true, &[key].into()).await?.remove(&key) else {
        return Ok(response(3, 0));
    };
    let (template, level, index, rank, xp) =
        match item.main_item.as_mut().and_then(|i| i.item.as_mut()) {
            Some(Item::Weapon(w)) if weapon => (
                w.weapon_id,
                w.level,
                w.property_index,
                &mut w.strength_level,
                &mut w.strength_exp,
            ),
            Some(Item::Armor(a)) if !weapon => (
                a.armor_id,
                a.level,
                a.property_index,
                &mut a.strength_level,
                &mut a.strength_exp,
            ),
            _ => return Ok(response(3, 0)),
        };
    let costs = match equipment::get()?.strength(weapon, template, level, index, *rank) {
        Ok(v) => v,
        Err(code) => {
            return Ok(response(
                code,
                if matches!(code, 1480 | 1481) {
                    *rank
                } else {
                    0
                },
            ))
        }
    };
    let mut pack = match pay(tx, uid, &costs).await? {
        Ok(p) => p,
        Err(code) => return Ok(response(code, 0)),
    };
    *rank += 1;
    *xp = 0;
    let mut result = response(1, *rank);
    save_item(tx, uid, key, true, &item).await?;
    pack.items.push(item);
    result.pack = Some(pack);
    if !weapon {
        result.change = Change::Instances([key].into());
    }
    Ok(result)
}
async fn gather(
    tx: &mut Tx<'_>,
    uid: i64,
    q: pb::CharacterGatherWeaponUpdateReq,
) -> Result<ResultFrame, sqlx::Error> {
    let reply = |code| ResultFrame::new(code, pb::CharacterGatherWeaponUpdateRsp::default());
    let Some(mut actor) = saved_actor(tx, uid, q.character_id).await? else {
        return Ok(reply(430));
    };
    let (instance, template) = if q.weapon_id == 0 {
        (0, 0)
    } else {
        let found = items(tx, uid, true, &[q.weapon_id].into()).await?;
        match found.get(&q.weapon_id).and_then(kind) {
            Some((Item::Weapon(w), _, _)) if super::gathering_tool(w.weapon_id) => {
                (w.instance_id, w.weapon_id)
            }
            None => {
                // Some pickers send the rod template for both equip and cast.
                let Some(id) = super::life::fishing::owned_instance(tx, uid, &actor, q.weapon_id).await?
                else {
                    return Ok(reply(1443));
                };
                (id, q.weapon_id)
            }
            _ => return Ok(reply(1443)),
        }
    };
    let mut response = reply(1);
    if actor.gather_weapon != instance {
        actor.gather_weapon = instance;
        save_actor(tx, uid, &actor).await?;
        response.change = Change::Gather(q.character_id, template);
    }
    Ok(response)
}
pub(crate) async fn handle(
    db: &PgPool,
    scene: &Scene,
    p: &Peer,
    r: &Packet,
) -> anyhow::Result<bool> {
    let uid = i64::from(p.player.uid);
    let mut tx = db.begin().await?;
    let row=sqlx::query("SELECT coalesce(economic_session,epoch) AS session,main_snapshot IS NULL AS fresh FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE")
        .bind(uid).bind(p.player.epoch).fetch_one(&mut *tx).await?;
    let send = |bytes: Vec<u8>| -> anyhow::Result<bool> {
        p.send(r.msg_id + 1, r.packet_id, bytes.into())?;
        Ok(true)
    };
    let fresh = row.get("fresh");
    let explorer = crate::profile::roster::explorer_enabled(&p.resource_version);
    if r.msg_id == 1415 {
        pb::GetAllCharacterEquipReq::decode(r.body.clone())?;
        let actors = roster(&mut tx, uid, fresh).await?;
        return send(equipped(&mut tx, uid, &actors).await?.encode_to_vec());
    }
    let receipt = Receipt::new(uid, row.get("session"), r);
    if r.msg_id!=1425{
        if let Some(bytes) = receipt.prior(&mut tx).await? { return send(bytes); }
    }
    let result = match r.msg_id {
        1417=>{let q=pb::CharacterEquipUpdateReq::decode(r.body.clone())?;
            loadouts::update(&mut tx,uid,q.char_id,fresh,loadouts::Request::Edit(q.equipment_preset),explorer).await?}
        1419=>{let q=pb::CharacterEquipPresetSwitchReq::decode(r.body.clone())?;
            loadouts::update(&mut tx,uid,q.char_id,fresh,loadouts::Request::Switch(q.preset_index),explorer).await?}
        1427 => lock_item(&mut tx, uid, pb::LockEquipReq::decode(r.body.clone())?).await?,
        1421 => posters::upgrade(&mut tx,uid,fresh,decode(&r.body)?).await?,
        1425 => posters::claim(&mut tx,uid,decode(&r.body)?).await?,
        1701 => {
            let q=pb::WeaponInscriptionInlaidReq::decode(r.body.clone())?;
            inscription::update(&mut tx,uid,q.weapon_instance_id,Some(q.inscription_id),explorer).await?
        }
        1703 => inscription::update(&mut tx,uid,pb::WeaponInscriptionRemoveReq::decode(r.body.clone())?.weapon_instance_id,None,explorer).await?,
        1955 => {
            gather(
                &mut tx,
                uid,
                pb::CharacterGatherWeaponUpdateReq::decode(r.body.clone())?,
            )
            .await?
        }
        1957 => disassemble::apply(&mut tx,uid,fresh,decode(&r.body)?).await?,
        1961 => {
            strengthen(
                &mut tx,
                uid,
                pb::WeaponStrengthReq::decode(r.body.clone())?.weapon_instance_id,
                true,
            )
            .await?
        }
        1963 => {
            strengthen(
                &mut tx,
                uid,
                pb::ArmorStrengthReq::decode(r.body.clone())?.armor_instance_id,
                false,
            )
            .await?
        }
        _ => return Ok(false),
    };
    let bytes = result.bytes();
    if result.status != 1 {
        return send(bytes);
    }
    let refreshed=projection::build(&mut tx,uid,fresh,&result.change).await?;
    let mut progress=result.notices;
    for event in result.events{progress.extend(crate::progress::increment(&mut tx,uid,event,crate::progress::Audience::Book).await?);}
    if matches!(r.msg_id,1961|1963){progress.extend(crate::progress::increment(&mut tx,uid,123,crate::progress::Audience::Newcomer).await?);}
    if r.msg_id!=1425 {receipt.save(&mut tx, &bytes).await?;}
    tx.commit().await?;
    if let Some(pack) = result.pack {
        p.send(1400, 0, pack.encode_to_vec().into())?;
    }
    if !matches!(result.change, Change::None) {
        scene.update_equipment_view(
            p,
            pb::SceneActionType::UpdateEquip as i32,
            matches!(result.change, Change::Gather(..)|Change::Actors(_)),
            |view| {
                let Some(team) = view.team.as_mut() else {
                    return false;
                };
                let mut changed = false;
                for c in [&mut team.char1, &mut team.char2, &mut team.char3]
                    .into_iter()
                    .flatten()
                {
                    if let Some(gear)=refreshed.get(&c.char_id){changed |= projection::apply(c,gear);}
                    if let Change::Gather(id, template) = result.change {
                        if id == c.char_id {
                            c.gather_weapon = template;
                            changed = true;
                        }
                    }
                }
                changed
            },
        )?;
    }
    for (id,body) in progress{p.send(id,0,body.into())?;}
    send(bytes)
}
