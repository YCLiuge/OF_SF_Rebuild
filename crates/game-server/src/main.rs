mod accounts;
mod auth;
mod catalog;
mod economy;
mod dungeon;
mod feature_assets;
mod gateway_key;
mod http;
mod housing;
mod import;
mod identities;
mod management;
mod message_ids;
mod mod_extension;
mod deck;
mod moderation;
mod mods;
mod multiplayer;
mod network;
mod profile;
mod realm_lease;
#[allow(dead_code, clippy::all)]
mod proto;
mod progress;
mod runtime;
mod routes;
mod scene;
mod settings;
mod social;
mod story;
mod supervisor;
mod telemetry;
mod training;
mod wire;

use anyhow::{Context, Result};
use management::lifecycle::{Control, Phase};
use std::{env, sync::Arc, time::Duration};
use sqlx::{postgres::PgConnectOptions,Connection,PgConnection};
use tokio::{net::TcpListener, sync::watch};

fn main() -> Result<()> {
    match env::args_os().nth(1).as_deref().and_then(std::ffi::OsStr::to_str){
        Some("partner-worker") => { of_partner_link::run(); return Ok(()) }
        Some("--help")=>{println!("{}",settings::HELP);return Ok(())}
        Some("content")=>return catalog::command(env::args_os().skip(2)),
        Some("create-player")=>return tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(management::profile_issue::create(env::args_os().skip(2))),
        Some("--list-routes")=>{println!("{}",routes::manifest());return Ok(())}
        Some("federation-check")=>return tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(rebuild_world::check(env::args_os().skip(2))),
        Some(cmd @ ("recover-fishing-level" | "fishing-rod-proof" | "recover-fishing-rods")) =>
            return tokio::runtime::Builder::new_current_thread().enable_all().build()?
                .block_on(accounts::import::fishing_recovery::command(cmd, env::args_os().skip(2))),
        Some(cmd @ ("--bind-sdk"|"--unbind-sdk"|"bind-sdk"|"unbind-sdk"))=>return tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(accounts::sdk::command(env::args_os().skip(2),cmd.trim_start_matches('-')=="unbind-sdk")),
        Some("--offline-operation")=>return tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(management::offline_command(env::args_os().skip(2))),
        Some("issue-profile"|"export-player")=>return tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(management::offline_command(env::args_os().skip(1))),
        _=>()
    }
    let config=settings::Settings::parse(env::args().skip(1))?;
    let workers=settings::Workers::configured(config.workers.as_deref())?;
    if config.info {println!("{}",serde_json::to_string(&workers)?);return Ok(())}
    let managed = !config.import && supervisor::is_worker();
    if !config.import && !managed {
        if let Some(panel) = management::Bindings::load()? {
            return tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(supervisor::host(panel));
        }
    }
    let admin_stop = Control::new(Phase::Running);
    let handoff = if managed { supervisor::watch_host(admin_stop.clone())? } else { None };
    tokio::runtime::Builder::new_multi_thread().worker_threads(workers.worker_threads)
        .enable_all().build()?.block_on(run(config, workers, admin_stop.clone(), handoff))?;
    // Only a clean drain and a fully dropped game runtime can ask the host to stay.
    if managed && admin_stop.phase() == Phase::Stopping {
        std::process::exit(supervisor::STANDBY);
    }
    Ok(())
}
async fn run(settings:settings::Settings,workers:settings::Workers,
    admin_stop:Arc<Control>,handoff:Option<supervisor::Handoff>) -> Result<()> {
    let settings::Settings{game,api,capacity,connections,import,public,cert,key,resources,..}=settings;
    let explicit_limit=capacity.is_some();
    let mut limit=capacity.unwrap_or(16384);
    anyhow::ensure!(connections > 0 && limit > 0, "connection limits must be positive");
    anyhow::ensure!(api.ip().is_loopback() && game.ip().is_loopback(), "use the TLS gateway for public connections");
    let mut options:PgConnectOptions=env::var("OFSF_DATABASE_URL").context("set OFSF_DATABASE_URL")?.parse()?;
    if !import {options=options.options([("statement_timeout","12s"),("lock_timeout","4s"),("idle_in_transaction_session_timeout","20s")]);}
    let mut lease=PgConnection::connect_with(&options.clone().application_name("ofsf-realm-control")).await?;
    let acquired=realm_lease::exclusive(&mut lease).await?;
    anyhow::ensure!(acquired,"another game server owns this realm database");
    if import {
        anyhow::ensure!(public.is_none() && cert.is_none() && key.is_none(), "offline import does not take TLS listener options");
        let mut source=import::SnapshotReader::stdin();
        return Box::pin(import::read(&mut lease,options,connections,&resources,&mut source))
            .await.with_context(||source.position());
    }
    let generation=realm_lease::Generation::start(&mut lease,true).await?;
    // Avoid opening the first concurrent gameplay connections while players
    // are waiting on their first room transfer. Leave small pools unchanged.
    let db=generation.pool(connections,Duration::from_secs(10))
        .min_connections(connections.div_ceil(8).min(4))
        .connect_with(options.application_name("ofsf-game")).await?;
    import::ensure_ready(&db).await?;
    let source_key = gateway_key::load(&db).await?;
    let gateway=match (public,cert,key) {
        (Some(address),Some(cert),Some(key))=>Some((TcpListener::bind(address).await?,rebuild_gateway::tls(&cert,&key).map_err(anyhow::Error::from_boxed)?)),
        (None,None,None)=>None,
        _=>anyhow::bail!("provide --tls-listen, --cert and --key together"),
    };
    accounts::seats::configure(game,api)?;
    feature_assets::install(&resources)?;
    let runtime = Arc::new(runtime::Runtime::open(db, &resources).await?);
    accounts::sdk::configure(&runtime.accounts.pool,game.ip()).await?;
    runtime.refresh_abyss().await?;
    management::calendar::reload(&runtime.accounts.pool).await?;
    management::resources::load(&runtime.accounts.pool).await?;
    // The restart completes the original two-minute maintenance announcement.
    sqlx::query("DELETE FROM of_native_update_warning WHERE singleton").execute(&runtime.accounts.pool).await?;
    if !explicit_limit {
        if let Some(saved)=sqlx::query_scalar::<_,i32>("SELECT lim FROM of_native_capacity WHERE singleton").fetch_optional(&runtime.accounts.pool).await?{limit=saved as usize}
    }
    let admissions=rebuild_gateway::Admission::new(limit,128);
    let game_socket = TcpListener::bind(game).await?;
    let http_socket = TcpListener::bind(api).await?;
    let (stop, watch) = watch::channel(false);
    let (report_stop, report_watch) = watch::channel(false);
    let report_task = moderation::start(runtime.accounts.pool.clone(), report_watch).await?;
    let mod_task = runtime.mod_extension.as_ref().map(|_| {
        let runtime = runtime.clone();
        let stop = watch.clone();
        tokio::spawn(async move {
            tokio::join!(
                mod_extension::Extension::run(runtime.clone(), stop.clone()),
                runtime.chat.maintain_receipts(stop),
            );
        })
    });
    let world_tasks=scene::federation::start(runtime.clone(),watch.clone()).await?;
    if admin_stop.phase() == Phase::Exiting { return Ok(()); }
    let admin_listener=management::prepare(runtime.clone(),admissions.clone(),admin_stop.clone(),
        (http_socket.local_addr()?,game_socket.local_addr()?),handoff).await?;
    if admin_stop.phase() == Phase::Exiting { return Ok(()); }
    realm_lease::publish_ready(&mut lease).await?;
    let partner_tasks = scene::partners::start(&runtime, watch.clone()).await;
    let deck_task=tokio::spawn(deck::run(runtime.clone(),watch.clone()));
    let rounds_task=tokio::spawn(multiplayer::service()?.maintain(runtime.clone(),watch.clone()));
    let snapshot_task=tokio::spawn(runtime.clone().maintain(watch.clone()));
    println!("Rust game={} http={} connections={limit} postgres_pool={connections} workers={} worker_source={} logical_cpus={}", game_socket.local_addr()?, http_socket.local_addr()?,workers.worker_threads,workers.source,workers.logical_cpus);
    let game_socket_port=game_socket.local_addr()?.port();
    let actual_http=http_socket.local_addr()?;
    let mut gateway_stop=watch.clone();
    let tls_admission=admissions.clone();
    let game_sessions=network::Server::shared(&admissions);
    let public_sessions=game_sessions.clone();
    let public_runtime=runtime.clone();
    let public_stop=watch.clone();
    let gateway=async move{
        if let Some((listener,tls))=gateway{
            rebuild_gateway::serve_with_routes(listener,tls,actual_http,source_key,tls_admission.clone(),async move{let _=gateway_stop.changed().await;},move |read,write,deck|{
                let (runtime,server,slots,stop)=(public_runtime.clone(),public_sessions.clone(),tls_admission.clone(),public_stop.clone());
                async move{
                    if deck {crate::deck::serve(runtime,read,write,stop).await}
                    else{network::serve_tls(read,write,runtime,server,slots,stop).await}
                }
            }).await
        }else{
            let _=gateway_stop.changed().await;Ok(())
        }
    };
    let game = network::serve_tcp(game_socket, runtime.clone(), game_sessions, admissions.clone(), watch.clone());
    let (manager_stop, manager_watch)=watch::channel(false);
    let manager=management::serve(admin_listener,manager_watch);
    let api = http::serve(http_socket, runtime.clone(), watch, game_socket_port,source_key);
    tokio::pin!(game, api,gateway,manager);
    let lost_owner=tokio::select! {
        r = &mut game => {r?; anyhow::bail!("game listener stopped unexpectedly")}
        r = &mut api => {r?; anyhow::bail!("account listener stopped unexpectedly")}
        r = &mut gateway => {r?; anyhow::bail!("TLS listener stopped unexpectedly")}
        r = &mut manager => {r?; anyhow::bail!("management listener stopped unexpectedly")}
        _ = async { loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            if !matches!(tokio::time::timeout(Duration::from_secs(4),sqlx::query("SELECT 1").execute(&mut lease)).await,Ok(Ok(_))){break}
        }} => true,
        r = async {
            tokio::select! { _=admin_stop.wait()=>{}, r=shutdown_signal()=>{r?;admin_stop.exit();} }
            management::announce_shutdown(&runtime.scene).await;
            Ok::<(),std::io::Error>(())
        } => {r?; false}
    };
    stop.send_replace(true);
    let lost_owner=lost_owner || !matches!(tokio::time::timeout(Duration::from_secs(4),realm_lease::withdraw_ready(&mut lease)).await,Ok(Ok(())));
    // Keep session/status available through a requested game drain. Lost
    // ownership and full exit still close management with the other listeners.
    if lost_owner || admin_stop.phase() != Phase::Stopping { manager_stop.send_replace(true); }
    let (g,h,t) = tokio::join!(game,api,gateway);
    g?;
    h?;
    t?;
    deck_task.await?;
    rounds_task.await?;
    snapshot_task.await?;
    if let Some(task) = mod_task { task.await?; }
    // Readers can still publish observations while the sockets drain.
    report_stop.send_replace(true);
    report_task.await?;
    for task in partner_tasks { let _ = task.await; }
    for task in world_tasks {task.await??;}
    manager_stop.send_replace(true);
    manager.await?;
    anyhow::ensure!(!lost_owner,"lost PostgreSQL realm ownership");
    Ok(())
}

async fn shutdown_signal()->std::io::Result<()>{
    #[cfg(unix)] {
        use tokio::signal::unix::{signal,SignalKind};
        let mut terminate=signal(SignalKind::terminate())?;
        tokio::select!{r=tokio::signal::ctrl_c()=>r,_=terminate.recv()=>Ok(())}
    }
    #[cfg(windows)] {
        let mut close=tokio::signal::windows::ctrl_break()?;
        tokio::select!{r=tokio::signal::ctrl_c()=>r,_=close.recv()=>Ok(())}
    }
}
