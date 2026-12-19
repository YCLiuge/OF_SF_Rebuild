//! Wire rules shared with the PC 0.7.14 installer and tools/publish_mod_content.py.
//! The install path is signed metadata only. It is never a server-side file name.
use super::{Fault, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

pub(super) const ABI: &str = "overfield-melon-net6-1ff9d52-ofsf-v1";
pub(super) const MAX_SEQUENCE: u64 = (1 << 53) - 1;
pub(super) const MAX_FILES: usize = 256;
pub(super) const FILE_BYTES: usize = 64 * 1024 * 1024;
pub(super) const TOTAL_BYTES: usize = 256 * 1024 * 1024;
pub(super) const CHUNK: usize = 32 * 1024;
pub(super) const MAX_MANIFEST: usize = 256 * 1024;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Object {
    pub path: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub sha256: String,
    pub size: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub module_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<i32>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    pub schema: u32,
    pub realm: String,
    pub channel: String,
    pub sequence: u64,
    pub release_id: String,
    pub host_abi: String,
    pub issued_at: u64,
    pub expires_at: u64,
    pub objects: Vec<Object>,
}

pub(super) fn digest_text(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
}

pub(super) fn label(name: &str) -> bool {
    if !(1..=96).contains(&name.len())
        || name.ends_with('.')
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
    {
        return false;
    }
    let stem = name.split('.').next().unwrap().to_ascii_uppercase();
    !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !(stem.len() == 4
            && matches!(&stem[..3], "COM" | "LPT")
            && stem.as_bytes()[3].is_ascii_digit())
}

fn resource(path: &str) -> bool {
    let leaf = path.rsplit('/').next().unwrap().to_ascii_lowercase();
    path.starts_with("Resources/")
        && !matches!(
            leaf.as_str(),
            "config.json" | "manifest.json" | "appsettings.json"
        )
        && ![".exe.", ".dll.", ".bat.", ".cmd.", ".ps1.", ".com."]
            .iter()
            .any(|part| leaf.contains(part))
        && [
            ".png", ".jpg", ".jpeg", ".gif", ".webp", ".ogg", ".mp3", ".wav", ".json", ".txt",
            ".bundle", ".bytes", ".dat", ".bin",
        ]
        .iter()
        .any(|ext| leaf.ends_with(ext))
}

// SDK IDs bind to a single self-contained DLL. Never infer a signed identity
// from an arbitrary DLL name or accept an SDK file as the mandatory logic.
fn matching_sdk_name(id: &str, path: &str) -> bool {
    let leaf = path.rsplit('/').next().unwrap_or_default();
    if id.eq_ignore_ascii_case("ofsf_sdk_pack") || leaf.eq_ignore_ascii_case("OfSdkPack.dll") {
        return id == "ofsf_sdk_pack" && leaf == "OfSdkPack.dll";
    }
    if !id.to_ascii_lowercase().starts_with("ofsdk_")
        && !leaf.to_ascii_lowercase().starts_with("ofsdk_")
    {
        return true;
    }
    let Some(name) = id.strip_prefix("ofsdk_") else {
        return false;
    };
    (2..=16).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        && leaf == format!("OfSdk_{name}.dll")
}

pub(super) fn validate(files: &[Object]) -> Result<()> {
    let invalid = || Fault(400, "mod_invalid_files");
    if !(3..=MAX_FILES).contains(&files.len()) {
        return Err(invalid());
    }
    let (mut host, mut logic, mut chat) = (false, false, false);
    let mut paths = HashSet::new();
    let mut modules = HashSet::new();
    let mut sizes = HashMap::new();
    let mut total = 0;
    for file in files {
        let path = &file.path;
        if path.len() > 250
            || !path.split('/').all(label)
            || !paths.insert(path.to_ascii_lowercase())
            || !digest_text(&file.sha256)
            || !(1..=FILE_BYTES).contains(&file.size)
            || sizes
                .insert(&file.sha256, file.size)
                .is_some_and(|s| s != file.size)
            || (file.kind != "module" && (file.module_id.is_some() || file.priority.is_some()))
        {
            return Err(invalid());
        }
        total += file.size;
        if total > TOTAL_BYTES {
            return Err(Fault(413, "mod_limit_exceeded"));
        }
        match (file.kind.as_str(), path.as_str()) {
            ("host", "Mods/mod.dll") => host = true,
            ("data", "UserLibs/Chat.Client.dll") => chat = true,
            ("module", _)
                if path
                    .strip_prefix("ManagedModules/")
                    .is_some_and(|name| label(name) && name.ends_with(".dll")) =>
            {
                let id = file
                    .module_id
                    .as_deref()
                    .filter(|id| label(id))
                    .ok_or_else(invalid)?;
                if !matching_sdk_name(id, path) || !modules.insert(id.to_ascii_lowercase()) {
                    return Err(invalid());
                }
                logic |= id == "logic_main";
            }
            ("media" | "data", _) if resource(path) => {}
            _ => return Err(invalid()),
        }
    }
    if !host
        || !logic
        || !chat
        || paths.iter().any(|path| {
            path.match_indices('/')
                .any(|(i, _)| paths.contains(&path[..i]))
        })
    {
        return Err(invalid());
    }
    Ok(())
}
