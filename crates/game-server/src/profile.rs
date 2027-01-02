use crate::{economy,network::Peer, proto as pb, scene::Scene, wire::Packet};
use prost::{bytes::Bytes,Message};
use sqlx::{PgPool,Row};
use std::{collections::HashMap,io};
use unicode_normalization::UnicodeNormalization;
pub(crate) mod roster;
mod warehouse;
mod identity;
pub(crate) use identity::visible as visible_nickname;
mod appearance;
mod dress;
mod consumables;
pub(crate) use dress::{outfits, worn_dyes};
mod notices;
mod panels;
pub use notices::validate_notices;
pub(crate) use warehouse::menu as configured_menu;
pub(crate) use warehouse::SentPosters;

const INTRO:&[u8]=include_bytes!("../content/starter-main.pb");
const PLAZA:&[u8]=include_bytes!("../content/starter-plaza-main.pb");
const HEADS:&[u8]=include_bytes!("../content/starter-heads.pb");
pub struct Profiles{
    preferences:preferences::Store,
    starter_version:String,
    intro_packs:Vec<Bytes>,
    plaza_packs:Vec<Bytes>,
    heads:pb::UnlockHeadListRsp,
    accessories:appearance::Accessories,
    panels:panels::Catalog,
    dress:dress::Catalog,
    effects:consumables::Catalog,
}
fn packets(mut data:&'static [u8])->Vec<Bytes>{
    let mut result=Vec::new();
    while !data.is_empty(){
        assert_eq!(&data[..4],&1400u32.to_be_bytes());
        let n=u32::from_be_bytes(data[4..8].try_into().expect("build-time content")) as usize;
        let raw=Bytes::from_static(&data[8..8+n]);
        let mut pack=pb::PackNotice::decode(raw.clone()).expect("bundled warehouse");
        if !pack.is_clear_temp_pack && pack.temp_pack_max_size==0 {
            let count=pack.items.len();
            pack.items.retain(economy::poster_compat::deliver);
            if pack.items.len()==count {result.push(raw)}
            else if !pack.items.is_empty() {result.push(pack.encode_to_vec().into())}
        }
        data=&data[8+n..];
    }
    result
}
fn send(peer:&Peer,id:u32,packet:u32,body:impl Message)->io::Result<()>{
    peer.send(id,packet,body.encode_to_vec().into())
}

/// OFFULLSAVE can complete after 1004 selects the tutorial but before the
/// first 1005. Resolve that departure before housing loads the room snapshot.
pub(crate) async fn departure_before_entry(
    pool: &PgPool,
    scene: &Scene,
    peer: &Peer,
) -> io::Result<Option<Peer>> {
    if peer.player.scene != 100 || scene.location(peer).is_some() {
        return Ok(None);
    }
    let channel: Option<i64> = sqlx::query_scalar(
        "SELECT channel FROM of_native_players
         WHERE uid=$1 AND epoch=$2 AND full_departure_epoch=$2 AND scene=9999",
    )
    .bind(i64::from(peer.player.uid))
    .bind(peer.player.epoch)
    .fetch_optional(pool)
    .await
    .map_err(io::Error::other)?;
    let Some(channel) = channel else {
        return Ok(None);
    };
    let mut plaza = peer.clone();
    let player = std::sync::Arc::make_mut(&mut plaza.player);
    player.scene = 9999;
    player.channel = u32::try_from(channel)
        .ok()
        .filter(|&ch| crate::scene::public_channel(ch))
        .unwrap_or_else(|| crate::management::rules::active().public_min);
    Ok(Some(plaza))
}

