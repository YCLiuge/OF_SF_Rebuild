mod activation;
mod maintenance;
mod heartbeat;
mod login;
mod dispatch;
mod transfer;

use crate::{accounts::Accounts,auth::Player,economy,mods::Mods,network::{GameRuntime,Peer},profile::Profiles,scene::{ChatStore,Scene},wire::Packet};
use sqlx::{PgPool,Row};
use std::{io,path::{Path,PathBuf},sync::{Arc, atomic::{AtomicU64,Ordering}}};

pub struct Runtime {
    pub accounts:Accounts,
    pub catalog:crate::catalog::Catalog,
    pub(crate) scene:Arc<Scene>,
    pub(crate) deck:crate::deck::Service,
    pub(crate) chat:ChatStore,
    profiles:Profiles,
    housing:crate::housing::Housing,
    dungeon:crate::dungeon::Catalog,
    social:crate::social::SocialRules,
    training:crate::training::Training,
    mods:Mods,
    pub(crate) mod_extension:Option<crate::mod_extension::Extension>,
    pub(crate) telemetry:crate::telemetry::Telemetry,
    pose_seq:AtomicU64,
}
impl Runtime{
    pub async fn open(db:PgPool,resources:&Path)->anyhow::Result<Self>{
        sqlx::raw_sql(include_str!("schema.sql")).execute(&db).await?;
        crate::identities::reload(&db).await?;
        sqlx::raw_sql(include_str!("social.sql")).execute(&db).await?;
        sqlx::raw_sql(include_str!("multiplayer/schema.sql")).execute(&db).await?;
        crate::multiplayer::load(resources)?;
        crate::management::migrate(&db).await?;
        crate::accounts::secondary::load(resources)?;
        crate::accounts::import::load(&db,resources).await?;
        crate::accounts::sdk::migrate(&db).await?;
        crate::management::moonspots::load(&db,resources).await?;
        crate::scene::actions::load(&db,resources).await?;
        crate::management::rules::startup(&db).await?;
        economy::migrate(&db).await?;
        crate::story::migrate(&db).await?;
        crate::accounts::import::fishing_recovery::upgrade(&db).await?;
        economy::load_catalog(&db,resources).await?;
        crate::progress::load(resources)?;
        crate::story::directory::load(resources)?;
        crate::story::directory::restore_existing(&db).await?;
        let starter=serde_json::from_slice(include_bytes!("../content/starter-inventory.json"))?;
        economy::prepare_starter(&db,&starter).await?;
        let profiles=Profiles::new(economy::starter_version()?.into(),resources,&db)?;
        let housing=crate::housing::Housing::open(&db,resources).await?;
        let chat=ChatStore::open(db.clone()).await?;
        let mods=Mods::load(std::env::var_os("OFSF_MODS").map(PathBuf::from).as_deref())?;
        let mod_extension = crate::mod_extension::Extension::open(&mods).unwrap_or_else(|e| {
            eprintln!("Mod extension disabled: {e}");
            None
        });
        let scene = Arc::new(Scene::new());
        if mod_extension.is_some() {
            scene.enable_mod_view();
        }
        // A stopped process cannot hold a live login. Limit resumed tickets to their reconnect grace.
        sqlx::query("UPDATE of_native_tickets SET epoch=NULL,reconnect_until=least(expires,now()+interval '15 minutes') WHERE kind='resume' AND epoch>0").execute(&db).await?;
        let catalog=crate::catalog::Catalog::open(&db).await?;
        Ok(Self{accounts:Accounts::new(db)?,catalog,deck:crate::deck::Service::new(scene.clone()),scene,chat,profiles,housing,dungeon:crate::dungeon::Catalog::load(resources)?,social:crate::social::SocialRules::load(resources)?,training:crate::training::Training::load(resources)?,mods,mod_extension,telemetry:crate::telemetry::Telemetry::new(),pose_seq:AtomicU64::new(1)})
    }
    pub async fn refresh_abyss(&self)->anyhow::Result<()> {self.dungeon.refresh_titles(&self.accounts.pool,&self.scene).await}
    pub fn requests(&self)->u64{self.telemetry.requests()}
    pub fn unimplemented(&self)->u64{self.telemetry.total_missing()}
}
impl GameRuntime for Runtime {
    async fn flush_committed(&self,p:&Peer)->io::Result<()>{
        economy::prayer::flush(&self.accounts.pool,p).await.map_err(io::Error::other)
    }
    async fn consume_ticket(&self,token:&str,claimed_slot:Option<&str>)->io::Result<Option<Player>>{
        self.accounts.consume(token,claimed_slot).await.map_err(io::Error::other)
    }
    async fn activate(&self,p:&Player)->io::Result<bool>{
        if !self.scene.owns_native_uid(p.uid) {return Ok(false);}
        activation::activate(&self.accounts.pool,i64::from(p.uid),p.epoch).await
    }
    async fn release_reservation(&self,p:&Player){
        self.accounts.release_resume(p).await;
    }
    async fn local_launcher(&self,socket:crate::accounts::seats::Endpoints,req:&crate::proto::VerifyLoginTokenReq)->io::Result<Option<crate::accounts::seats::LauncherTicket>>{
        let result=if crate::accounts::seats::enabled(){crate::accounts::seats::prepare_login(&self.accounts,socket,req).await}
            else{crate::accounts::sdk::authenticate(&self.accounts,socket.0.ip(),req).await};
        match result{
            Ok(grant)=>Ok(grant),Err(crate::accounts::Failure(n,_)) if n<500=>Ok(None),
            Err(_)=>Err(io::Error::other("local launcher authentication unavailable"))
        }
    }
    async fn login_location(&self,p:&Peer,reconnect:bool)->io::Result<(u32,u32)>{
        let row=sqlx::query("SELECT scene,channel,continued_login,
            (last_join < registered_at OR (last_join=registered_at AND source_local_uid IS NOT NULL AND profile_played IS FALSE)) AS first_visit
            FROM of_native_players WHERE uid=$1 AND epoch=$2")
            .bind(i64::from(p.player.uid)).bind(p.player.epoch).fetch_one(&self.accounts.pool).await.map_err(io::Error::other)?;
        let scene=row.get::<i32,_>("scene") as u32;
        if reconnect || row.get::<bool,_>("continued_login") || (scene==100 && row.get::<bool,_>("first_visit")){
            self.housing.restored(&self.accounts.pool,p,(scene,row.get::<i64,_>("channel") as u32)).await.map_err(io::Error::other)
        }else{p.plaza_on_login.store(true,Ordering::Release);Ok((9999,crate::management::rules::active().public_min))}
    }
    fn dispatch(&self,peer:&Peer,req:Packet)->impl std::future::Future<Output=io::Result<()>>+Send{
        self.handle_packet(peer,req)
    }
    async fn disconnected(&self,p:&Peer){
        if let (Ok(teams),Some(old))=(crate::multiplayer::service(),self.scene.location(p)){if let Err(e)=teams.departed(&self.accounts.pool,&self.scene,p,old,true).await{eprintln!("team disconnect uid={} failed: {e}",p.player.uid)}}
        let pose=self.scene.pose_sample(p);
        if let Some(old)=self.housing.active_room(p.player.uid){if let Err(e)=self.housing.leave(&self.accounts.pool,&self.scene,p,old,true).await{eprintln!("private home cleanup uid={} failed: {e}",p.player.uid)}}
        self.scene.leave(p);
        if let Err(e)=self.checkpoint(p,pose,true).await{eprintln!("position checkpoint uid={} failed: {e}",p.player.uid)}
        self.accounts.release_resume(&p.player).await;
    }
}
