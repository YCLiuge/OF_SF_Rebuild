//! Uploaded bytes are inert and private to a particular permission revision.
//! Never materialize an untrusted path. Abandoned buffers expire and have hard quotas.
use super::{manifest::*, Fault, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) type Scope = (String, i64);
pub(super) type Objects = HashMap<String, Arc<Vec<u8>>>;

struct Upload {
    total: usize,
    bytes: Arc<Vec<u8>>,
    updated: Instant,
}

#[derive(Default)]
pub(super) struct Uploads(HashMap<(Scope, String), Upload>);

impl Uploads {
    pub fn prune(&mut self) {
        self.0
            .retain(|_, u| u.updated.elapsed() < Duration::from_secs(3600));
    }

    pub fn append(
        &mut self,
        owner: Scope,
        hash: String,
        size: usize,
        offset: usize,
        data: &str,
    ) -> Result<Value> {
        if !digest_text(&hash) || !(1..=FILE_BYTES).contains(&size) || data.len() > 43692 {
            return Err(Fault::bad());
        }
        let chunk = STANDARD.decode(data).map_err(|_| Fault::bad())?;
        if chunk.is_empty() || chunk.len() > CHUNK || offset >= size || chunk.len() > size - offset
        {
            return Err(Fault::bad());
        }
        let conflict = || Fault(409, "mod_chunk_offset");
        let key = (owner, hash);
        self.prune();
        if !self.0.contains_key(&key) {
            if offset != 0 {
                return Err(conflict());
            }
            // Reserve the declared size, so a series of tiny first chunks cannot
            // later turn into an unbounded allocation.
            let (mut mine, mut total, mut slots) = (size, size, 0);
            for ((who, _), upload) in &self.0 {
                total += upload.total;
                if who == &key.0 {
                    mine += upload.total;
                    slots += 1;
                }
            }
            if slots >= MAX_FILES
                || self.0.len() >= MAX_FILES * 4
                || mine > TOTAL_BYTES
                || total > 2 * TOTAL_BYTES
            {
                return Err(Fault(413, "mod_upload_quota"));
            }
            self.0.insert(
                key.clone(),
                Upload {
                    total: size,
                    bytes: Arc::default(),
                    updated: Instant::now(),
                },
            );
        }
        let item = self.0.get_mut(&key).unwrap();
        let len = item.bytes.len();
        if item.total != size || offset > len {
            return Err(conflict());
        }
        if offset < len {
            if item.bytes.get(offset..offset + chunk.len()) != Some(chunk.as_slice()) {
                return Err(conflict());
            }
        } else {
            Arc::make_mut(&mut item.bytes).extend_from_slice(&chunk);
            if item.bytes.len() == size
                && hex::encode(Sha256::digest(item.bytes.as_slice())) != key.1
            {
                self.0.remove(&key);
                return Err(Fault(400, "mod_digest_mismatch"));
            }
        }
        item.updated = Instant::now();
        Ok(json!({"sha256":key.1,"offset":item.bytes.len(),"complete":item.bytes.len()==size}))
    }

    pub fn ready(&mut self, owner: &Scope, files: &[Object]) -> Objects {
        self.prune();
        files
            .iter()
            .filter_map(|file| {
                let entry = self.0.get(&(owner.clone(), file.sha256.clone()))?;
                (entry.total == file.size && entry.bytes.len() == file.size)
                    .then(|| (file.sha256.clone(), entry.bytes.clone()))
            })
            .collect()
    }

    pub fn release(&mut self, owner: &Scope, files: &[Object]) {
        for file in files {
            self.0.remove(&(owner.clone(), file.sha256.clone()));
        }
    }
}
