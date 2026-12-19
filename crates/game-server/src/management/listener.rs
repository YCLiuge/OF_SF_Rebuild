//! Both management listeners share one dedicated Tokio runtime, SQL pools and admission budget.
use super::{endpoint::Endpoint, identity, protocol, status};
use crate::runtime::Runtime;
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::{env, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    net::TcpListener,
    sync::{oneshot, watch, Semaphore},
    task::JoinSet,
};
use tokio_rustls::TlsAcceptor;

const MAX_CLIENTS: usize = 16;

struct HttpsSettings {
    listen: SocketAddr,
    endpoint: Endpoint,
    cert: PathBuf,
    key: PathBuf,
}
impl HttpsSettings {
    fn from_env() -> Result<Option<Self>> {
        const NAMES: [&str; 4] = [
            "OFSF_ADMIN_HTTPS_LISTEN",
            "OFSF_ADMIN_HTTPS_ORIGIN",
            "OFSF_ADMIN_HTTPS_CERT",
            "OFSF_ADMIN_HTTPS_KEY",
        ];
        if NAMES.iter().all(|name| env::var_os(name).is_none()) {
            return Ok(None);
        }
        let value = |n: &str| env::var(n).with_context(|| format!("HTTPS management requires {n}"));
        let listen: SocketAddr = value(NAMES[0])?
            .parse()
            .context("invalid OFSF_ADMIN_HTTPS_LISTEN")?;
        ensure!(
            listen.port() != 0,
            "OFSF_ADMIN_HTTPS_LISTEN requires a nonzero port"
        );
        Ok(Some(Self {
            listen,
            endpoint: Endpoint::https(listen.port(), &value(NAMES[1])?)?,
            cert: value(NAMES[2])?.into(),
            key: value(NAMES[3])?.into(),
        }))
    }
}
struct Ingress {
    listener: TcpListener,
    endpoint: Arc<Endpoint>,
    tls: Option<TlsAcceptor>,
}

pub(crate) struct ManagerListener {
    start: oneshot::Sender<watch::Receiver<bool>>,
    finished: oneshot::Receiver<Result<()>>,
}

pub(crate) async fn prepare(
    rt: Arc<Runtime>,
    admission: Arc<rebuild_gateway::Admission>,
    shutdown: Arc<tokio::sync::Notify>,
    listeners: (SocketAddr, SocketAddr),
) -> Result<Option<ManagerListener>> {
    let port = env::var("OF_ADMIN_PORT")
        .unwrap_or_else(|_| "0".into())
        .parse::<u16>()
        .context("invalid OF_ADMIN_PORT")?;
    let https = HttpsSettings::from_env()?;
    if port == 0 && https.is_none() {
        return Ok(None);
    }
    let threads = env::var("OFSF_ADMIN_WORKER_THREADS")
        .unwrap_or_else(|_| "1".into())
        .parse::<usize>()
        .context("invalid OFSF_ADMIN_WORKER_THREADS")?;
    ensure!(
        (1..=64).contains(&threads),
        "OFSF_ADMIN_WORKER_THREADS must be in 1..=64"
    );
    let game_threads = tokio::runtime::Handle::current().metrics().num_workers();
    let (ready, opened) = oneshot::channel();
    let (start, begin) = oneshot::channel();
    let (done, finished) = oneshot::channel();
    std::thread::Builder::new()
        .name("ofsf-manager-control".into())
        .spawn(move || {
            let scheduler = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(threads)
                .max_blocking_threads(threads.max(2))
                .thread_name("ofsf-manager")
                .enable_all()
                .build()
            {
                Ok(scheduler) => scheduler,
                Err(error) => {
                    let _ = ready.send(Err(error.into()));
                    return;
                }
            };
            let outcome = scheduler.block_on(async move {
                match open(
                    rt,
                    admission,
                    shutdown,
                    listeners,
                    port,
                    https,
                    game_threads,
                )
                .await
                {
                    Ok((listener, service)) => {
                        // Main opens player ingress only after the management listener is ready.
                        if ready.send(Ok(())).is_ok() {
                            if let Ok(stop) = begin.await {
                                return accept(listener, service, stop).await;
                            }
                        }
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                    }
                }
                Ok(())
            });
            drop(scheduler);
            let _ = done.send(outcome);
        })?;
    opened.await.context("management startup interrupted")??;
    Ok(Some(ManagerListener { start, finished }))
}

