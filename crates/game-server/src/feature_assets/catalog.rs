use super::unity;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Read,
    path::Path,
    sync::Arc,
};

const DEFAULT: &[u8] = include_bytes!("../../content/feature-assets.json");
#[derive(Deserialize, Serialize)]
struct Asset {
    name: String,
    size: u64,
    sha256: String,
    #[serde(default)]
    unity_crc: Option<u32>,
    #[serde(skip_deserializing)]
    url: String,
}
#[derive(Deserialize, Serialize)]
struct Pack {
    id: String,
    title: String,
    kind: String,
    version: u32,
    files: Vec<Asset>,
}
#[derive(Deserialize, Serialize)]
struct Index {
    version: u32,
    packs: Vec<Pack>,
}
#[derive(Clone)]
pub(super) struct Object {
    pub bytes: Arc<[u8]>,
    pub index: bool,
}
pub(crate) struct Repository {
    pub(super) objects: BTreeMap<String, Object>,
    pub(crate) revision: String,
    pub(super) summary: Value,
}

fn read(root: &Path, name: &str, max: u64) -> Result<Vec<u8>> {
    let source = root.join(name).canonicalize()?;
    ensure!(
        source.starts_with(root),
        "asset outside configured directory"
    );
    let f = File::open(source)?;
    let meta = f.metadata()?;
    ensure!(meta.is_file() && meta.len() <= max, "invalid file size");
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    f.take(max + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == meta.len(),
        "file changed during publication"
    );
    Ok(bytes)
}
fn label(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 80
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
impl Repository {
    pub(super) fn empty() -> Self {
        Self::make(
            Index {
                version: 1,
                packs: vec![],
            },
            BTreeMap::new(),
            false,
        )
        .expect("static empty index")
    }
    pub(super) fn load(root: &Path, require_external: bool) -> Result<Self> {
        let root = root.canonicalize()?;
        let source = root.join("catalog.json");
        let bytes = if require_external || source.try_exists()? {
            read(&root, "catalog.json", 256 << 10)?
        } else {
            DEFAULT.to_vec()
        };
        let mut index: Index = serde_json::from_slice(&bytes)?;
        ensure!(
            index.version == 1 && index.packs.len() <= 32,
            "unsupported feature catalog"
        );
        let mut objects = BTreeMap::new();
        let mut names = BTreeSet::new();
        let mut ids = BTreeSet::new();
        let mut total = 0u64;
        for pack in &mut index.packs {
            ensure!(
                label(&pack.id)
                    && ids.insert(pack.id.clone())
                    && pack.kind == "unityfs-sprites"
                    && pack.version > 0
                    && !pack.title.is_empty()
                    && pack.title.chars().count() <= 80
                    && !pack.title.chars().any(char::is_control)
                    && !pack.files.is_empty(),
                "invalid feature group"
            );
            for f in &mut pack.files {
                ensure!(
                    f.name.strip_suffix(".bundle").is_some_and(label)
                        && names.insert(f.name.clone())
                        && names.len() <= 128
                        && f.size > 0
                        && f.size <= 12 << 20,
                    "invalid asset record"
                );
                total += f.size;
                ensure!(total <= 128 << 20, "feature catalog exceeds runtime budget");
                let bytes = read(&root, &f.name, f.size).with_context(|| f.name.clone())?;
                ensure!(
                    bytes.len() as u64 == f.size && hex::encode(Sha256::digest(&bytes)) == f.sha256,
                    "artwork fingerprint differs"
                );
                let crc = unity::crc(&bytes).with_context(|| f.name.clone())?;
                ensure!(
                    f.unity_crc.is_none_or(|declared| declared == crc),
                    "Unity CRC differs"
                );
                f.unity_crc = Some(crc);
                f.url = format!("/private/releases/{}", f.sha256);
                objects.insert(
                    f.sha256.clone(),
                    Object {
                        bytes: Arc::from(bytes),
                        index: false,
                    },
                );
            }
        }
        Self::make(index, objects, true)
    }
    fn make(index: Index, mut objects: BTreeMap<String, Object>, published: bool) -> Result<Self> {
        let bytes = objects.values().map(|o| o.bytes.len()).sum::<usize>();
        let count = index.packs.iter().map(|p| p.files.len()).sum::<usize>();
        let content = serde_json::to_vec(&index)?;
        let revision = if published {
            hex::encode(Sha256::digest(&content))
        } else {
            String::new()
        };
        let summary = json!({"version":index.version,"available":published,"published":published,"revision":published.then_some(&revision),"bytes":bytes,"file_count":count,"packs":index.packs});
        if published {
            objects.insert(
                revision.clone(),
                Object {
                    bytes: Arc::from(content),
                    index: true,
                },
            );
        }
        Ok(Self {
            objects,
            revision,
            summary,
        })
    }
}
