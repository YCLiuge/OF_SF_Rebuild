//! Independent signed channels on the existing read-only HTTPS object routes.
//! No game database, Mod publication scope, or per-player state is involved.
use super::{
    byte_range, capacity::Capacity, hash_string, read_small, reject_reparse, Artifact, Request,
    Server,
};
use anyhow::{ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use of_delivery_control::{Control, Limits};
use ring::signature::{UnparsedPublicKey, RSA_PKCS1_2048_8192_SHA256};
use serde::Deserialize;
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{io::AsyncWriteExt, net::TcpStream, sync::watch, time::timeout};

mod components;
mod entry;
mod launcher;

pub(super) const LAUNCHER: &str = "windows-launcher";
pub(super) const COMPONENTS: &str = "windows-components";
const CHANNELS: [(&str, &str); 4] = [
    ("android", "ofsf.android.v1"),
    ("windows-taptap", "ofsf.windows.taptap.v1"),
    (LAUNCHER, "ofsf.windows.launcher.v1"),
    (COMPONENTS, "ofsf.windows.components.v1"),
];
const MAX_MANIFEST: u64 = 512 * 1024;
const BLOCK: u64 = 8 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    store: PathBuf,
    public_key: String, // base64 RSA PKCS#1 DER, provisioned separately from the store
    bytes_per_second: u64,
    parallel: usize,
    control: Option<PathBuf>,
}

#[derive(Deserialize)]
struct Envelope {
    payload: String,
    signature: String,
}

#[derive(Deserialize)]
struct Metadata {
    schema: u32,
    channel: String,
    sequence: u64,
    block: u64,
    #[serde(flatten)]
    payload: Platform,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Platform {
    Android {
        base: Item,
        resources: Item,
        ui: Item,
        bootstrap: Option<Item>,
    },
    Windows {
        pack: Item,
        index: Item,
    },
}
#[derive(Deserialize)]
struct Item {
    sha256: String,
    size: u64,
    chunks: Vec<String>,
}

struct Version {
    sequence: u64,
    bytes: Vec<u8>,
    files: HashMap<String, Artifact>,
}
struct Catalog {
    current: Arc<Version>,
    previous: Option<Arc<Version>>,
}

pub(super) struct Downloads {
    routes: Vec<(String, watch::Receiver<Option<Arc<Catalog>>>)>,
    entry: PathBuf,
    capacity: Arc<Capacity>,
}

impl Config {
    fn read(&self, name: &str, scope: &str, old: Option<&Version>) -> Result<Option<Version>> {
        // A publishing tool writes all objects first and then atomically replaces the channel manifest.
        let path = self.store.join(format!("{name}.json"));
        if !path.try_exists()? {
            return Ok(None);
        }
        let single_object = matches!(name, LAUNCHER | COMPONENTS);
        let limit = if single_object {
            ensure!(
                fs::symlink_metadata(&path)?.is_file(),
                "invalid {name} manifest"
            );
            launcher::MAX_MANIFEST
        } else {
            MAX_MANIFEST
        };
        let bytes = read_small(&path, limit)?;
        if old.is_some_and(|v| v.bytes == bytes) {
            return Ok(None);
        }
        let doc: Envelope = serde_json::from_slice(&bytes)?;
        let payload = STANDARD.decode(doc.payload)?;
        let key = STANDARD.decode(&self.public_key)?;
        UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, key)
            .verify(&payload, &STANDARD.decode(doc.signature)?)
            .map_err(|_| anyhow::anyhow!("invalid game release signature"))?;
        if single_object {
            let (sequence, files) = if name == COMPONENTS {
                components::index(&self.store, &payload, scope, old)?
            } else {
                launcher::index(&self.store, &payload, scope, old)?
            };
            // A newer publication may have replaced the manifest while we verified the object.
            ensure!(
                read_small(&path, limit)? == bytes,
                "{name} manifest changed"
            );
            return Ok(Some(Version {
                sequence,
                bytes,
                files,
            }));
        }
        let doc: Metadata = serde_json::from_slice(&payload)?;
        ensure!(
            doc.channel == scope && doc.schema == 1 && doc.block == BLOCK,
            "invalid game channel"
        );
        ensure!(
            doc.sequence > old.map_or(0, |v| v.sequence) && doc.sequence < (1 << 53),
            "stale game sequence"
        );
        let mut files = HashMap::new();
        let items = match (doc.payload, name) {
            (
                Platform::Android {
                    base,
                    resources,
                    ui,
                    bootstrap,
                },
                "android",
            ) => vec![Some(base), Some(resources), Some(ui), bootstrap],
            (Platform::Windows { pack, index }, "windows-taptap") => vec![Some(pack), Some(index)],
            _ => anyhow::bail!("wrong platform"),
        };
        for item in items.into_iter().flatten() {
            ensure!(
                hash_string(&item.sha256)
                    && item.size > 0
                    && item.size <= 32 * (1 << 30)
                    && item.chunks.len() as u64 == item.size.div_ceil(BLOCK)
                    && item.chunks.iter().all(|d| hash_string(d)),
                "invalid game object"
            );
            // Publication verifies full file hashes. Never rehash large files in a service startup or request.
            let path = self.store.join("objects").join(&item.sha256);
            let file = Artifact::open(&path, Some(item.size))?;
            ensure!(
                files.insert(item.sha256, file).is_none(),
                "duplicate game object"
            );
        }
        Ok(Some(Version {
            sequence: doc.sequence,
            bytes,
            files,
        }))
    }
}

