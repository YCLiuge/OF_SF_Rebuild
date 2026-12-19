use crate::{config::Topology, frame, tls};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Instant,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{watch, Semaphore, SemaphorePermit},
    task::{JoinHandle, JoinSet},
    time::timeout,
};
use tokio_rustls::{
    client::TlsStream,
    rustls::pki_types::{CertificateDer, ServerName},
    TlsAcceptor, TlsConnector,
};

pub type Handler = Arc<dyn Fn(&str, Value) -> Result<Value> + Send + Sync>;
type Channel = TlsStream<TcpStream>;
const PER_PEER: usize = 4;

struct Peer {
    outbound: Semaphore,
    waiting: Semaphore,
    inbound: Semaphore,
    // Only a checked-out channel can perform an exchange. No lock is held
    // during DNS, TLS, frame I/O or a remote handler call.
    idle: Mutex<Vec<(Instant, Channel)>>,
}

impl Peer {
    async fn checkout(&self) -> Result<SemaphorePermit<'_>> {
        if let Ok(slot) = self.outbound.try_acquire() {
            return Ok(slot);
        }
        // Bound the waiting payloads independently from pooled sockets.
        let _waiting = self
            .waiting
            .try_acquire()
            .context("world peer queue is full")?;
        Ok(timeout(frame::TIMEOUT, self.outbound.acquire()).await??)
    }
}

pub struct World {
    pub topology: Topology,
    client: TlsConnector,
    server: TlsAcceptor,
    peers: HashMap<String, Peer>,
    hello: Value,
    stop: OnceLock<watch::Receiver<bool>>,
}

impl World {
    pub fn load(path: &Path) -> Result<Arc<Self>> {
        let topology = Topology::load(path)?;
        let (client, server) = tls::configure(&topology)?;
        let hello =
            json!({"wire":"OF-SF/WORLD/1","node":topology.node_id,"manifest":topology.digest});
        let peers = topology
            .nodes
            .keys()
            .filter(|n| **n != topology.node_id)
            .map(|name| {
                (
                    name.clone(),
                    Peer {
                        inbound: Semaphore::new(PER_PEER),
                        outbound: Semaphore::new(PER_PEER),
                        waiting: Semaphore::new(32),
                        idle: Mutex::new(Vec::new()),
                    },
                )
            })
            .collect();
        Ok(Arc::new(Self {
            topology,
            client,
            server,
            peers,
            hello,
            stop: OnceLock::new(),
        }))
    }