pub(crate) async fn channel_preference(
    pool: &PgPool,
    peer: &Peer,
    packet: u32,
    request: pb::GenericGameAReq,
) -> io::Result<()> {
    let uid = i64::from(peer.player.uid);
    let epoch = peer.player.epoch;
    let mut reply = pb::GenericGameARsp {
        generic_msg_id: request.generic_msg_id,
        status: pb::StatusCode::BadReq as i32,
        ..Default::default()
    };
    if request.param_map.is_empty() {
        let result: Option<i32> = match (request.generic_msg_id, request.params.as_slice()) {
            // Settings opens after receiving one integer channel preference.
            (8, []) => sqlx::query_scalar(
                "SELECT preferred_channel_type FROM of_native_players WHERE uid=$1 AND epoch=$2",
            )
            .bind(uid)
            .bind(epoch)
            .fetch_optional(pool)
            .await,
            (9, [param]) if (0..=1).contains(&param.param_type) => match i32::try_from(param.int_value) {
                Ok(value) => sqlx::query_scalar(
                    "UPDATE of_native_players SET preferred_channel_type=$3 WHERE uid=$1 AND epoch=$2
                     RETURNING preferred_channel_type",
                )
                .bind(uid)
                .bind(epoch)
                .bind(value)
                .fetch_optional(pool)
                .await,
                Err(_) => return send(peer, 2302, packet, reply),
            },
            _ => return send(peer, 2302, packet, reply),
        }
        .map_err(io::Error::other)?;
        if let Some(value) = result {
            reply.status = pb::StatusCode::Ok as i32;
            reply.params.push(pb::CommonParam {
                param_type: 1,
                int_value: i64::from(value),
                ..Default::default()
            });
        } else {
            reply.status = pb::StatusCode::Fail as i32;
        }
    }
    send(peer, 2302, packet, reply)
}