impl Downloads {
    pub(super) fn load(root: &Path) -> Result<Option<Self>> {
        let path = root.join("delivery.json");
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => ensure!(other?.is_file(), "invalid game settings"),
        }
        let mut cfg: Config = serde_json::from_slice(&read_small(&path, 16384)?)?;
        let baseline = Limits {
            revision: 1,
            bytes_per_second: cfg.bytes_per_second,
            parallel: cfg.parallel,
        };
        ensure!(baseline.valid(), "invalid game capacity");
        ensure!(cfg.store.is_absolute(), "Game store must be absolute");
        reject_reparse(&cfg.store)?;
        cfg.store = cfg.store.canonicalize()?;
        let control = cfg.control.as_ref().map(Control::open).transpose()?;
        let limits = control
            .as_ref()
            .and_then(|ctrl| ctrl.limits().ok())
            .unwrap_or(Limits {
                revision: 0,
                ..baseline
            });
        let capacity = Arc::new(Capacity::new(limits));
        if let Some(ctrl) = control {
            capacity.watch(ctrl);
        }
        let cfg = Arc::new(cfg);
        let mut routes = Vec::new();
        for (name, scope) in CHANNELS {
            let first = cfg.read(name, scope, None).unwrap_or_else(|e| {
                eprintln!("Game channel {name} not ready: {e}");
                None
            });
            let (tx, rx) = watch::channel(first.map(|v| {
                Arc::new(Catalog {
                    current: Arc::new(v),
                    previous: None,
                })
            }));
            routes.push((format!("/mod/v1/realms/ofsf/channels/{name}/current"), rx));
            let cfg = cfg.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = tx.closed()=>break,
                        _ = tokio::time::sleep(Duration::from_secs(15))=>{}
                    }
                    let old = tx.borrow().as_ref().map(|c| c.current.clone());
                    let (config, previous) = (cfg.clone(), old.clone());
                    match tokio::task::spawn_blocking(move || {
                        config.read(name, scope, previous.as_deref())
                    })
                    .await
                    {
                        Ok(Ok(Some(next))) => {
                            tx.send_replace(Some(Arc::new(Catalog {
                                current: Arc::new(next),
                                previous: old,
                            })));
                        }
                        Ok(Ok(None)) => {}
                        _ => eprintln!(
                            "Game release {name} unavailable, retaining previous signed version"
                        ),
                    }
                }
            });
        }
        Ok(Some(Self {
            routes,
            entry: cfg.store.join("entry.json"),
            capacity,
        }))
    }

    pub(super) async fn serve(
        &self,
        server: &Server,
        s: &mut TcpStream,
        req: &Request<'_>,
    ) -> Option<Result<()>> {
        if let Some(id) = req
            .path
            .strip_prefix("/mod/v1/realms/ofsf/channels/entry-")
            .and_then(|suffix| suffix.strip_suffix("/current"))
        {
            let value = entry::current(&self.entry, id).await?;
            return Some(
                self.metadata(
                    server,
                    s,
                    req,
                    value.as_bytes(),
                    &[
                        ("Content-Type", "text/plain; charset=us-ascii"),
                        ("Cache-Control", "no-store"),
                    ],
                )
                .await,
            );
        }
        let mut found = None;
        for (path, rx) in &self.routes {
            let Some(view) = rx.borrow().clone() else {
                continue;
            };
            if req.path == path {
                return Some(
                    self.metadata(
                        server,
                        s,
                        req,
                        &view.current.bytes,
                        &[
                            ("Content-Type", "application/json"),
                            ("Cache-Control", "no-cache"),
                        ],
                    )
                    .await,
                );
            }
            if let Some(hash) = req.path.strip_prefix("/mod/v1/objects/") {
                for entry in [Some(&view.current), view.previous.as_ref()]
                    .into_iter()
                    .flatten()
                {
                    if entry.files.contains_key(hash) {
                        found = Some((entry.clone(), hash));
                        break;
                    }
                }
            }
        }
        let (entry, hash) = found?;
        let file = entry.files.get(hash)?;
        // Require bounded requests for large files. Each completed range releases its slot.
        if req.method == "GET" && file.size > BLOCK {
            let range = req.range.and_then(|r| byte_range(r, file.size));
            if !range.is_some_and(|(lo, hi)| hi - lo < BLOCK)
                || req.if_range.is_some_and(|tag| tag != format!("\"{hash}\""))
            {
                return Some(
                    server
                        .header(
                            s,
                            "416 Range Not Satisfiable",
                            &[("Content-Range", &format!("bytes */{}", file.size))],
                            0,
                        )
                        .await,
                );
            }
        }
        if req.method == "HEAD" {
            return Some(
                server
                    .http_object(s, req, file, hash, &self.capacity.rate)
                    .await,
            );
        }
        let Some(_slot) = self.capacity.acquire() else {
            return Some(
                server
                    .header(s, "429 Too Many Requests", &[("Retry-After", "4")], 0)
                    .await,
            );
        };
        Some(
            server
                .http_object(s, req, file, hash, &self.capacity.rate)
                .await,
        )
    }

    async fn metadata(
        &self,
        server: &Server,
        s: &mut TcpStream,
        req: &Request<'_>,
        data: &[u8],
        headers: &[(&str, &str)],
    ) -> Result<()> {
        server
            .header(s, "200 OK", headers, data.len() as u64)
            .await?;
        if req.method == "GET" {
            // Use the same budget without claiming any of the bulk transfer slots for metadata.
            for part in data.chunks(super::CHUNK) {
                self.capacity.rate.throttle(part.len()).await;
                timeout(server.deadline, s.write_all(part)).await??;
                self.capacity.rate.record(part.len());
            }
        }
        Ok(())
    }
}