    fn authenticated_node(&self, chain: Option<&[CertificateDer<'_>]>) -> Result<&str> {
        let leaf = chain
            .and_then(|v| v.first())
            .context("world peer did not authenticate")?;
        let pin: [u8; 32] = Sha256::digest(leaf.as_ref()).into();
        self.topology
            .pins
            .get(&pin)
            .filter(|n| self.peers.contains_key(*n))
            .map(String::as_str)
            .context("unrecognized world peer")
    }

    fn check_hello(&self, msg: Value, peer: &str) -> Result<()> {
        ensure!(
            msg.as_object().is_some_and(|o| o.len() == 3)
                && msg["wire"] == self.hello["wire"]
                && msg["manifest"] == self.hello["manifest"]
                && msg["node"] == peer,
            "world peer identity or manifest differs"
        );
        Ok(())
    }

    async fn connect(&self, peer: &str, slots: &Peer) -> Result<Channel> {
        {
            let mut idle = slots.idle.lock().expect("world idle pool");
            while let Some((stamp, channel)) = idle.pop() {
                if stamp.elapsed() < frame::IDLE / 2 {
                    return Ok(channel);
                }
            }
        }
        let node = &self.topology.nodes[peer];
        let raw = timeout(
            frame::TIMEOUT,
            TcpStream::connect((node.host.as_str(), node.port)),
        )
        .await??;
        raw.set_nodelay(true)?;
        let name = ServerName::try_from(node.host.clone())?;
        let mut tls = timeout(frame::TIMEOUT, self.client.connect(name, raw)).await??;
        ensure!(
            self.authenticated_node(tls.get_ref().1.peer_certificates())? == peer,
            "incorrect world peer certificate"
        );
        frame::send(&mut tls, &self.hello, frame::HELLO).await?;
        self.check_hello(
            frame::read(&mut tls, frame::HELLO, frame::TIMEOUT).await?,
            peer,
        )?;
        Ok(tls)
    }

    pub async fn probe(&self, peer: &str) -> Result<()> {
        let slots = self.peers.get(peer).context("unknown world peer")?;
        let _slot = slots.checkout().await?;
        let mut channel = self.connect(peer, slots).await?;
        frame::send(&mut channel, &json!({"ping":1}), frame::MESSAGE).await?;
        ensure!(
            frame::read(&mut channel, frame::MESSAGE, frame::TIMEOUT).await? == json!({"pong":1}),
            "world health check rejected"
        );
        Ok(())
    }

    pub async fn call(&self, peer: &str, payload: Value) -> Result<Value> {
        let slots = self.peers.get(peer).context("unknown world peer")?;
        ensure!(payload.is_object(), "world RPC must be an object");
        let mut stop = self.stop.get().context("world is not running")?.clone();
        ensure!(!*stop.borrow(), "world is stopping");
        tokio::select! {
            biased;
            _ = stop.wait_for(|closed| *closed) => bail!("world is stopping"),
            result = self.exchange(peer, slots, payload) => result,
        }
    }

    async fn exchange(&self, peer: &str, slots: &Peer, payload: Value) -> Result<Value> {
        let _slot = slots.checkout().await?;
        let mut channel = self.connect(peer, slots).await?;
        // A lost acknowledgement is ambiguous. Replaying a stateful operation
        // on a new stream would apply it twice.
        frame::send(&mut channel, &json!({"rpc":payload}), frame::MESSAGE).await?;
        let mut reply = frame::read(&mut channel, frame::MESSAGE, frame::TIMEOUT).await?;
        ensure!(
            reply.as_object().is_some_and(|o| o.len() == 1) && reply["ok"].is_object(),
            "world peer rejected request"
        );
        let mut idle = slots.idle.lock().expect("world idle pool");
        if !*self.stop.get().expect("running world").borrow() {
            idle.push((Instant::now(), channel));
        }
        Ok(reply["ok"].take())
    }

    async fn accept(
        &self,
        raw: TcpStream,
        handler: Handler,
        mut stop: watch::Receiver<bool>,
    ) -> Result<()> {
        raw.set_nodelay(true)?;
        let (mut channel, peer) = tokio::select! {
            biased;
            _ = stop.wait_for(|closed| *closed) => return Ok(()),
            result = async {
                let mut channel = timeout(frame::TIMEOUT, self.server.accept(raw)).await??;
                let peer = self.authenticated_node(channel.get_ref().1.peer_certificates())?;
                self.check_hello(frame::read(&mut channel, frame::HELLO, frame::TIMEOUT).await?, peer)?;
                Ok::<_, anyhow::Error>((channel, peer))
            } => result?,
        };
        let _slot = self.peers[peer].inbound.try_acquire()?;
        frame::send(&mut channel, &self.hello, frame::HELLO).await?;
        loop {
            let mut value = tokio::select! {
                biased;
                _ = stop.wait_for(|closed| *closed) => return Ok(()),
                frame = frame::read(&mut channel, frame::MESSAGE, frame::IDLE) => frame?,
            };
            if value == json!({"ping":1}) {
                frame::send(&mut channel, &json!({"pong":1}), frame::MESSAGE).await?;
                continue;
            }
            let mut response = json!({"error":"rejected"});
            if value.as_object().is_some_and(|o| o.len() == 1) && value["rpc"].is_object() {
                let rpc = value["rpc"].take();
                let handler = handler.clone();
                let source = peer.to_owned();
                // Snapshot processing and its room-state mutex never run on a
                // Tokio network worker. Each admitted stream has one in-flight job.
                if let Ok(reply) =
                    tokio::task::spawn_blocking(move || handler(&source, rpc)).await?
                {
                    if reply.is_object() {
                        response = json!({"ok":reply});
                    }
                }
            }
            frame::send_reply(&mut channel, &response).await?;
        }
    }

    pub async fn listen(
        self: &Arc<Self>,
        handler: Handler,
        stop: watch::Receiver<bool>,
    ) -> Result<JoinHandle<Result<()>>> {
        let port = self.topology.nodes[&self.topology.node_id].port;
        let listener = TcpListener::bind((self.topology.bind.as_str(), port)).await?;
        self.stop
            .set(stop.clone())
            .map_err(|_| anyhow::anyhow!("world listener already started"))?;
        let slots = Arc::new(Semaphore::new(
            (self.topology.nodes.len() * 4 + 4).clamp(8, 128),
        ));
        let world = self.clone();
        Ok(tokio::spawn(async move {
            let mut stop = stop;
            let mut connections = JoinSet::new();
            while !*stop.borrow() {
                tokio::select! {
                    biased;
                    _ = async { let _ = stop.wait_for(|closed| *closed).await; } => break,
                    Some(_) = connections.join_next(), if !connections.is_empty() => {},
                    result = listener.accept() => {
                        let (raw, _) = match result {
                            Ok(accepted) => accepted,
                            Err(_) => {
                                // Resource pressure and aborted accepts are transient.
                                // Back off without tearing down other nodes' live channels.
                                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                                continue;
                            }
                        };
                        let Ok(slot) = slots.clone().try_acquire_owned() else { continue };
                        let world = world.clone();
                        let handler = handler.clone();
                        let stop = stop.clone();
                        connections.spawn(async move {
                            let _slot = slot;
                            let _ = world.accept(raw, handler, stop).await;
                        });
                    }
                }
            }
            // Idle reads observe the stop signal; accepted callbacks complete
            // before returning the realm lease to another server.
            while connections.join_next().await.is_some() {}
            for peer in world.peers.values() {
                peer.idle.lock().expect("world idle pool").clear();
            }
            Ok(())
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn busy_peer_has_bounded_waiters_independent_of_other_peers() {
        fn peer() -> Peer {
            Peer {
                outbound: Semaphore::new(PER_PEER),
                waiting: Semaphore::new(32),
                inbound: Semaphore::new(PER_PEER),
                idle: Mutex::new(Vec::new()),
            }
        }
        let busy = Arc::new(peer());
        let healthy = peer();
        let slots = busy.outbound.acquire_many(PER_PEER as u32).await.unwrap();
        let mut waiters = JoinSet::new();
        for _ in 0..32 {
            let busy = busy.clone();
            waiters.spawn(async move { busy.checkout().await.is_ok() });
        }
        timeout(std::time::Duration::from_secs(1), async {
            while busy.waiting.available_permits() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let overflow = busy.checkout().await.err().unwrap();
        assert!(overflow.to_string().contains("queue is full"));
        assert!(healthy.checkout().await.is_ok());
        drop(slots);
        while let Some(result) = waiters.join_next().await {
            assert!(result.unwrap());
        }
    }
}

pub async fn check(args: impl Iterator<Item = OsString>) -> Result<()> {
    let mut config: Option<PathBuf> = None;
    let mut probe = false;
    let mut args = args;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--config") => config = Some(args.next().context("missing --config path")?.into()),
            Some("--peers") => probe = true,
            Some("--help" | "-h") => {
                println!("federation-check --config FILE [--peers]");
                return Ok(());
            }
            _ => bail!("usage: federation-check --config FILE [--peers]"),
        }
    }
    let world = World::load(&config.context("provide --config FILE")?)?;
    let mut tasks = JoinSet::new();
    if probe {
        for name in world.peers.keys().cloned() {
            let world = world.clone();
            tasks.spawn(async move {
                let status = match world.probe(&name).await {
                    Ok(()) => "ok",
                    Err(error) => {
                        eprintln!("World peer {name}: {error:#}");
                        "World peer health check failed"
                    }
                };
                (name, status)
            });
        }
    }
    let mut checks = BTreeMap::new();
    while let Some(check) = tasks.join_next().await {
        let (name, result) = check?;
        checks.insert(name, result);
    }
    let t = &world.topology;
    println!(
        "{}",
        json!({"world":t.world,"node":t.node_id,"manifest":t.digest,"owners":t.scenes,"uids":t.uid_ranges,"checks":checks})
    );
    ensure!(
        checks.values().all(|v| *v == "ok"),
        "world peer health check failed"
    );
    Ok(())
}
