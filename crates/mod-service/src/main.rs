use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::HashMap, future::Future, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{watch, Semaphore},
    task::JoinSet,
};

mod bridge;
mod content;
mod player_ws;
mod realtime;
#[cfg(windows)]
use of_service_host as scm;

const USAGE: &str = "of-mod-service realtime [--listen 127.0.0.1:9000] [--default-channel general]
                        [--max-connections 12000] [--workers 4] [--ws-listen 127.0.0.1:9001]
of-mod-service content --release-root DIR [--listen 127.0.0.1:10086|off]
                       [--http-listen 127.0.0.1:10087] [--max-connections 64]
                       [--timeout-seconds 30] [--bytes-per-second 0] [--workers 2]
of-mod-service index-legacy --release-root DIR
Windows SCM workers also accept --service-name NAME [--drain-seconds 2]";

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let Some(role) = args.next() else {
        bail!("{USAGE}");
    };
    if role == "--help" || role == "-h" {
        println!("{USAGE}");
        return Ok(());
    }
    if role == "--version" {
        println!("of-mod-service {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    let mut options = HashMap::new();
    while let Some(key) = args.next() {
        if key == "--help" || key == "-h" {
            println!("{USAGE}");
            return Ok(());
        }
        ensure!(key.starts_with("--"), "expected option, got {key}");
        let value = args
            .next()
            .with_context(|| format!("missing value for {key}"))?;
        ensure!(
            options.insert(key.clone(), value).is_none(),
            "duplicate option {key}"
        );
    }
    if let Some(name) = options.remove("--service-name") {
        ensure!(
            matches!(role.as_str(), "realtime" | "content"),
            "SCM requires a worker role"
        );
        #[cfg(windows)]
        return scm::dispatch(name, move |stop, ready| {
            run(role, options, Some(stop), Some(ready))
        });
        #[cfg(not(windows))]
        {
            let _ = name;
            bail!("SCM service mode requires Windows");
        }
    }
    run(role, options, None, None)
}

fn run(
    role: String,
    mut options: HashMap<String, String>,
    stop: Option<watch::Receiver<bool>>,
    ready: Option<fn() -> Result<()>>,
) -> Result<()> {
    let drain = Duration::from_secs(number(&mut options, "--drain-seconds", "2", 0, 120)? as u64);
    let workers_default = if role == "realtime" { "4" } else { "2" };
    let workers = number(&mut options, "--workers", workers_default, 1, 56)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .enable_all()
        .build()?;
    runtime.block_on(async move {
        let cancelled = match stop {
            Some(stop) => stop,
            None => {
                let (stop, cancelled) = watch::channel(false);
                tokio::spawn(shutdown(stop));
                cancelled
            }
        };
        match role.as_str() {
            "index-legacy" => {
                let root = root(&mut options)?;
                unused(&options)?;
                content::index_legacy(&root)
            }
            "realtime" => {
                let address = address(&mut options, "--listen", "127.0.0.1:9000")?;
                let max = number(&mut options, "--max-connections", "12000", 1, 65536)?;
                let default = options
                    .remove("--default-channel")
                    .unwrap_or_else(|| "general".into());
                let ws = options
                    .remove("--ws-listen")
                    .map(|addr| addr.parse::<SocketAddr>())
                    .transpose()?;
                ensure!(
                    ws.is_none_or(|addr| addr.ip().is_loopback()),
                    "WebSocket origin must listen on loopback"
                );
                unused(&options)?;
                let service = Arc::new(realtime::Server::new(&default)?);
                let player_service = service.clone();
                let listener = bind(address, "realtime").await?;
                let slots = Arc::new(Semaphore::new(max));
                let legacy = serve(
                    listener,
                    slots.clone(),
                    cancelled.clone(),
                    drain,
                    move |socket, stop| {
                        let service = service.clone();
                        async move { service.session(socket, stop).await }
                    },
                );
                if let Some(addr) = ws {
                    let bridge = bridge::Bridge::spawn(bridge::Config {
                        pipe: setting("OFSF_MOD_PIPE")?,
                        realm: setting("OFSF_MOD_REALM")?,
                        module: setting("OFSF_MOD_MODULE")?,
                        game_sid: setting("OFSF_MOD_GAME_SID")?,
                        game_image: bridge::ImagePin::from_environment()?,
                    })?;
                    let listener = bind(addr, "managed player WebSocket").await?;
                    let managed = serve(listener, slots, cancelled, drain, move |socket, stop| {
                        player_ws::session(socket, bridge.clone(), player_service.clone(), stop)
                    });
                    report_ready(ready)?;
                    tokio::try_join!(legacy, managed)?;
                    Ok(())
                } else {
                    report_ready(ready)?;
                    legacy.await
                }
            }
            "content" => {
                let root = root(&mut options)?;
                let old = options
                    .remove("--listen")
                    .unwrap_or_else(|| "127.0.0.1:10086".into());
                let legacy = (old != "off")
                    .then(|| old.parse::<SocketAddr>())
                    .transpose()?;
                let http = options
                    .remove("--http-listen")
                    .map(|addr| addr.parse::<SocketAddr>())
                    .transpose()?;
                ensure!(
                    legacy.is_some() || http.is_some(),
                    "enable at least one content listener"
                );
                ensure!(
                    http.is_none_or(|addr| addr.ip().is_loopback()),
                    "HTTP origin must listen on loopback"
                );
                let max = number(&mut options, "--max-connections", "64", 1, 4096)?;
                let timeout = number(&mut options, "--timeout-seconds", "30", 1, 3600)?;
                let bandwidth = number(&mut options, "--bytes-per-second", "0", 0, usize::MAX)?;
                unused(&options)?;
                let service = Arc::new(content::Server::load(
                    &root,
                    legacy.is_some(),
                    http.is_some(),
                    Duration::from_secs(timeout as u64),
                    bandwidth as u64,
                )?);
                let mut listeners = Vec::new();
                if let Some(addr) = legacy {
                    listeners.push((bind(addr, "content legacy").await?, false));
                }
                if let Some(addr) = http {
                    listeners.push((bind(addr, "content HTTP").await?, true));
                }
                let slots = Arc::new(Semaphore::new(max));
                let mut servers = JoinSet::new();
                for (listener, http) in listeners {
                    let service = service.clone();
                    servers.spawn(serve(
                        listener,
                        slots.clone(),
                        cancelled.clone(),
                        drain,
                        move |socket, _| {
                            let service = service.clone();
                            async move {
                                if http {
                                    service.http(socket).await
                                } else {
                                    service.legacy(socket).await
                                }
                            }
                        },
                    ));
                }
                report_ready(ready)?;
                while let Some(result) = servers.join_next().await {
                    result??;
                }
                Ok(())
            }
            _ => bail!("{USAGE}"),
        }
    })
}

fn report_ready(ready: Option<fn() -> Result<()>>) -> Result<()> {
    ready.map_or(Ok(()), |report| report())
}

fn number(
    options: &mut HashMap<String, String>,
    key: &str,
    default: &str,
    min: usize,
    max: usize,
) -> Result<usize> {
    let value = options.remove(key).unwrap_or_else(|| default.into());
    let number = value
        .parse::<usize>()
        .with_context(|| format!("invalid {key}"))?;
    ensure!((min..=max).contains(&number), "{key} must be {min}..{max}");
    Ok(number)
}

fn setting(key: &str) -> Result<String> {
    std::env::var(key)
        .with_context(|| format!("{key} is required for the managed WebSocket listener"))
}

fn root(options: &mut HashMap<String, String>) -> Result<PathBuf> {
    Ok(PathBuf::from(
        options
            .remove("--release-root")
            .context("--release-root is required")?,
    ))
}

fn address(options: &mut HashMap<String, String>, key: &str, default: &str) -> Result<SocketAddr> {
    let value = options.remove(key).unwrap_or_else(|| default.into());
    value.parse().with_context(|| format!("invalid {key}"))
}

fn unused(options: &HashMap<String, String>) -> Result<()> {
    ensure!(
        options.is_empty(),
        "unknown option {}",
        options.keys().next().unwrap()
    );
    Ok(())
}

async fn bind(addr: SocketAddr, role: &str) -> Result<TcpListener> {
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("{role} bind {addr}"))?;
    println!("of-mod-service {role} listening {}", listener.local_addr()?);
    Ok(listener)
}

async fn shutdown(stop: watch::Sender<bool>) {
    #[cfg(unix)]
    if let Ok(mut terminated) =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = terminated.recv() => (),
            _ = tokio::signal::ctrl_c() => (),
        }
        let _ = stop.send(true);
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
    let _ = stop.send(true);
}

async fn serve<F, S>(
    listener: TcpListener,
    slots: Arc<Semaphore>,
    mut stop: watch::Receiver<bool>,
    drain: Duration,
    session: F,
) -> Result<()>
where
    F: Fn(TcpStream, watch::Receiver<bool>) -> S,
    S: Future<Output = Result<()>> + Send + 'static,
{
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            _ = clients.join_next(), if !clients.is_empty() => (),
            accepted = listener.accept() => {
                let (socket, _) = accepted?;
                if let Ok(slot) = slots.clone().try_acquire_owned() {
                    let work = session(socket, stop.clone());
                    clients.spawn(async move {
                        let _slot = slot;
                        let _ = work.await;
                    });
                }
            }
        }
    }
    drop(listener);
    let _ = tokio::time::timeout(drain, async {
        while clients.join_next().await.is_some() {}
    })
    .await;
    clients.shutdown().await;
    Ok(())
}
