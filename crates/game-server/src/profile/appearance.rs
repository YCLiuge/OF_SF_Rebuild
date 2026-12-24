use super::*;
use std::{collections::HashSet,path::Path};

pub(super) struct Accessories{cases:HashSet<u32>}
impl Accessories{
    pub fn load(root:&Path)->anyhow::Result<Self>{
        let cfg:serde_json::Value=serde_json::from_slice(&std::fs::read(root.join("data/Phone.json"))?)?;
        let rows=cfg["phone"]["datas"].as_array().ok_or_else(||anyhow::anyhow!("Phone.phone.datas"))?;
        Ok(Self{cases:rows.iter().filter(|v|v["asset_path"].as_str().is_some_and(|s|!s.is_empty()))
            .filter_map(|v|v["i_d"].as_u64().and_then(|id|u32::try_from(id).ok())).collect()})
    }
    async fn owned(&self,db:&PgPool,uid:i64,id:u32,tag:pb::EBagItemTag)->io::Result<bool>{
        if id==0 || match tag{
            pb::EBagItemTag::PhoneCase=>!self.cases.contains(&id),
            pb::EBagItemTag::WallPaper=>matches!(id,8055|8058|8200|8305),
            _=>matches!(id,5180|5439..=5470|7136|7137|7253..=7260),
        }{return Ok(false)}
        let raw:Option<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND NOT instance AND item_key=$2")
            .bind(uid).bind(i64::from(id)).fetch_optional(db).await.map_err(io::Error::other)?;
        let Some(raw)=raw else{return Ok(false)};
        let item=pb::ItemDetail::decode(raw.as_slice()).map_err(io::Error::other)?.main_item;
        Ok(item.is_some_and(|i|i.item_id==id && i.item_tag==tag as i32 && matches!(i.item,Some(pb::item_info::Item::BaseItem(v)) if v.num>0)))
    }
    pub async fn handle(&self,db:&PgPool,scene:&Scene,p:&Peer,r:&Packet)->io::Result<()>{
        let uid=i64::from(p.player.uid);
        match r.msg_id{
            1517=>{
                let id=pb::ChangePhoneBackgroundReq::decode(r.body.clone()).map_err(io::Error::other)?.phone_background;
                let ok=self.owned(db,uid,id,pb::EBagItemTag::WallPaper).await?;
                if ok{sqlx::query("UPDATE of_native_players SET wallpaper=$2 WHERE uid=$1").bind(uid).bind(i64::from(id)).execute(db).await.map_err(io::Error::other)?;}
                send(p,1518,r.packet_id,pb::ChangePhoneBackgroundRsp{status:if ok{1}else{1332},phone_background:if ok{id}else{0}})
            }
            1539=>{
                let id=pb::ChangePhoneCaseReq::decode(r.body.clone()).map_err(io::Error::other)?.phone_case;
                let id=if id==0{7000}else{id};
                let ok=self.owned(db,uid,id,pb::EBagItemTag::PhoneCase).await?;
                if ok{
                    sqlx::query("UPDATE of_native_players SET phone_case=$2 WHERE uid=$1").bind(uid).bind(i64::from(id)).execute(db).await.map_err(io::Error::other)?;
                    if scene.location(p).is_some(){scene.update_actor(p,pb::SceneActionType::UpdatePhoneCase as i32,|view|view.phone_case=id)?;}
                }
                send(p,1540,r.packet_id,pb::ChangePhoneCaseRsp{status:if ok{1}else{3},phone_case:if ok{id}else{0}})
            }
            2631=>{
                let data=pb::UpdatePlayerAppearanceReq::decode(r.body.clone()).map_err(io::Error::other)?.appearance;
                let result=if let Some(v)=data{
                    (v.avatar_frame==0||self.owned(db,uid,v.avatar_frame,pb::EBagItemTag::AvatarFrame).await?) &&
                    (v.pendant==0||self.owned(db,uid,v.pendant,pb::EBagItemTag::Pendant).await?)
                }else{false};
                if let Some(v)=data.filter(|_|result){
                    sqlx::query("UPDATE of_native_players SET avatar_frame=$2,pendant=$3 WHERE uid=$1").bind(uid).bind(i64::from(v.avatar_frame)).bind(i64::from(v.pendant)).execute(db).await.map_err(io::Error::other)?;
                    if scene.location(p).is_some(){scene.update_actor(p,pb::SceneActionType::UpdateAppearance as i32,|view|view.avatar_frame=v.avatar_frame)?;}
                }
                send(p,2632,r.packet_id,pb::UpdatePlayerAppearanceRsp{status:if result{1}else{3},appearance:data.filter(|_|result)})
            }
            _=>team(db,scene,p,r).await,
        }
    }
}
pub(super) fn overlay(row:&sqlx::postgres::PgRow,main:&mut pb::PlayerMainDataRsp)->io::Result<()>{
    if let Some(v)=row.get::<Option<i64>,_>("phone_case"){main.phone_case=v as u32;}
    if let Some(v)=row.get::<Option<i64>,_>("wallpaper"){main.phone_background=v as u32;}
    if let Some(v)=row.get::<Option<i64>,_>("avatar_frame"){main.appearance.get_or_insert_default().avatar_frame=v as u32;}
    if let Some(v)=row.get::<Option<i64>,_>("pendant"){main.appearance.get_or_insert_default().pendant=v as u32;}
    if let Some(raw)=row.get::<Option<Vec<u8>>,_>("party"){main.team=Some(pb::Team::decode(raw.as_slice()).map_err(io::Error::other)?);}
    Ok(())
}
// An older client can echo the visible team on login. Preserve the saved
// explorer and its badge until the player chooses a different lineup.
fn projected_echo(main: &mut pb::PlayerMainDataRsp, requested: pb::Team, label: &str) -> bool {
    if roster::explorer_enabled(label)
        || !main.team.is_some_and(|t| [t.char1, t.char2, t.char3].contains(&roster::EXPLORER))
    {
        return false;
    }
    roster::main_view(main, label);
    main.team == Some(requested)
}

