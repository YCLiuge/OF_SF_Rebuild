//! Match tools/publish_mod_content.py's signed wire format. Keep this stricter
//! schema separate from the historical static server's permissive reader.
use super::{Catalog, Config, MAX_SEQUENCE};
use crate::content::{hash_string, reject_reparse, relative, valid_segment};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Deserializer};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const MANAGED_ABI: &str = "overfield-melon-net6-1ff9d52-ofsf-v1";
const RESOURCES: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "ogg", "mp3", "wav", "json", "txt", "bundle", "bytes",
    "dat", "bin",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u32,
    realm: String,
    channel: String,
    sequence: u64,
    release_id: String,
    host_abi: String,
    issued_at: u64,
    expires_at: u64,
    objects: Vec<Object>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Object {
    sha256: String,
    size: u64,
    #[serde(rename = "type")]
    kind: String,
    path: String,
    #[serde(default, deserialize_with = "present")]
    module_id: Option<String>,
    #[serde(default, deserialize_with = "present")]
    priority: Option<i32>,
}

// Missing optional members are accepted, explicit nulls are not.
fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

pub(super) fn segment(name: &str) -> Result<()> {
    ensure!(
        name.len() <= 96 && valid_segment(name),
        "invalid manifest segment"
    );
    relative(name)?;
    Ok(())
}

pub(super) fn entries<'a>(dir: &Path, expected: impl IntoIterator<Item = &'a str>) -> Result<()> {
    reject_reparse(dir)?;
    let mut names: HashSet<_> = expected.into_iter().collect();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_str().context("non-UTF-8 generation path")?;
        ensure!(names.remove(name), "unexpected entry in {}", dir.display());
        let kind = entry.file_type()?;
        ensure!(kind.is_file() || kind.is_dir(), "invalid generation entry");
    }
    ensure!(
        names.is_empty(),
        "incomplete generation directory {}",
        dir.display()
    );
    Ok(())
}

fn resource(path: &str) -> bool {
    let Some((_, leaf)) = path.rsplit_once('/') else {
        return false;
    };
    let leaf = leaf.to_ascii_lowercase();
    path.starts_with("Resources/")
        && !matches!(
            leaf.as_str(),
            "config.json" | "appsettings.json" | "manifest.json"
        )
        && ![".exe.", ".dll.", ".bat.", ".cmd.", ".ps1.", ".com."]
            .iter()
            .any(|suffix| leaf.contains(suffix))
        && leaf
            .rsplit_once('.')
            .is_some_and(|(_, ext)| RESOURCES.contains(&ext))
}

fn managed(objects: &[Object]) -> Result<()> {
    let (mut host, mut chat, mut logic) = (false, false, false);
    for object in objects {
        match (object.kind.as_str(), object.path.as_str()) {
            ("host", "Mods/mod.dll") => host = true,
            ("data", "UserLibs/Chat.Client.dll") => chat = true,
            ("module", path) => {
                let name = path
                    .strip_prefix("ManagedModules/")
                    .context("invalid managed module path")?;
                segment(name)?;
                ensure!(
                    name.ends_with(".dll") && object.module_id.is_some() && object.size != 0,
                    "invalid managed module"
                );
                logic |= object.module_id.as_deref() == Some("logic_main");
            }
            ("media" | "data", path) if resource(path) => {}
            _ => anyhow::bail!("unsupported managed install path"),
        }
    }
    ensure!(host && chat && logic, "incomplete managed release");
    Ok(())
}

pub(super) fn index(bytes: &[u8], root: &Path, config: &Config, sequence: u64) -> Result<Catalog> {
    let manifest: Manifest = serde_json::from_slice(bytes)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    ensure!(
        manifest.schema == 1
            && manifest.sequence == sequence
            && manifest.realm == config.realm
            && manifest.channel == config.channel,
        "manifest does not match the active sequence, realm and channel"
    );
    segment(&manifest.release_id)?;
    segment(&manifest.host_abi)?;
    ensure!(
        (1..=now + 300).contains(&manifest.issued_at)
            && manifest.expires_at > manifest.issued_at
            && (now + 1..=MAX_SEQUENCE).contains(&manifest.expires_at),
        "invalid or expired manifest"
    );
    ensure!(
        (1..=512).contains(&manifest.objects.len()),
        "invalid number of objects"
    );
    let mut paths = HashSet::new();
    let mut modules = HashSet::new();
    let mut objects = HashMap::new();
    for object in &manifest.objects {
        ensure!(
            hash_string(&object.sha256)
                && object.size <= 512 * 1024 * 1024
                && matches!(object.kind.as_str(), "host" | "module" | "media" | "data"),
            "invalid managed object metadata"
        );
        ensure!(object.path.len() <= 250, "oversized install path");
        for part in object.path.split('/') {
            segment(part)?;
        }
        ensure!(
            paths.insert(object.path.to_ascii_lowercase()),
            "duplicate install path"
        );
        if let Some(id) = &object.module_id {
            segment(id)?;
            ensure!(
                object.kind == "module" && modules.insert(id.to_ascii_lowercase()),
                "invalid or duplicate module id"
            );
        } else {
            ensure!(
                object.priority.is_none(),
                "priority requires a named module"
            );
        }
        ensure!(
            objects
                .insert(object.sha256.as_str(), object.size)
                .is_none_or(|size| size == object.size),
            "conflicting signed object sizes"
        );
    }
    for path in &paths {
        for (slash, _) in path.match_indices('/') {
            ensure!(
                !paths.contains(&path[..slash]),
                "file and directory share install path"
            );
        }
    }
    if manifest.host_abi == MANAGED_ABI {
        managed(&manifest.objects)?;
    }
    ensure!(
        objects.values().sum::<u64>() <= 2 * 1024 * 1024 * 1024,
        "aggregate download limit exceeded"
    );
    entries(&root.join("objects"), objects.keys().copied())?;
    let mut catalog = Catalog::default();
    for (digest, size) in objects {
        catalog.index_object(root, digest, size)?;
    }
    Ok(catalog)
}
