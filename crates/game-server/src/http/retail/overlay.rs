use super::mount::{Mount, Source, BASE, PATCH, PREFIX};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
};
mod calendar;
mod recipe;
mod stage;
use recipe::{Dates, Files, Recipe};

#[derive(Deserialize)]
struct Window {
    since: i64,
    until: i64,
    plan: Value,
    version: String,
}
#[derive(Deserialize)]
struct View {
    objects: BTreeMap<String, String>,
    windows: Vec<Window>,
    shared: BTreeSet<String>,
    recipe: Recipe,
    #[serde(skip)]
    live: Mutex<Live>,
    #[serde(skip)]
    published: RwLock<VecDeque<(String, Files)>>,
    #[serde(skip)]
    advertised: RwLock<Option<String>>,
}
#[derive(Default)]
struct Live {
    last: Option<(i64, Value, String)>,
    dates: Option<(bool, u32, Dates)>,
}
#[derive(Deserialize)]
struct Index {
    format: u32,
    build: String,
    patch: String,
    private_copy: bool,
    views: BTreeMap<String, View>,
}

struct Objects {
    root: PathBuf,
    cache: Mutex<VecDeque<(String, Arc<[u8]>)>>,
}
impl Objects {
    fn load(&self, digest: &str) -> Result<Source> {
        if let Some((_, bytes)) = self
            .cache
            .lock()
            .unwrap()
            .iter()
            .find(|(key, _)| key == digest)
        {
            return Ok(Source::Shared(bytes.clone()));
        }
        let path = self.root.join(digest).canonicalize()?;
        ensure!(
            path.starts_with(&self.root),
            "resource object escapes overlay directory"
        );
        let file = File::open(path)?;
        let length = file.metadata()?.len();
        ensure!(length <= 64 << 20, "resource object too large");
        let mut data = Vec::with_capacity(length as usize);
        file.take(length + 1).read_to_end(&mut data)?;
        ensure!(
            data.len() as u64 == length && hex::encode(Sha256::digest(&data)) == digest,
            "resource object checksum mismatch"
        );
        let bytes: Arc<[u8]> = data.into();
        let mut cache = self.cache.lock().unwrap();
        if !cache.iter().any(|(key, _)| key == digest) {
            while cache.iter().map(|v| v.1.len()).sum::<usize>() + bytes.len() > (64 << 20)
                || cache.len() >= 64
            {
                cache.pop_front();
            }
            cache.push_back((digest.to_owned(), bytes.clone()));
        }
        Ok(Source::Shared(bytes))
    }
}
fn digest(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn version(v: &str) -> bool {
    v.len() == 19
        && v.bytes().enumerate().all(|(i, b)| {
            if [4, 7, 10, 13, 16].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
}
fn allowed(leaf: &str) -> bool {
    leaf.strip_suffix(".bundle").is_some_and(|h| digest(h, 32))
        || leaf
            .strip_prefix(PREFIX)
            .and_then(|s| s.strip_prefix('_'))
            .and_then(|s| s.strip_suffix(".bytes").or_else(|| s.strip_suffix(".hash")))
            .is_some_and(version)
}
pub(super) struct Mirror {
    pub stock: Mount,
    projected: Option<(Index, Objects)>,
    stock_only: bool,
    discovery: RwLock<Option<Discovery>>,
    publisher: Arc<tokio::sync::Mutex<()>>,
}
struct Discovery {
    now: i64,
    release: String,
    policy: Arc<Value>,
    reply: (String, String),
}
impl Mirror {
    pub fn new(client: &Path, overlays: Option<PathBuf>, stock_only: bool) -> Result<Self> {
        let stock = Mount::new(client)?;
        ensure!(
            !stock_only || overlays.is_none(),
            "choose either the static mirror or the calendar provider"
        );
        let projected = if let Some(path) = overlays {
            let root = path.canonicalize()?;
            let index = root.join("index.json").canonicalize()?;
            ensure!(
                index.starts_with(&root) && fs::metadata(&index)?.len() <= 32 << 20,
                "invalid overlay index"
            );
            let idx: Index = serde_json::from_reader(File::open(index)?)?;
            ensure!(
                idx.format == 1
                    && idx.build == stock.build
                    && idx.patch == stock.patch
                    && idx.private_copy == client.join(".of-private-client.json").is_file(),
                "overlay belongs to a different installed client"
            );
            ensure!(idx.views.contains_key("auto"));
            for (release, view) in &idx.views {
                ensure!(
                    release == "auto"
                        || (stock.build == BASE
                            && [PATCH, "2026-11-25-10-44-03", "2026-11-25-19-54-41"]
                                .contains(&release.as_str())),
                    "invalid selected release"
                );
                ensure!(
                    view.objects
                        .iter()
                        .all(|(leaf, hash)| allowed(leaf) && digest(hash, 64)),
                    "invalid resource object identity"
                );
                ensure!(
                    view.shared
                        .iter()
                        .all(|v| v.strip_suffix(".bundle").is_some_and(|h| digest(h, 32))
                            && stock.has_bundle(v)),
                    "pinned release lacks a common bundle"
                );
                ensure!(
                    view.windows.iter().all(|w| w.since < w.until
                        && version(&w.version)
                        && w.plan.is_object()
                        && (view
                            .objects
                            .contains_key(&format!("{PREFIX}_{}.bytes", w.version))
                            || w.version == stock.patch)),
                    "invalid calendar interval"
                );
            }
            let dir = root.join("objects").canonicalize()?;
            ensure!(dir.starts_with(&root));
            Some((
                idx,
                Objects {
                    root: dir,
                    cache: Mutex::new(VecDeque::new()),
                },
            ))
        } else {
            None
        };
        Ok(Self {
            stock,
            projected,
            stock_only,
            discovery: RwLock::new(None),
            publisher: Arc::new(tokio::sync::Mutex::new(())),
        })
    }
    fn window(&self, release: &str, plan: &Value, now: i64) -> Result<String> {
        if self.stock_only && release == "auto" {
            return Ok(self.stock.patch.clone());
        }
        let (index, objects) = self
            .projected
            .as_ref()
            .context("calendar provider unavailable")?;
        let view = index.views.get(release).context("unprepared release")?;
        if let Some(hit) = view
            .windows
            .iter()
            .find(|w| w.since <= now && now < w.until && &w.plan == plan)
        {
            return Ok(hit.version.clone());
        }
        let mut state = view.live.lock().unwrap();
        if let Some((stamp, last, ver)) = &state.last {
            if *stamp == now && last == plan {
                return Ok(ver.clone());
            }
        }
        let permanent = plan["activity_mode"] == "permanent";
        let stage = u32::try_from(
            plan["plaza_stage"]
                .as_u64()
                .context("missing plaza stage")?,
        )?;
        let mut dates = calendar::dates(&view.recipe.meta, plan, now)?;
        // The edition's own Scene rows are resolved by prefab at publication.
        dates.retain(|(name, _), _| name != "Scene");
        let id = if state
            .dates
            .as_ref()
            .is_some_and(|(p, s, d)| *p == permanent && *s == stage && *d == dates)
        {
            view.published
                .read()
                .unwrap()
                .front()
                .context("missing active calendar")?
                .0
                .clone()
        } else {
            let (id, files) = view.recipe.publish(objects, &dates, permanent, stage)?;
            let mut published = view.published.write().unwrap();
            published.retain(|(k, _)| k != &id);
            published.push_front((id.clone(), files));
            published.truncate(2);
            state.dates = Some((permanent, stage, dates));
            id
        };
        state.last = Some((now, plan.clone(), id.clone()));
        Ok(id)
    }
    fn selection(&self) -> (i64, String, Arc<Value>) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let release = if self.stock.build == BASE && !self.stock_only {
            crate::management::resources::selected()
        } else {
            "auto".to_owned()
        };
        (now, release, crate::management::calendar::policy())
    }
    fn cached(&self, now: i64, release: &str, policy: &Arc<Value>) -> Option<(String, String)> {
        self.discovery
            .read()
            .unwrap()
            .as_ref()
            .filter(|v| v.now == now && v.release == release && Arc::ptr_eq(&v.policy, &policy))
            .map(|v| v.reply.clone())
    }
    pub async fn discover(self: &Arc<Self>) -> Result<(String, String)> {
        let (now, release, policy) = self.selection();
        if let Some(v) = self.cached(now, &release, &policy) {
            return Ok(v);
        }
        let publisher = self.publisher.clone().lock_owned().await;
        let (now, release, policy) = self.selection();
        if let Some(v) = self.cached(now, &release, &policy) {
            return Ok(v);
        }
        let this = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            // Keep ownership even if the requesting HTTP socket closes mid-generation.
            let _guard = publisher;
            this.publish_current()
        })
        .await?
    }
    fn publish_current(&self) -> Result<(String, String)> {
        let (now, release, policy) = self.selection();
        let (mut plan, stage) = crate::management::calendar::client_projection(true);
        // Old, precompiled windows do not include an edition-specific stage.
        plan["plaza_stage"] = Value::from(stage);
        let version = self.window(&release, &plan, now)?;
        if let Some(view) = self
            .projected
            .as_ref()
            .and_then(|(idx, _)| idx.views.get(&release))
        {
            *view.advertised.write().unwrap() = Some(version.clone());
        }
        let reply = (
            version,
            if release == "auto" {
                String::new()
            } else {
                format!("/pinned/{release}")
            },
        );
        *self.discovery.write().unwrap() = Some(Discovery {
            now,
            release,
            policy,
            reply: reply.clone(),
        });
        Ok(reply)
    }
    pub fn file(&self, route: &str) -> Result<Option<Source>> {
        let Some(path) = route.strip_prefix("/Resources/") else {
            return Ok(None);
        };
        let (release, path) = if let Some(path) = path.strip_prefix("pinned/") {
            let Some((release, path)) = path.split_once('/') else {
                return Ok(None);
            };
            if release == "auto"
                || !self
                    .projected
                    .as_ref()
                    .and_then(|(idx, _)| idx.views.get(release))
                    .is_some_and(|v| v.advertised.read().unwrap().is_some())
            {
                return Ok(None);
            }
            (release, path)
        } else {
            ("auto", path)
        };
        let Some((build, leaf)) = path.split_once('/') else {
            return Ok(None);
        };
        if build != self.stock.build || leaf.is_empty() || leaf.contains(['/', '\\']) {
            return Ok(None);
        }
        if leaf == format!("{PREFIX}.version") {
            let version = self
                .projected
                .as_ref()
                .and_then(|(idx, _)| idx.views.get(release))
                .and_then(|v| v.advertised.read().unwrap().clone())
                .unwrap_or_else(|| self.stock.patch.clone());
            return Ok(Some(Source::Memory(version.into_bytes())));
        }
        if let Some((idx, objects)) = &self.projected {
            let Some(view) = idx.views.get(release) else {
                return Ok(None);
            };
            if let Some(raw) = view
                .published
                .read()
                .unwrap()
                .iter()
                .find_map(|(_, files)| files.get(leaf).cloned())
            {
                return Ok(Some(Source::Shared(raw)));
            }
            if let Some(hash) = view.objects.get(leaf) {
                return objects.load(hash).map(Some);
            }
            if release != "auto"
                && !view.shared.contains(leaf)
                && leaf != format!("{PREFIX}_{build}.bytes")
                && leaf != format!("{PREFIX}_{build}.hash")
            {
                return Ok(None);
            }
        }
        self.stock.file(leaf)
    }
}
