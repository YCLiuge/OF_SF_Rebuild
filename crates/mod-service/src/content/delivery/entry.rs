//! One opaque OFE1 value, with no service-held key, retained generation or request-derived filename.
use super::super::{lower_hex, reject_reparse, verify_open_path};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::Deserialize;
use std::{fs, io::Read, path::Path};

const LIMIT: usize = 4096;
const MAX_JSON: u64 = 8192;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    directory: String,
    entry: String,
}

fn parse(bytes: &[u8]) -> Option<Entry> {
    let value: Entry = serde_json::from_slice(bytes).ok()?;
    if !lower_hex(&value.directory, 32) || value.entry.len() > LIMIT {
        return None;
    }
    // Match the clients' framing only. Signature, realm, directory and generation
    // in the encrypted payload are authenticated independently by each client.
    let encoded = value.entry.strip_prefix("OFE1.")?;
    let raw = URL_SAFE_NO_PAD.decode(encoded).ok()?;
    (raw.len() > 12 + 16 + 256).then_some(value)
}

fn read(path: &Path) -> Option<Entry> {
    reject_reparse(path).ok()?;
    if !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE);
    }
    let file = options.open(path).ok()?;
    verify_open_path(&file, path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_JSON + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_JSON {
        return None;
    }
    parse(&bytes)
}

pub(super) async fn current(path: &Path, id: &str) -> Option<String> {
    if !lower_hex(id, 32) {
        return None;
    }
    // Read only for a well-formed request. Atomic replacement or removal takes
    // effect on the next lookup. Never log an invitation, its path, or parse errors.
    let path = path.to_owned();
    let value = tokio::task::spawn_blocking(move || read(&path))
        .await
        .ok()??;
    (value.directory == id).then_some(value.entry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_canonical_bounded_ascii_frames_and_exact_fields() {
        let id = "a".repeat(32);
        let value = format!("OFE1.{}", URL_SAFE_NO_PAD.encode([7; 3068]));
        assert_eq!(value.len(), LIMIT);
        let doc = json!({"directory":id, "entry":value});
        assert!(parse(doc.to_string().as_bytes()).is_some());
        for bad in [
            json!({"directory":id.to_uppercase(), "entry":value}),
            json!({"directory":id[..31], "entry":value}),
            json!({"directory":id, "entry":value, "extra":true}),
            json!({"directory":id, "entry":format!("{value}A")}),
            json!({"directory":id, "entry":format!("OFE1.{}", URL_SAFE_NO_PAD.encode([1;284]))}),
            json!({"directory":id, "entry":format!("OFE1.{}=", "A".repeat(400))}),
            json!({"directory":id, "entry":format!("OFE1.{}\n", "A".repeat(400))}),
            json!({"directory":id, "entry":format!("OFE1.{}字", "A".repeat(400))}),
            json!({"directory":id, "entry":format!("OFE2.{}", "A".repeat(400))}),
        ] {
            assert!(parse(bad.to_string().as_bytes()).is_none());
        }
    }
}