#[test]
fn explorer_projected_echo_is_not_a_saved_team_edit() {
    let mut saved = pb::PlayerMainDataRsp::decode(INTRO).unwrap();
    saved.team = Some(pb::Team { char1: roster::EXPLORER, char2: 202003, char3: 101002 });
    let old = pb::Team { char1: 101002, ..Default::default() };
    let pc = pb::Team { char1: 202003, char2: 101002, char3: 0 };
    assert!(projected_echo(&mut saved.clone(), old, ""));
    assert!(projected_echo(&mut saved.clone(), pc, "5099-03-01-06-20-12"));
    assert!(!projected_echo(&mut saved.clone(), old, "5099-03-01-06-20-12"));
    assert!(!projected_echo(&mut saved, pc, "5099-03-01-06-20-13"));
}

async fn team(db:&PgPool,scene:&Scene,p:&Peer,r:&Packet)->io::Result<()>{
    let q=pb::UpdateTeamReq::decode(r.body.clone()).map_err(io::Error::other)?;
    let slots=[q.char1,q.char2,q.char3];
    let members:Vec<_>=slots.into_iter().filter(|v|*v!=0).collect();
    let fail=|status|send(p,1642,r.packet_id,pb::UpdateTeamRsp{status});
    if q.char1==0 || (q.char2!=0 && (q.char1==q.char2 || q.char2==q.char3)) || q.char1==q.char3 || scene.location(p).is_none(){return fail(3)}
    if members.iter().any(|&id|!roster::available(id,&p.resource_version)){return fail(430)}
    let uid=i64::from(p.player.uid);
    let mut tx=db.begin().await.map_err(io::Error::other)?;
    let (raw,saved):(Option<Vec<u8>>,Option<Vec<u8>>)=sqlx::query_as("SELECT main_snapshot,party FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE")
        .bind(uid).bind(p.player.epoch).fetch_one(&mut *tx).await.map_err(io::Error::other)?;
    let mut main=pb::PlayerMainDataRsp::decode(raw.as_deref().unwrap_or(INTRO)).map_err(io::Error::other)?;
    if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM of_native_home_residents WHERE owner=$1 AND character=$2)").bind(uid).bind(i64::from(q.char1)).fetch_one(&mut *tx).await.map_err(io::Error::other)?{return fail(1707)}
    let ids:Vec<_>=members.iter().map(|i|i64::from(*i)).collect();
    let rows:Vec<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_econ_characters WHERE uid=$1 AND character_id=ANY($2)")
        .bind(uid).bind(ids).fetch_all(&mut *tx).await.map_err(io::Error::other)?;
    for bytes in rows{
        let actor=pb::Character::decode(bytes.as_slice()).map_err(io::Error::other)?;
        main.characters.retain(|c|c.character_id!=actor.character_id);main.characters.push(actor);
    }
    if !members.iter().all(|i|main.characters.iter().any(|c|c.character_id==*i)){return fail(430)}
    let party=pb::Team{char1:q.char1,char2:q.char2,char3:q.char3};
    main.team=saved.as_deref().map(pb::Team::decode).transpose().map_err(io::Error::other)?.or(main.team);
    let previous=main.team.map_or(0,|t|t.char1);
    if projected_echo(&mut main,party,&p.resource_version){return fail(1)}
    main.team=Some(party);
    let items=crate::economy::gear::team_inventory(&mut tx,uid,&main).await.map_err(io::Error::other)?;
    let mut fresh=Scene::appearance(&main,&items).team.unwrap_or_default();
    let badge=fresh.char1.as_ref().and_then(|c|c.character_appearance).map_or(0,|a|a.badge);
    sqlx::query("UPDATE of_native_players SET party=$2,team_leader_badge=$3 WHERE uid=$1").bind(uid).bind(party.encode_to_vec()).bind(i64::from(badge)).execute(&mut *tx).await.map_err(io::Error::other)?;
    let progress=if previous!=0 && previous!=q.char1{crate::progress::increment(&mut tx,uid,128,crate::progress::Audience::Newcomer).await.map_err(io::Error::other)?}else{Vec::new()};
    tx.commit().await.map_err(io::Error::other)?;
    for (id,data) in progress{p.send(id,0,data.into())?;}
    fail(1)?;
    scene.update_actor(p,pb::SceneActionType::UpdateTeam as i32,|view|{
        if let Some(lead)=view.team.as_ref().and_then(|t|t.char1.as_ref()){
            for c in [&mut fresh.char1,&mut fresh.char2,&mut fresh.char3].into_iter().flatten(){c.pos=lead.pos;c.rot=lead.rot;}
        }
        view.team=Some(fresh);
    })
}
