//! Operator view of verified generations. Disabled DLLs stay in their original
//! signed generation. The public manifest only ever lists enabled files.
use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::management::mod_publish) struct Toggle {
    pub module_id: String,
    pub sha256: String,
    pub enabled: bool,
}

#[derive(Serialize)]
pub(super) struct Inactive {
    sequence: u64,
    version: String,
    file: Object,
}

#[derive(Default)]
pub(super) struct Catalog {
    pub recent: Vec<Value>,
    pub inactive: Vec<Inactive>,
    pub truncated: bool,
}

fn addon(file: &Object) -> Option<&str> {
    file.module_id.as_deref().filter(|&id| id != "logic_main")
}

// There is one active publisher per process. Do not hold the mutex during
// directory traversal, signature checks or object I/O. The cache contains
// public metadata only. Restore always re-verifies its source on disk.
struct Cached {
    root: PathBuf,
    key: String,
    digest: String,
    made: Instant,
    catalog: Arc<Catalog>,
}
static CACHE: Mutex<Option<Cached>> = Mutex::new(None);

impl Store {
    pub(super) fn catalog(&self, active: &Manifest, digest: &str) -> Result<Arc<Catalog>> {
        if let Some(hit) = CACHE.lock().map_err(|_| unavailable())?.as_ref() {
            if hit.root == self.store
                && hit.key == self.public_key
                && hit.digest == digest
                && hit.made.elapsed() < Duration::from_secs(60)
            {
                return Ok(hit.catalog.clone());
            }
        }
        let mut list = Catalog::default();
        list.recent.push(summary(active, digest));
        let mut seen: BTreeSet<_> = active
            .objects
            .iter()
            .filter_map(addon)
            .map(str::to_ascii_lowercase)
            .collect();
        for n in self.versions(active.sequence)? {
            let Ok((old, hash)) = self.verify(&self.generation(n), n) else {
                continue;
            };
            if list.recent.len() < HISTORY {
                list.recent.push(summary(&old, &hash));
            }
            if !list.truncated {
                for file in old.objects {
                    let Some(id) = addon(&file) else { continue };
                    if !seen.insert(id.to_ascii_lowercase()) {
                        continue;
                    }
                    if list.inactive.len() == MAX_FILES {
                        list.truncated = true;
                        break;
                    }
                    list.inactive.push(Inactive {
                        sequence: n,
                        version: old.release_id.clone(),
                        file,
                    });
                }
            }
            if list.truncated && list.recent.len() == HISTORY {
                break;
            }
        }
        let catalog = Arc::new(list);
        *CACHE.lock().map_err(|_| unavailable())? = Some(Cached {
            root: self.store.clone(),
            key: self.public_key.clone(),
            digest: digest.into(),
            made: Instant::now(),
            catalog: catalog.clone(),
        });
        Ok(catalog)
    }

    // Only known optional modules are eligible. Reconstruct the full manifest
    // from the current revision, then use the same CAS and audit as a file upload.
    pub(in crate::management::mod_publish) fn toggle_files(
        &self,
        base: u64,
        changes: Vec<Toggle>,
    ) -> Result<Vec<Object>> {
        if changes.is_empty() || changes.len() > MAX_FILES {
            return Err(Fault::bad());
        }
        let (ptr, doc) = self.active()?;
        if base != ptr.sequence {
            return Err(Fault(409, "mod_sequence_changed"));
        }
        let catalog = self.catalog(&doc, &ptr.digest)?;
        let mut known = BTreeMap::new();
        for file in &doc.objects {
            if let Some(id) = addon(file) {
                known.insert(id, (true, file));
            }
        }
        for row in &catalog.inactive {
            if let Some(id) = addon(&row.file) {
                known.insert(id, (false, &row.file));
            }
        }
        let mut disable = BTreeSet::new();
        let mut enable = Vec::new();
        for change in changes {
            let Some((on, file)) = known.remove(change.module_id.as_str()) else {
                return Err(Fault(400, "mod_unknown_module"));
            };
            if on == change.enabled || file.sha256 != change.sha256 {
                return Err(Fault(409, "mod_sequence_changed"));
            }
            if change.enabled {
                enable.push(file.clone());
            } else {
                disable.insert(change.module_id);
            }
        }
        let mut files = doc.objects;
        files.retain(|file| !addon(file).is_some_and(|id| disable.contains(id)));
        files.extend(enable);
        validate(&files)?;
        Ok(files)
    }
}

pub(super) fn module_changes(before: &[Object], after: &[Object]) -> Value {
    let mut previous = BTreeMap::new();
    for file in before {
        if let Some(id) = addon(file) {
            previous.insert(id, file);
        }
    }
    let mut added = vec![];
    let mut updated = vec![];
    for file in after {
        let Some(id) = addon(file) else { continue };
        match previous.remove(id) {
            None => added.push(id),
            Some(old)
                if old.sha256 != file.sha256
                    || old.priority != file.priority
                    || old.path != file.path =>
            {
                updated.push(id)
            }
            _ => {}
        }
    }
    if added.is_empty() && updated.is_empty() && previous.is_empty() {
        return Value::Null;
    }
    json!({"enabled":added, "updated":updated, "disabled":previous.keys().collect::<Vec<_>>()})
}
