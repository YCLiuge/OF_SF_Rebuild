//! Immutable numbered generations. Installation paths never reach the filesystem.
use super::{manifest::*, uploads::Objects, Fault, Result};
use ring::{
    rand::SystemRandom,
    signature::{self, EcdsaKeyPair, KeyPair},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File, Metadata, OpenOptions},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

mod index;
pub(super) use index::Toggle;
const HISTORY: usize = 24;
#[cfg(test)]
#[path = "tests.rs"]
mod tests;

pub(super) fn unavailable() -> Fault {
    Fault(503, "mod_publishing_unavailable")
}

fn checked<T>(r: std::io::Result<T>) -> Result<T> {
    r.map_err(|_| unavailable())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn file_info(path: &Path) -> Result<Metadata> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(unavailable());
    }
    let mut current = PathBuf::new();
    for part in path.components() {
        current.push(part);
        if !matches!(part, Component::Normal(_)) {
            continue;
        }
        let info = checked(fs::symlink_metadata(&current))?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if info.file_attributes() & 0x400 != 0 {
                return Err(unavailable());
            }
        }
        if info.is_symlink() {
            return Err(unavailable());
        }
    }
    checked(fs::symlink_metadata(path))
}

fn bytes(path: &Path, max: usize) -> Result<Vec<u8>> {
    let info = file_info(path)?;
    if !info.is_file() || info.len() > max as u64 {
        return Err(unavailable());
    }
    let mut data = Vec::with_capacity(info.len() as usize);
    checked(
        checked(File::open(path))?
            .take(max as u64 + 1)
            .read_to_end(&mut data),
    )?;
    if data.len() != info.len() as usize {
        return Err(unavailable());
    }
    Ok(data)
}

fn write_new(path: &Path, data: &[u8]) -> Result<()> {
    let mut out = checked(File::create_new(path))?;
    checked(out.write_all(data))?;
    checked(out.sync_all())
}