pub(crate) async fn serve(
    manager: Option<ManagerListener>,
    mut stop: watch::Receiver<bool>,
) -> Result<()> {
    let Some(manager) = manager else {
        let _ = stop.wait_for(|value| *value).await;
        return Ok(());
    };
    manager
        .start
        .send(stop)
        .map_err(|_| anyhow::anyhow!("management scheduler stopped before serving"))?;
    manager
        .finished
        .await
        .context("management scheduler stopped unexpectedly")?
}

async fn open(
    rt: Arc<Runtime>,
    admission: Arc<rebuild_gateway::Admission>,
    shutdown: Arc<tokio::sync::Notify>,
    listeners: (std::net::SocketAddr, std::net::SocketAddr),
    port: u16,
    https: Option<HttpsSettings>,
    game_threads: usize,
) -> Result<(Vec<Ingress>, Arc<protocol::Service>)> {
    let token = env::var("OF_ADMIN_TOKEN").context("management requires OF_ADMIN_TOKEN")?;
    ensure!(
        (32..=256).contains(&token.len())
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b)),
        "OF_ADMIN_TOKEN requires 32..256 URL-safe characters"
    );
    let mut ingress = Vec::new();
    if port != 0 {
        let listener = TcpListener::bind(("127.0.0.1", port))
            .await
            .context("loopback management bind")?;
        ingress.push(Ingress {
            listener,
            endpoint: Arc::new(Endpoint::loopback(port)),
            tls: None,
        });
    }
    if let Some(https) = https {
        let tls = rebuild_gateway::tls(&https.cert, &https.key)
            .map_err(anyhow::Error::from_boxed)
            .context("management TLS certificate and key")?;
        let listener = TcpListener::bind(https.listen)
            .await
            .context("HTTPS management bind")?;
        ingress.push(Ingress {
            listener,
            endpoint: Arc::new(https.endpoint),
            tls: Some(tls),
        });
    }
    let identity =
        identity::Authority::open(Sha256::digest(format!("Bearer {token}")).into()).await?;
    let connect = rt
        .accounts
        .pool
        .connect_options()
        .as_ref()
        .clone()
        .application_name("ofsf-manager")
        .options([
            ("statement_timeout", "3s"),
            ("lock_timeout", "1s"),
            ("idle_in_transaction_session_timeout", "8s"),
        ]);
    let pool = || {
        rt.accounts
            .pool
            .options()
            .clone()
            .max_connections(2)
            .acquire_timeout(Duration::from_secs(2))
    };
    let write = pool().connect_lazy_with(connect.clone());
    let read = pool().connect_lazy_with(connect.options([("default_transaction_read_only", "on")]));
    let service = Arc::new(protocol::Service {
        reader: status::Manager::new(rt, read, admission, listeners, game_threads),
        identity,
        write,
        shutdown,
    });
    Ok((ingress, service))
}

async fn accept(
    ingress: Vec<Ingress>,
    service: Arc<protocol::Service>,
    stop: watch::Receiver<bool>,
) -> Result<()> {
    let slots = Arc::new(Semaphore::new(MAX_CLIENTS));
    let mut listeners = JoinSet::new();
    for binding in ingress {
        listeners.spawn(accept_one(
            binding,
            service.clone(),
            slots.clone(),
            stop.clone(),
        ));
    }
    while let Some(result) = listeners.join_next().await {
        result??;
    }
    Ok(())
}

async fn accept_one(
    binding: Ingress,
    service: Arc<protocol::Service>,
    slots: Arc<Semaphore>,
    mut stop: watch::Receiver<bool>,
) -> Result<()> {
    let Ingress {
        listener,
        endpoint,
        tls,
    } = binding;
    let mut clients = JoinSet::new();
    loop {
        let (socket, _) = tokio::select! {
            biased;
            _ = stop.wait_for(|value| *value) => break,
            Some(_) = clients.join_next(), if !clients.is_empty() => continue,
            next = listener.accept() => next?,
        };
        // Each listener holds at most one accepted waiter. Other arrivals stay in the OS backlog.
        let permit = tokio::select! {
            biased;
            _ = stop.wait_for(|value| *value) => break,
            slot = slots.clone().acquire_owned() => slot?,
        };
        let service = service.clone();
        let endpoint = endpoint.clone();
        let tls = tls.clone();
        clients.spawn(async move {
            let _permit = permit;
            if let Some(acceptor) = tls {
                if let Ok(Ok(stream)) = tokio::time::timeout(Duration::from_secs(4), acceptor.accept(socket)).await {
                    let _ = protocol::client(stream, &service, &endpoint).await;
                }
            } else {
                let _ = protocol::client(socket, &service, &endpoint).await;
            }
        });
    }
    drop(listener);
    // Requests admitted before the stop may still owe a commit, audit record and reply.
    while clients.join_next().await.is_some() {}
    Ok(())
}
