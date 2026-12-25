//! Only the HTTP catalog follows a live store. The trust anchor and scope are
//! loaded once from the service root, never from the writable release store.
use super::{
    hash_string, lower_hex, read_small, reject_reparse, verify_open_path, ActiveManifest, Artifact,
    Catalog,
};
use anyhow::{ensure, Context, Result};
use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_FIXED};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read},
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::watch;

mod manifest;
#[cfg(test)]
mod tests;

const CONFIG: &str = "managed-live.json";
const MAX_SEQUENCE: u64 = (1 << 53) - 1;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    store: PathBuf,
    public_key: String,
    realm: String,
    channel: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Pointer {
    sequence: u64,
    digest: String,
}

#[derive(Clone)]
pub(super) struct Catalogs {
    pub(super) current: Arc<Catalog>,
    previous: Option<Arc<Catalog>>,
}

impl Catalogs {
    pub(super) fn object(&self, hash: &str) -> Option<&Artifact> {
        self.current
            .objects
            .get(hash)
            .or_else(|| self.previous.as_ref()?.objects.get(hash))
    }
}

pub(super) fn load(root: &Path, http: bool) -> Result<watch::Receiver<Catalogs>> {
    let mut catalog = Catalog::default();
    let mut live = None;
    if http {
        if let Some(config) = Config::load(root)? {
            let pointer = config.pointer()?;
            catalog = config
                .verify(&pointer)
                .context("initial managed generation")?;
            println!("managed content loaded sequence {}", pointer.sequence);
            live = Some((config, pointer));
        } else {
            // Only an absent directory can be a delivery-only root. An existing static
            // catalog, including an empty or unreadable one, must pass the usual checks.
            match fs::symlink_metadata(root.join("manifests")) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                _ => catalog.read_manifests(root)?,
            }
        }
    }
    let (sender, receiver) = watch::channel(Catalogs {
        current: Arc::new(catalog),
        previous: None,
    });
    if let Some((config, pointer)) = live {
        tokio::spawn(Arc::new(config).follow(pointer, sender));
    }
    Ok(receiver)
}

impl Config {
    fn load(root: &Path) -> Result<Option<Self>> {
        let path = root.join(CONFIG);
        match fs::symlink_metadata(&path) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => ensure!(result?.is_file(), "expected a regular {CONFIG}"),
        }
        let mut config: Self = serde_json::from_slice(&read_small(&path, 16 * 1024)?)
            .context("invalid managed-live.json")?;
        ensure!(
            config.store.is_absolute()
                && !config
                    .store
                    .components()
                    .any(|c| matches!(c, Component::ParentDir)),
            "managed store must be an absolute directory without traversal"
        );
        ensure!(
            lower_hex(&config.public_key, 130) && config.public_key.starts_with("04"),
            "expected an uncompressed lower-hex P-256 public point"
        );
        manifest::segment(&config.realm)?;
        manifest::segment(&config.channel)?;
        reject_reparse(&config.store)?;
        ensure!(config.store.is_dir(), "expected managed store directory");
        config.store = config.store.canonicalize()?;
        Ok(Some(config))
    }

    fn pointer(&self) -> Result<Pointer> {
        let path = self.store.join("active.json");
        reject_reparse(&path)?;
        ensure!(
            fs::symlink_metadata(&path)?.is_file(),
            "expected a regular active.json"
        );
        // Unlike immutable objects the pointer is atomically replaceable, even
        // while a poll has its old handle open on Windows.
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};
            options.share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE);
        }
        let file = options.open(&path)?;
        verify_open_path(&file, &path)?;
        let mut raw = Vec::new();
        file.take(4097).read_to_end(&mut raw)?;
        ensure!(raw.len() <= 4096, "oversized active.json");
        let pointer: Pointer = serde_json::from_slice(&raw).context("invalid active.json")?;
        ensure!(
            (1..=MAX_SEQUENCE).contains(&pointer.sequence) && hash_string(&pointer.digest),
            "invalid managed sequence or digest"
        );
        Ok(pointer)
    }

    fn verify(&self, pointer: &Pointer) -> Result<Catalog> {
        let root = self
            .store
            .join("generations")
            .join(pointer.sequence.to_string());
        let manifests = root.join("manifests");
        let realm = manifests.join(&self.realm);
        let channel = realm.join(&self.channel);
        manifest::entries(&root, ["manifests", "objects"])?;
        manifest::entries(&manifests, [self.realm.as_str()])?;
        manifest::entries(&realm, [self.channel.as_str()])?;
        manifest::entries(&channel, ["current.json", "current.sig"])?;
        let bytes = read_small(&channel.join("current.json"), 256 * 1024)?;
        ensure!(
            hex::encode(Sha256::digest(&bytes)) == pointer.digest,
            "manifest digest mismatch"
        );
        let signature = String::from_utf8(read_small(&channel.join("current.sig"), 256)?)?;
        let signature = signature.trim_ascii();
        ensure!(
            lower_hex(signature, 128),
            "invalid P-256 P1363 signature encoding"
        );
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, hex::decode(&self.public_key)?)
            .verify(&bytes, &hex::decode(signature)?)
            .map_err(|_| anyhow::anyhow!("invalid managed manifest signature"))?;
        let mut catalog = manifest::index(&bytes, &root, self, pointer.sequence)?;
        catalog.manifests.insert(
            (self.realm.clone(), self.channel.clone()),
            ActiveManifest {
                bytes,
                signature: signature.to_owned(),
                etag: format!("\"{}\"", pointer.digest),
            },
        );
        // A newer publication or withdrawal may have arrived during hashing.
        ensure!(
            self.pointer()? == *pointer,
            "active.json changed during verification"
        );
        Ok(catalog)
    }

    fn update(&self, active: &Pointer) -> Result<Option<(Pointer, Catalog)>> {
        let next = self.pointer()?;
        if &next == active {
            return Ok(None);
        }
        ensure!(
            next.sequence > active.sequence,
            "managed sequence rollback or reuse"
        );
        let catalog = self
            .verify(&next)
            .with_context(|| format!("managed sequence {}", next.sequence))?;
        Ok(Some((next, catalog)))
    }

    async fn follow(self: Arc<Self>, mut active: Pointer, sender: watch::Sender<Catalogs>) {
        let mut last_error = None;
        loop {
            tokio::select! {
                _ = sender.closed() => break,
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
            let config = self.clone();
            let current = active.clone();
            let result = tokio::task::spawn_blocking(move || config.update(&current))
                .await
                .context("managed content verification worker")
                .and_then(|r| r);
            match result {
                Ok(Some((pointer, catalog))) => {
                    let previous = sender.borrow().current.clone();
                    sender.send_replace(Catalogs {
                        current: Arc::new(catalog),
                        previous: Some(previous),
                    });
                    active = pointer;
                    println!("managed content activated sequence {}", active.sequence);
                }
                Ok(None) => {}
                Err(error) => {
                    let message = format!("{error:#}");
                    if last_error.as_ref() != Some(&message) {
                        eprintln!("keeping managed sequence {}: {message}", active.sequence);
                        last_error = Some(message);
                    }
                    continue;
                }
            }
            last_error = None;
        }
    }
}