fn sync_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    checked(checked(File::open(path))?.sync_all())?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn sha(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Store {
    store: PathBuf,
    private_key: PathBuf,
    realm: String,
    channel: String,
    public_key: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Pointer {
    sequence: u64,
    digest: String,
}

fn summary(doc: &Manifest, digest: &str) -> Value {
    json!({"sequence":doc.sequence,"release_id":doc.release_id,"issued_at":doc.issued_at,
           "digest":digest,"file_count":doc.objects.len()})
}

fn status(
    doc: &Manifest,
    digest: &str,
    active: u64,
    history: &index::Catalog,
    publisher: &str,
) -> Value {
    json!({"enabled":true,"realm":doc.realm,"channel":doc.channel,"sequence":active,
        "selected_sequence":doc.sequence,"release_id":doc.release_id,"issued_at":doc.issued_at,
        "expires_at":doc.expires_at,"digest":digest,"host_abi":doc.host_abi,
        "files":doc.objects,"history":history.recent,"limits":super::limits(),
        "publisher_sha256":publisher, "inactive_modules":history.inactive,
        "inactive_truncated":history.truncated, "set_modules":true})
}

impl Store {
    pub(super) fn configured() -> Result<Option<Self>> {
        let Some(path) = env::var_os("OFSF_MOD_CONTENT_CONFIG") else {
            return Ok(None);
        };
        let discovery = checked(env::current_dir())?.join(path);
        let path = discovery.with_file_name("mod-publishing.json");
        if !checked(path.try_exists())? {
            return Ok(None);
        }
        Self::load(&path, &discovery).map(Some)
    }

    fn load(path: &Path, discovery: &Path) -> Result<Self> {
        let config: Self =
            serde_json::from_slice(&bytes(path, 8192)?).map_err(|_| unavailable())?;
        let public: Value =
            serde_json::from_slice(&bytes(discovery, 8192)?).map_err(|_| unavailable())?;
        if !label(&config.realm)
            || !label(&config.channel)
            || public["realm"] != config.realm
            || public["channel"] != config.channel
            || !public["publicKey"]
                .as_str()
                .is_some_and(|p| p.eq_ignore_ascii_case(&config.public_key))
            || config.public_key.len() != 130
            || !config.public_key.starts_with("04")
            || hex::decode(&config.public_key).is_err()
            || !file_info(&config.generations())?.is_dir()
            || !file_info(&config.private_key)?.is_file()
            || checked(config.private_key.canonicalize())?
                .starts_with(checked(config.store.canonicalize())?)
        {
            return Err(unavailable());
        }
        Ok(config)
    }

    fn generations(&self) -> PathBuf {
        self.store.join("generations")
    }
    fn generation(&self, n: u64) -> PathBuf {
        self.generations().join(n.to_string())
    }
    fn documents(&self, dir: &Path) -> PathBuf {
        dir.join("manifests").join(&self.realm).join(&self.channel)
    }
    fn pointer(&self) -> Result<Pointer> {
        let pointer: Pointer =
            serde_json::from_slice(&bytes(&self.store.join("active.json"), 2048)?)
                .map_err(|_| unavailable())?;
        if !(1..=MAX_SEQUENCE).contains(&pointer.sequence) || !digest_text(&pointer.digest) {
            return Err(unavailable());
        }
        Ok(pointer)
    }

    fn verify(&self, root: &Path, n: u64) -> Result<(Manifest, String)> {
        let dir = self.documents(root);
        let raw = bytes(&dir.join("current.json"), MAX_MANIFEST)?;
        let signature_text = bytes(&dir.join("current.sig"), 256)?;
        let sig = hex::decode(
            std::str::from_utf8(&signature_text)
                .map_err(|_| unavailable())?
                .trim(),
        )
        .map_err(|_| unavailable())?;
        let key = hex::decode(&self.public_key).map_err(|_| unavailable())?;
        signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, &key)
            .verify(&raw, &sig)
            .map_err(|_| unavailable())?;
        let doc: Manifest = serde_json::from_slice(&raw).map_err(|_| unavailable())?;
        if doc.sequence != n
            || doc.realm != self.realm
            || doc.channel != self.channel
            || doc.schema != 1
            || doc.host_abi != ABI
            || !label(&doc.release_id)
            || doc.issued_at == 0
            || doc.issued_at > now() + 300
            || doc.expires_at <= doc.issued_at
            || doc.expires_at > MAX_SEQUENCE
            || validate(&doc.objects).is_err()
        {
            return Err(unavailable());
        }
        Ok((doc, sha(&raw)))
    }

    fn active(&self) -> Result<(Pointer, Manifest)> {
        let ptr = self.pointer()?;
        let (doc, digest) = self.verify(&self.generation(ptr.sequence), ptr.sequence)?;
        if digest != ptr.digest {
            return Err(unavailable());
        }
        Ok((ptr, doc))
    }

    fn versions(&self, current: u64) -> Result<Vec<u64>> {
        let mut versions = Vec::new();
        for item in checked(fs::read_dir(self.generations()))? {
            let name = checked(item)?.file_name();
            let Some(id) = name.to_str().and_then(|n| n.parse::<u64>().ok()) else {
                continue;
            };
            if (1..current).contains(&id) && name == id.to_string().as_str() {
                versions.push(id);
            }
        }
        versions.sort_unstable_by(|a, b| b.cmp(a));
        Ok(versions)
    }

    fn publisher_digest(&self) -> Result<String> {
        Ok(sha(
            &hex::decode(&self.public_key).map_err(|_| unavailable())?
        ))
    }

    pub(super) fn status(&self, sequence: Option<u64>) -> Result<Value> {
        let (ptr, doc) = self.active()?;
        // Do not report a ready publisher for a read-only content identity
        // or a stale key left over after rotating the discovery configuration.
        self.signing_key()?;
        let history = self.catalog(&doc, &ptr.digest)?;
        let publisher = self.publisher_digest()?;
        match sequence {
            None => Ok(status(
                &doc,
                &ptr.digest,
                ptr.sequence,
                &history,
                &publisher,
            )),
            Some(id) if id == ptr.sequence => Ok(status(
                &doc,
                &ptr.digest,
                ptr.sequence,
                &history,
                &publisher,
            )),
            Some(id) if (1..ptr.sequence).contains(&id) => {
                let (doc, digest) = self
                    .verify(&self.generation(id), id)
                    .map_err(|_| Fault(404, "mod_generation_missing"))?;
                Ok(status(&doc, &digest, ptr.sequence, &history, &publisher))
            }
            _ => Err(Fault(404, "mod_generation_missing")),
        }
    }

    fn signing_key(&self) -> Result<EcdsaKeyPair> {
        let rng = SystemRandom::new();
        let key = EcdsaKeyPair::from_pkcs8(
            &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            &bytes(&self.private_key, 4096)?,
            &rng,
        )
        .map_err(|_| unavailable())?;
        if !hex::encode(key.public_key().as_ref()).eq_ignore_ascii_case(&self.public_key) {
            return Err(unavailable());
        }
        Ok(key)
    }

    fn sign(&self, data: &[u8]) -> Result<String> {
        let key = self.signing_key()?;
        let signed = key
            .sign(&SystemRandom::new(), data)
            .map_err(|_| unavailable())?;
        Ok(hex::encode(signed.as_ref()))
    }

    fn lock(&self) -> Result<File> {
        let path = self.store.join("publish.lock");
        let handle = if checked(path.try_exists())? {
            if !file_info(&path)?.is_file() {
                return Err(unavailable());
            }
            checked(OpenOptions::new().read(true).write(true).open(path))?
        } else {
            checked(File::create_new(path))?
        };
        handle
            .try_lock()
            .map_err(|_| Fault(409, "mod_publish_busy"))?;
        Ok(handle)
    }

    fn copy_objects(
        &self,
        stage: &Path,
        current: &Manifest,
        files: &[Object],
        uploads: &Objects,
    ) -> Result<()> {
        let dest = stage.join("objects");
        checked(fs::create_dir(&dest))?;
        let mut missing = std::collections::HashMap::new();
        for item in files {
            missing.insert(item.sha256.as_str(), item.size);
        }
        for (hash, data) in uploads {
            if missing.remove(hash.as_str()) != Some(data.len()) || sha(data) != *hash {
                return Err(Fault(400, "mod_digest_mismatch"));
            }
            write_new(&dest.join(hash), data)?;
        }
        // Prior versions are a source only for content explicitly named in their
        // signed file tables. A caller cannot use this as a filesystem copy API.
        let mut reuse = |doc: &Manifest| -> Result<bool> {
            for item in &doc.objects {
                if let Some(size) = missing.remove(item.sha256.as_str()) {
                    let source = self
                        .generation(doc.sequence)
                        .join("objects")
                        .join(&item.sha256);
                    let data = bytes(&source, FILE_BYTES)?;
                    if size != item.size || data.len() != size || sha(&data) != item.sha256 {
                        return Err(Fault(400, "mod_digest_mismatch"));
                    }
                    write_new(&dest.join(&item.sha256), &data)?;
                }
            }
            Ok(missing.is_empty())
        };
        if !reuse(current)? {
            for id in self.versions(current.sequence)? {
                if let Ok((old, _)) = self.verify(&self.generation(id), id) {
                    if reuse(&old)? {
                        break;
                    }
                }
            }
        }
        if !missing.is_empty() {
            return Err(Fault(400, "mod_object_missing"));
        }
        sync_dir(&dest)
    }

    pub(super) fn prepare(
        self,
        base: u64,
        files: Vec<Object>,
        uploads: Objects,
    ) -> Result<Pending> {
        validate(&files)?;
        let lock = self.lock()?;
        let (ptr, current) = self.active()?;
        if base != ptr.sequence || base >= MAX_SEQUENCE {
            return Err(Fault(409, "mod_sequence_changed"));
        }
        let sequence = base + 1;
        let generation = self.generation(sequence);
        if checked(generation.try_exists())? {
            return Err(Fault(409, "mod_generation_exists"));
        }
        let suffix = hex::encode(rand::random::<[u8; 16]>());
        let stage = self.generations().join(format!(".staging-{suffix}"));
        checked(fs::create_dir(&stage))?;
        let mut pending = Pending {
            temporary: self.store.join(format!(".active-{suffix}.tmp")),
            stage: Some(stage.clone()),
            generation,
            previous: ptr,
            store: self,
            _lock: lock,
            result: Value::Null,
            changes: index::module_changes(&current.objects, &files),
        };
        let store = &pending.store;
        store.copy_objects(&stage, &current, &files, &uploads)?;
        let issued_at = now();
        let doc = Manifest {
            schema: 1,
            realm: store.realm.clone(),
            channel: store.channel.clone(),
            sequence,
            release_id: format!("managed-{sequence}"),
            host_abi: ABI.to_owned(),
            issued_at,
            expires_at: issued_at + 180 * 86400,
            objects: files,
        };
        let raw = serde_json::to_vec(&doc).map_err(|_| unavailable())?;
        if raw.len() > MAX_MANIFEST {
            return Err(Fault(413, "mod_limit_exceeded"));
        }
        let signature = store.sign(&raw)?;
        let dir = store.documents(&stage);
        checked(fs::create_dir_all(&dir))?;
        write_new(&dir.join("current.json"), &raw)?;
        write_new(&dir.join("current.sig"), signature.as_bytes())?;
        for path in dir.ancestors().take(4) {
            sync_dir(path)?;
        }
        let (doc, digest) = store.verify(&stage, sequence)?;
        let pointer = Pointer { sequence, digest };
        write_new(
            &pending.temporary,
            &serde_json::to_vec(&pointer).map_err(|_| unavailable())?,
        )?;
        let history = store.catalog(&doc, &pointer.digest)?;
        pending.result = status(
            &doc,
            &pointer.digest,
            sequence,
            &history,
            &store.publisher_digest()?,
        );
        Ok(pending)
    }
}

// Retain the cross-process file lock until authorization and durable audit have
// succeeded. Cancellation anywhere before commit removes only this private stage.
pub(super) struct Pending {
    store: Store,
    previous: Pointer,
    _lock: File,
    stage: Option<PathBuf>,
    generation: PathBuf,
    temporary: PathBuf,
    pub result: Value,
    pub changes: Value,
}

impl Pending {
    pub fn activate(mut self) -> Result<Value> {
        if self.store.pointer()? != self.previous || checked(self.generation.try_exists())? {
            return Err(Fault(409, "mod_sequence_changed"));
        }
        checked(fs::rename(self.stage.as_ref().unwrap(), &self.generation))?;
        self.stage = Some(self.generation.clone());
        sync_dir(&self.store.generations())?;
        checked(fs::rename(
            &self.temporary,
            self.store.store.join("active.json"),
        ))?;
        self.stage = None;
        let _ = sync_dir(&self.store.store);
        Ok(self.result.take())
    }
}
impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(path) = &self.stage {
            let _ = fs::remove_dir_all(path);
            let _ = fs::remove_file(&self.temporary);
        }
    }
}