impl Profiles{
    pub fn new(starter_version:String,resources:&std::path::Path,db:&PgPool)->anyhow::Result<Self>{
        Ok(Self{effects:consumables::Catalog::load(resources)?,dress:dress::Catalog::load(resources).map_err(io::Error::other)?,preferences:preferences::Store::new(db),starter_version,accessories:appearance::Accessories::load(resources)?,panels:panels::Catalog::load(resources)?,
            intro_packs:packets(include_bytes!("../content/starter-packs.bin")),
            plaza_packs:packets(include_bytes!("../content/starter-plaza-packs.bin")),
            heads:pb::UnlockHeadListRsp::decode(HEADS).expect("bundled head catalog")})
    }
    pub async fn enter(&self,pool:&PgPool,scene:&Scene,peer:&Peer,packet:u32)->io::Result<()>{
        let uid=i64::from(peer.player.uid);
        let row=sqlx::query("SELECT name,birthday,level,exp,sign,head,sex,hide_value,hide_birthday,NOT hide_birthday AND right(birthday,5)=to_char(CURRENT_DATE,'MM-DD') AS celebrates,main_snapshot,position,rotation,scene,channel,world_chat,login_notices,badge_functions,r.version IS NOT NULL AS native_starter,
            full_teaching,story_repair_due,consumables_imported,EXISTS(SELECT FROM of_native_consumable_effects WHERE uid=p.uid) AS active_effects,ARRAY(SELECT character FROM of_native_home_residents WHERE owner=p.uid ORDER BY character) AS residents,
            EXISTS(SELECT FROM of_native_secondary_pin WHERE uid=p.uid) AS pin_open,
            EXISTS(SELECT FROM of_native_secondary_pin WHERE uid=p.uid AND verified_epoch=p.epoch) AS pin_verified,
            p.dye_pending,p.dye_misses,EXISTS(SELECT FROM of_native_permanent_codes WHERE uid=p.uid AND code='OFFULLSAVE') AS permanent_functions,
            NOT EXISTS(SELECT FROM of_native_recovery WHERE uid=p.uid AND kind='full_progress' AND key='effects-v1') AS full_repair_due,
            NOT EXISTS(SELECT FROM of_native_recovery WHERE uid=p.uid AND kind='discovery_index' AND key='v1')
              AND (r.version IS DISTINCT FROM $2 OR EXISTS(SELECT FROM of_native_econ_items WHERE uid=p.uid)
                   OR EXISTS(SELECT FROM of_native_econ_recruit_log WHERE uid=p.uid)) AS repair_discoveries,
            (EXISTS(SELECT FROM of_native_learned_abilities WHERE uid=p.uid AND level>0)
             OR EXISTS(SELECT FROM of_native_panel_state WHERE uid=p.uid AND octet_length(abilities)>0)) AS ability_progress,
            EXISTS(SELECT FROM of_native_bless_nodes WHERE uid=p.uid) AS blessing_progress,
            (SELECT device FROM of_native_intro t WHERE t.uid=p.uid) AS intro_device,
            p.phone_case,p.wallpaper,p.avatar_frame,p.pendant,p.party,p.world_selected,p.exploration_pet,
            (SELECT COALESCE(MIN(due), 0) FROM of_native_life_study WHERE uid=p.uid AND due>0) AS life_study_due,
            (EXISTS(SELECT FROM of_native_world_collections WHERE uid=p.uid) OR EXISTS(SELECT FROM of_native_ground_items WHERE uid=p.uid) OR EXISTS(SELECT FROM of_native_gather_counts WHERE uid=p.uid)) AS field_history,
            ARRAY(SELECT scene FROM of_native_challenges WHERE uid=p.uid ORDER BY scene,point) AS challenge_scenes,
            ARRAY(SELECT payload FROM of_native_challenges WHERE uid=p.uid ORDER BY scene,point) AS challenge_data,
            ARRAY(SELECT actor FROM of_native_downed WHERE uid=p.uid AND scope=0 AND visit=0) AS public_downed,
            ARRAY(SELECT data FROM of_native_dungeons WHERE uid=p.uid ORDER BY did) AS dungeon_data,
            ARRAY(SELECT scene FROM of_native_region_devices WHERE uid=p.uid ORDER BY scene,area) AS region_scenes,
            ARRAY(SELECT payload FROM of_native_region_devices WHERE uid=p.uid ORDER BY scene,area) AS region_devices,
            (SELECT overlay FROM of_native_intro t WHERE t.uid=p.uid) AS intro_overlay,
            (EXISTS(SELECT FROM of_native_home_hand WHERE player=p.uid) OR EXISTS(SELECT FROM of_native_home_furniture WHERE player=p.uid)) AS furnishings,
            COALESCE((SELECT enrolled AND NOT departed FROM of_native_intro t WHERE t.uid=p.uid),true) AS in_tutorial,
            (r.version=$2 AND NOT EXISTS(SELECT FROM of_native_econ_items i WHERE i.uid=p.uid) AND
            NOT EXISTS(SELECT FROM of_native_econ_removed d WHERE d.uid=p.uid)) AS starter
            FROM of_native_players p LEFT JOIN of_native_econ_roots r USING(uid) WHERE p.uid=$1")
            .bind(uid).bind(&self.starter_version).fetch_one(pool).await.map_err(io::Error::other)?;
        // Seed the same earliest deadline as life::skills::deadline. A negative
        // sentinel is still valid for pings arriving before the main profile.
        // Otherwise even an idle login would open a write transaction on ping.
        peer.life_study_due.store(row.get("life_study_due"),std::sync::atomic::Ordering::Release);
        let mut devices=std::collections::BTreeMap::new();
        for (map,raw) in row.get::<Vec<i64>,_>("region_scenes").into_iter().zip(row.get::<Vec<Vec<u8>>,_>("region_devices")){
            let area=pb::AreaData::decode(raw.as_slice()).map_err(io::Error::other)?;devices.insert((map as u32,area.area_id),area);
        }
        *peer.region_devices.lock().unwrap()=devices;
        let previous_location=scene.location(peer);
        if row.get::<bool,_>("field_history"){crate::economy::life::field::prepare(pool,peer).await.map_err(io::Error::other)?;}
        let key=previous_location.unwrap_or((peer.player.scene,peer.player.channel));
        let intro=key.0==100;
        let tutorial=intro && row.get::<bool,_>("in_tutorial");
        let raw:Option<Vec<u8>>=row.get("main_snapshot");
        let mut main=pb::PlayerMainDataRsp::decode(raw.as_deref().unwrap_or(if intro{INTRO}else{PLAZA})).map_err(io::Error::other)?;
        self.restore_consumables(pool,peer,&mut main,row.get("active_effects"),row.get("consumables_imported")).await.map_err(io::Error::other)?;
        main.total_guarantee_dye_num=row.get::<i32,_>("dye_misses") as u32;
        main.sp_open_status=row.get("pin_open");main.sp_check_status=row.get("pin_verified");
        main.un_save_outfit_dye_scheme=Some(pb::UnSaveOutfitDyeScheme::decode(row.get::<Option<Vec<u8>>,_>("dye_pending").as_deref().unwrap_or_default()).map_err(io::Error::other)?);
        main.placed_characters=row.get::<Vec<i64>,_>("residents").into_iter().map(|i|i as u32).collect();
        main.player_id=peer.player.uid;
        main.pet_instance_id=row.get::<i64,_>("exploration_pet") as u32;
        main.player_label=peer.player.uid;
        main.player_name=row.get("name");
        main.birthday=row.get("birthday");
        main.sex=row.get("sex");main.hide_value=row.get::<i32,_>("hide_value") as u32;main.is_hide_birthday=row.get("hide_birthday");
        appearance::overlay(&row,&mut main)?;
        if let Some(world)=row.get::<Option<i32>,_>("world_selected"){main.world_level=world as u32}
        main.scene_id=key.0;main.channel_id=key.1;main.channel_label=key.1;
        main.create_time=peer.player.registered_at as u32;
        main.head=row.get::<i64,_>("head") as u32;main.sign=row.get("sign");
        main.level=row.get::<i32,_>("level") as u32;main.exp=row.get::<i64,_>("exp") as u32;
        let corrections:Vec<(i64,Vec<u8>)>=sqlx::query_as("SELECT character_id,payload FROM of_native_econ_characters WHERE uid=$1 ORDER BY character_id")
            .bind(uid).fetch_all(pool).await.map_err(io::Error::other)?;
        for (id,data) in corrections{
            let role=pb::Character::decode(data.as_slice()).map_err(io::Error::other)?;
            if let Some(current)=main.characters.iter_mut().find(|c|i64::from(c.character_id)==id){*current=role}else{main.characters.push(role)}
        }
        crate::story::profile(pool,peer,&mut main,row.get("permanent_functions")).await.map_err(io::Error::other)?;
        let repaired=row.get::<bool,_>("story_repair_due") && crate::story::directory::repair_legacy(pool,peer,main.quest_detail.as_ref()).await.map_err(io::Error::other)?;
        if let Some((expires,days))=economy::month_snapshot(pool,uid).await.map_err(io::Error::other)? {
            main.month_card_over_due_time=expires;main.month_card_reward_days=days;
        }
        warehouse::menu(&mut main,tutorial);
        for id in row.get::<Vec<i64>,_>("badge_functions"){
            if !main.unlock_functions.contains(&(id as u32)){main.unlock_functions.push(id as u32);}
        }
        if row.get::<bool,_>("permanent_functions"){economy::permanent::functions(&mut main);}
        let furnishings=row.get::<bool,_>("furnishings");
        let starter_inventory=row.get::<Option<bool>,_>("starter")==Some(true);
        // A pristine starter already has the permanent node items. Only earned
        // ability levels can require a repair in this case.
        let full_repair = row.get::<bool,_>("permanent_functions") && row.get::<bool,_>("full_repair_due");
        let badges_repaired = (full_repair || !starter_inventory || row.get::<bool,_>("ability_progress"))
            && crate::story::badges::restore_effects(pool, peer, starter_inventory, full_repair)
                .await.map_err(io::Error::other)?;
        let unchanged=starter_inventory && !furnishings && !repaired && !badges_repaired;
        economy::recovery::on_login(pool,peer,unchanged).await.map_err(io::Error::other)?;
        crate::dungeon::part_time::login(pool,peer,&mut main).await.map_err(io::Error::other)?;
        let prayer=economy::prayer::login(pool,peer,unchanged,&mut main).await.map_err(io::Error::other)?;
        let mut items=if unchanged{Vec::new()}else{economy::inventory(pool,uid).await.map_err(io::Error::other)?};
        if row.get::<bool,_>("repair_discoveries") {
            economy::repair_discoveries(pool, uid, peer.player.epoch, &items).await.map_err(io::Error::other)?;
        }
        main.furniture_item_info.clear();
        if furnishings{
            let occupied=crate::housing::reserved(pool,uid).await.map_err(io::Error::other)?;
            crate::housing::add_reserved(&mut items,&occupied);
            main.furniture_item_info.extend(occupied.into_iter().map(|(item_id,num)|pb::BaseItem{item_id,num}));
            main.furniture_item_info.sort_by_key(|i|i.item_id);
        }
        roster::main_view(&mut main, &peer.resource_version);
        let scene_items=if unchanged{Scene::starter_inventory(intro)}else{&items};
        if economy::poster_compat::referenced(main.characters.iter()).next().is_some() {
            economy::poster_compat::mask(&mut main.characters,&economy::poster_compat::omitted(scene_items));
        }
        let mut actor=Scene::appearance(&main,scene_items);
        consumables::fill_actor(&mut actor,&main.player_buffs);
        if let Some(team)=&mut actor.team{crate::dungeon::life::apply(team,&row.get::<Vec<i64>,_>("public_downed"));}
        actor.is_birthday=row.get("celebrates");
        send(peer,1006,packet,main)?;
        for (id,pid,body) in prayer{peer.send(id,pid,body.into())?;}
        let count=crate::social::daily_gifts(pool,uid).await.map_err(io::Error::other)?;
        send(peer,2658,0,pb::IntimacyGiftDayCountNotice{status:1,count})?;
        let saved_notices:Option<Vec<u8>>=row.get("login_notices");
        let mut notices=notices::load(saved_notices,row.get("native_starter"))?;
        crate::scene::actions::login_notice(pool,uid,row.get("full_teaching"),&mut notices).await.map_err(io::Error::other)?;
        crate::dungeon::bag::restore(pool,peer).await.map_err(io::Error::other)?;
        let sent_posters=if unchanged{
            for body in if tutorial {&self.intro_packs}else{&self.plaza_packs}{peer.send(1400,0,body.clone())?}
            SentPosters::default()
        }else{
            warehouse::publish(peer,items,tutorial,true)?
        };
        let position:Vec<u8>=row.get("position");
        let rotation:Vec<u8>=row.get("rotation");
        for (id,pid,body) in economy::offer_login_peer(pool,peer).await.map_err(io::Error::other)?{
            peer.send(id,pid,body.into())?;
        }
        if row.get::<bool,_>("blessing_progress"){
            send(peer,2584,0,economy::blessing::login(pool,uid).await.map_err(io::Error::other)?)?;
        }else{notices::publish(&notices,peer,packet,notices::Phase::BeforeScene)?;}
        actor.abyss_rank=crate::dungeon::abyss::titles::current(peer.player.uid);
        send(peer,2648,0,pb::AbyssServerRankNotice{status:1,rank:actor.abyss_rank})?;
        let saved=(row.get::<i32,_>("scene") as u32,row.get::<i64,_>("channel") as u32);
        let start_at_spawn=saved!=key || peer.plaza_on_login.load(std::sync::atomic::Ordering::Acquire);
        let pose=scene.pose(peer).map(|(_,_,p,r)|(p,r)).or_else(||(!start_at_spawn && !position.is_empty()).then(||(position.into(),rotation.into())));
        if previous_location.is_none(){crate::dungeon::field::restore(pool,peer).await.map_err(io::Error::other)?;}
        {let mut scores=peer.field_bests.lock().unwrap();scores.clear();for(sid,raw)in row.get::<Vec<i64>,_>("challenge_scenes").into_iter().zip(row.get::<Vec<Vec<u8>>,_>("challenge_data")){
            let v=pb::ChallengeData::decode(raw.as_slice()).map_err(io::Error::other)?;scores.entry(sid as u32).or_default().insert(v.challenge_id,v);
        }}
        let round_login = if previous_location.is_none(){
            // Stock commits last_login_time and the selected room before flushing
            // SceneDataNotice. A client may close as soon as it sees that notice.
            // Preserve a reconnect's saved pose; a fresh plaza entry uses its spawn.
            let entered=sqlx::query("UPDATE of_native_players SET last_join=greatest(last_join,extract(epoch FROM now())::bigint),
                profile_played=true,scene=$3,channel=$4,
                treasure_fields=treasure_fields | (CASE WHEN $3::int BETWEEN 2 AND 5 THEN 1 << $3::int ELSE 0 END),
                position=CASE WHEN $5 THEN ''::bytea ELSE position END,
                rotation=CASE WHEN $5 THEN ''::bytea ELSE rotation END,pose_epoch=$2,pose_seq=0
                WHERE uid=$1 AND epoch=$2")
                .bind(uid).bind(peer.player.epoch).bind(key.0 as i32).bind(i64::from(key.1)).bind(start_at_spawn)
                .execute(pool).await.map_err(io::Error::other)?;
            if entered.rows_affected()!=1{return Err(io::ErrorKind::ConnectionAborted.into())}
            crate::multiplayer::service().map_err(io::Error::other)?
                .resume_before_entry(pool,scene,peer).await.map_err(io::Error::other)?
        } else { None };
        scene.join_actor_with_device(peer,actor,pose,packet,row.get::<i32,_>("world_chat") as u32,
            (row.get::<Option<i32>,_>("intro_device"),row.get::<Option<Vec<u8>>,_>("intro_overlay"),row.get::<Vec<Vec<u8>>,_>("dungeon_data")))?;
        scene.start_hud(peer,tutorial,sent_posters)?;
        let pet_limit=economy::pet_capacity(pool,uid).await.map_err(io::Error::other)?;
        notices::publish(&notices,peer,packet,notices::Phase::AfterChat(pet_limit))?;
        if previous_location.is_none(){
            crate::dungeon::challenge::restore(pool,peer).await.map_err(io::Error::other)?;
            crate::multiplayer::service().map_err(io::Error::other)?.login(pool,scene,peer,round_login).await.map_err(io::Error::other)?;
            let (welcome,pending)=economy::login_mail_notice(pool,uid,peer.player.epoch).await.map_err(io::Error::other)?;
            if let Some(body)=welcome{
                peer.send(1128,0,body.into())?;
            }
            if pending{for (id,no,body) in economy::wishes::login(pool,peer).await.map_err(io::Error::other)?{peer.send(id,no,body.into())?;}}
            scene.finish_login(peer)?;
        }
        Ok(())
    }
    pub async fn ping_hud(&self,pool:&PgPool,scene:&Scene,p:&Peer)->io::Result<()>{
        let (unlock,replay)=scene.ping_hud(p)?;
        if unlock{send(p,1600,0,pb::PlayerUnlockFunctionNotice{status:1,unlock_functions:vec![warehouse::FURNITURE]})?}
        if let Some(sent)=replay{warehouse::replay(pool,p,false,sent).await?}
        Ok(())
    }
    pub async fn after_ping(&self,pool:&PgPool,scene:&Scene,p:&Peer,work:&mut crate::network::Heartbeat)->io::Result<()>{
        use crate::network::HeartbeatStep;
        economy::prayer::tick(pool,p).await.map_err(io::Error::other)?;
        work.mark(HeartbeatStep::Prayer);
        if scene.location(p).is_some(){
            crate::dungeon::part_time::tick(pool,p).await.map_err(io::Error::other)?;
            work.mark(HeartbeatStep::Jobs);
            self.expire_consumables(pool,scene,p).await.map_err(io::Error::other)?;
            work.mark(HeartbeatStep::Consumables);
            economy::recovery::refresh_energy(pool,p).await.map_err(io::Error::other)?;
            economy::life::fishing::tick(pool,scene,p).await.map_err(io::Error::other)?;
            work.mark(HeartbeatStep::Fishing);
            economy::recovery::heartbeat(pool,p).await.map_err(io::Error::other)?;
            work.mark(HeartbeatStep::Coins);
            economy::life::heartbeat(pool,p).await.map_err(io::Error::other)?;
            work.mark(HeartbeatStep::Life);
            economy::sign_heartbeat(pool,p).await?;
            work.mark(HeartbeatStep::Activities);
        }
        Ok(())
    }
    pub async fn handle(&self,pool:&PgPool,scene:&Scene,p:&Peer,req:&Packet)->io::Result<bool>{
        let uid=i64::from(p.player.uid);
        match req.msg_id {
            1657|1659|1661|1671=>self.dress.handle(pool,scene,p,req).await.map_err(io::Error::other)?,
            1423|1523|1525|1527|1611=>self.panels.handle(pool,p,req).await?,
            1517|1539|1641|2631=>self.accessories.handle(pool,scene,p,req).await?,
            1511=>identity::rename(pool,scene,p,req).await?,
            1997=>{
                pb::GetCollectItemIdsReq::decode(req.body.clone()).map_err(io::Error::other)?;
                let (tutorial,replay)=scene.collection_view(p);
                let mut ids=economy::owned_item_ids(pool,uid).await.map_err(io::Error::other)?;
                if tutorial{ids.retain(|k|!warehouse::panel(*k))}
                send(p,1998,req.packet_id,pb::GetCollectItemIdsRsp{status:1,item_ids:ids})?;
                if let Some(sent)=replay{warehouse::replay(pool,p,tutorial,sent).await?}
            }
            1211|1213 => archive(pool,&self.preferences,p,req).await?,
            1513=>{
                let sign=pb::ChangeSignReq::decode(req.body.clone()).map_err(io::Error::other)?.sign;
                let value=signature(&sign);
                if let Some(s)=&value{
                    sqlx::query("UPDATE of_native_players SET sign=$2 WHERE uid=$1 AND sign IS DISTINCT FROM $2")
                        .bind(uid).bind(s).execute(pool).await.map_err(io::Error::other)?;
                }
                send(p,1514,req.packet_id,pb::ChangeSignRsp{status:if value.is_some(){1}else{3},sign:value.unwrap_or_default()})?;
            }
            1515=>{
                let head=pb::ChangeHeadReq::decode(req.body.clone()).map_err(io::Error::other)?.head;
                let owned=self.heads.heads.contains(&head);
                if owned{sqlx::query("UPDATE of_native_players SET head=$2 WHERE uid=$1 AND head IS DISTINCT FROM $2")
                    .bind(uid).bind(i64::from(head)).execute(pool).await.map_err(io::Error::other)?;}
                send(p,1516,req.packet_id,pb::ChangeHeadRsp{status:if owned{1}else{3},head:if owned{head}else{0}})?;
            }
            1529=>p.send(1530,req.packet_id,Bytes::from_static(HEADS))?,
            _=>return Ok(false),
        }
        Ok(true)
    }
}
pub(crate) fn signature(input:&str)->Option<String>{
    let value:String=input.trim().nfc().collect();
    if value.encode_utf16().count()>60 || value.chars().any(char::is_control){return None}
    let lower=value.to_ascii_lowercase();
    if ["oft_","ofk_","ofp_","bearer ","login_token:","access_token:"].iter().any(|x|lower.contains(x)){return None}
    let mut out=String::with_capacity(value.len());
    let mut rest=value.as_str();
    while let Some(i)=rest.find(['<','>']){
        out.push_str(&rest[..i]);rest=&rest[i..];
        let tag=rest.find('>').map(|end|&rest[..=end]);
        if tag.is_some_and(|t|{
            let t=t.to_ascii_lowercase();
            t=="</color>" || t.strip_suffix('>').and_then(|s|s.strip_prefix("<color=#").or_else(||s.strip_prefix("<#")))
                .is_some_and(|v|matches!(v.len(),6|8)&&v.bytes().all(|b|b.is_ascii_hexdigit()))
        }){
            let tag=tag.expect("checked");out.push_str(tag);rest=&rest[tag.len()..];
        } else{out.push(if rest.starts_with('<'){'＜'}else{'＞'});rest=&rest[1..];}
    }
    out.push_str(rest);Some(out)
}
fn merge_guides(previous:&str,new_value:&str)->String{
    if previous.is_empty() && new_value.is_empty(){return String::new()}
    fn ids(v:&str)->impl Iterator<Item=i32>+'_{
        v.split(',').filter(|s|s.len()<=10 && s.bytes().all(|b|b.is_ascii_digit())).filter_map(|s|s.parse::<i32>().ok()).filter(|v|*v>0)
    }
    let (done,queued)=new_value.split_once(';').unwrap_or((new_value,""));
    let mut completed=Vec::new();let mut seen=std::collections::HashSet::new();
    for n in ids(previous.split(';').next().unwrap_or("")).chain(ids(done)){if seen.insert(n){completed.push(n.to_string())}}
    let pending:Vec<_>=ids(queued).filter(|n|seen.insert(*n)).map(|n|n.to_string()).collect();
    format!("{};{}",completed.join(","),pending.join(","))
}
async fn archive(pool:&PgPool,store:&preferences::Store,p:&Peer,req:&Packet)->io::Result<()>{
    let (key,mut value)=if req.msg_id==1211{
        let v=pb::SetArchiveInfoReq::decode(req.body.clone()).map_err(io::Error::other)?;
        (v.key,Some(v.value))
    }else{(pb::GetArchiveInfoReq::decode(req.body.clone()).map_err(io::Error::other)?.key,None)};
    let uid=i64::from(p.player.uid);
    let mut ok=key.len()<=256 && value.as_ref().is_none_or(|s|s.len()<=32768);
    let functional=matches!(key.as_str(),"引导图片_引导界面-拍照引导一"|"引导图片_引导界面-拍照引导二"|"引导图片_引导界面-拍照引导三"|
        "引导图片_引导界面-点击徽章按钮"|"引导图片_引导界面-点击二段跳按钮"|"引导图片_引导界面-点击二段跳激活"|
        "引导图片_引导界面-点击二段跳跃按钮"|"引导图片_引导界面-点击徽章按钮_能力"|"引导图片_引导界面-点击徽章能力按钮");
    let guide=functional || matches!(key.as_str(),"BeginnerGuideKey"|"BlessingTreeTutotal");
    let completed=ok && guide && sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM of_native_permanent_codes WHERE uid=$1 AND code='OFFULLSAVE')").bind(uid).fetch_one(pool).await.map_err(io::Error::other)?;
    let finish=|previous:&str,current:&str|{
        let ids=format!("{},{},1001,1002,1003",previous.replace(';',","),current.replace(';',","));
        merge_guides("",&ids)
    };
    let mut out=String::new();
    if ok{
        if let Some(new_value)=value.take(){
            if !guide && !key.starts_with("引导图片_引导界面-"){
                let saved=store.set(pool,uid,&key,&new_value).await?;
                // One acknowledged small value per authenticated connection. The
                // sole writer per UID is fenced before takeover. Reconnects start cold.
                if saved{
                    *p.last_preference.lock().expect("preference cache")=(key.len()+new_value.len()<=512)
                        .then(||(key.clone(),new_value.clone()));
                }
                return send(p,1212,req.packet_id,pb::SetArchiveInfoRsp{
                    status:if saved{1}else{2},key:if saved{key}else{String::new()},value:if saved{new_value}else{String::new()}});
            }
            let mut tx=pool.begin().await.map_err(io::Error::other)?;
            sqlx::query("SELECT uid FROM of_native_players WHERE uid=$1 FOR NO KEY UPDATE").bind(uid).execute(&mut *tx).await.map_err(io::Error::other)?;
            let previous:Option<Vec<u8>>=sqlx::query_scalar("SELECT value FROM of_native_archive WHERE uid=$1 AND key=$2").bind(uid).bind(key.as_bytes()).fetch_optional(&mut *tx).await.map_err(io::Error::other)?;
            if previous.is_none(){
                let n:i64=sqlx::query_scalar("SELECT count(*) FROM of_native_archive WHERE uid=$1").bind(uid).fetch_one(&mut *tx).await.map_err(io::Error::other)?;
                ok=n<1024;
            }
            let inherited:Option<Vec<u8>>=if previous.is_none(){sqlx::query_scalar("SELECT value FROM of_native_import_guides WHERE uid=$1 AND key=$2").bind(uid).bind(key.as_bytes()).fetch_optional(&mut *tx).await.map_err(io::Error::other)?}else{None};
            let old=std::str::from_utf8(previous.as_deref().or(inherited.as_deref()).unwrap_or_default()).map_err(io::Error::other)?;
            out=if key=="BeginnerGuideKey" && completed{finish(old,&new_value)}
                else if completed && key=="BlessingTreeTutotal"{"1".to_owned()}
                else if key=="BeginnerGuideKey"{merge_guides(old,&new_value)}
                else if new_value.is_empty() && key.starts_with("引导图片_引导界面-"){if completed && old.is_empty(){"已显示".into()}else{old.to_owned()}}
                else{new_value};
            ok &= out.len()<=32768;
            if ok{
                sqlx::query("INSERT INTO of_native_archive(uid,key,value) VALUES($1,$2,$3) ON CONFLICT(uid,key) DO UPDATE SET value=excluded.value")
                    .bind(uid).bind(key.as_bytes()).bind(out.as_bytes()).execute(&mut *tx).await.map_err(io::Error::other)?;
                tx.commit().await.map_err(io::Error::other)?;
            }
        }else{
            let cached=p.last_preference.lock().expect("preference cache").as_ref()
                .and_then(|(name,value)|(name==&key).then(||value.clone()));
            if let Some(value)=cached{
                return send(p,1214,req.packet_id,pb::GetArchiveInfoRsp{status:1,key,value});
            }
            let current:Option<Vec<u8>>=if key=="BeginnerGuideKey" || key=="BlessingTreeTutotal" || key.starts_with("引导图片_引导界面-"){
                sqlx::query_scalar("SELECT coalesce((SELECT value FROM of_native_archive WHERE uid=$1 AND key=$2),(SELECT value FROM of_native_import_guides WHERE uid=$1 AND key=$2))").bind(uid).bind(key.as_bytes()).fetch_one(pool).await.map_err(io::Error::other)?
            }else{store.read(uid,&key).await?};
            out=String::from_utf8(current.unwrap_or_else(||if key=="BlessingTreeTutotal"{vec![b'1']}else{vec![]})).map_err(io::Error::other)?;
            if completed{if key=="BeginnerGuideKey"{out=finish("",&out)}else if key=="BlessingTreeTutotal"{out="1".into()}else if functional && out.is_empty(){out="已显示".into()}}
        }
    }
    // Get and Set responses share the same three wire fields.
    send(p,req.msg_id+1,req.packet_id,pb::GetArchiveInfoRsp{status:if ok{1}else{2},key:if ok{key}else{String::new()},value:if ok{out}else{String::new()}})
}
mod preferences;
#[cfg(test)]
mod entry_tests;
