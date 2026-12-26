//! The launcher and its optional runtime pack have separate strict manifests.
use super::{hash_string, Artifact, Version, BLOCK};
use anyhow::{ensure, Result};
use ring::digest::{Context, SHA256};
use serde::Deserialize;
use std::{collections::HashMap, fs, io::Read, path::Path};

pub(super) const MAX_MANIFEST: u64 = 16 * 1024;
const MAX_BINARY: u64 = 32 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u32,
    channel: String,
    sequence: u64,
    block: u64,
    product: String,
    version: String,
    launcher: Binary,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Binary {
    sha256: String,
    size: u64,
    chunks: Vec<String>,
}

impl Binary {
    pub(super) fn valid(&self, max_size: u64) -> bool {
        (1..=max_size).contains(&self.size)
            && hash_string(&self.sha256)
            && self.chunks.len() as u64 == self.size.div_ceil(BLOCK)
            && self.chunks.iter().all(|h| hash_string(h))
    }
}

fn valid_version(version: &str) -> bool {
    let mut count = 0;
    for part in version.split('.') {
        if !part.bytes().all(|c| c.is_ascii_digit())
            || (part.len() > 1 && part.starts_with('0'))
            || part.parse::<u16>().is_err()
        {
            return false;
        }
        count += 1;
    }
    matches!(count, 3 | 4)
}

pub(super) fn index(
    store: &Path,
    payload: &[u8],
    scope: &str,
    old: Option<&Version>,
) -> Result<(u64, HashMap<String, Artifact>)> {
    let doc: Manifest = serde_json::from_slice(payload)?;
    ensure!(
        doc.schema == 1
            && doc.channel == scope
            && doc.block == BLOCK
            && doc.product == "OFLauncher-win-x64"
            && valid_version(&doc.version),
        "invalid Windows launcher manifest"
    );
    verified(store, doc.launcher, MAX_BINARY, doc.sequence, old)
}

pub(super) fn verified(
    store: &Path,
    binary: Binary,
    max_size: u64,
    sequence: u64,
    old: Option<&Version>,
) -> Result<(u64, HashMap<String, Artifact>)> {
    ensure!(
        sequence > old.map_or(0, |v| v.sequence) && sequence < (1 << 53),
        "stale Windows release sequence"
    );
    ensure!(binary.valid(max_size), "invalid Windows object");

    // Check both the resume map and full object once per candidate, never on an HTTP request.
    let path = store.join("objects").join(&binary.sha256);
    ensure!(
        fs::symlink_metadata(&path)?.is_file(),
        "invalid Windows file"
    );
    let file = Artifact::open(&path, Some(binary.size))?;
    let mut reader = &file.file;
    let mut whole = Context::new(&SHA256);
    let mut buffer = vec![0; super::super::CHUNK];
    let mut remaining = binary.size;
    for expected in binary.chunks {
        let mut part = Context::new(&SHA256);
        let mut left = remaining.min(BLOCK);
        remaining -= left;
        while left != 0 {
            let n = left.min(buffer.len() as u64) as usize;
            reader.read_exact(&mut buffer[..n])?;
            part.update(&buffer[..n]);
            whole.update(&buffer[..n]);
            left -= n as u64;
        }
        ensure!(
            hex::encode(part.finish()) == expected,
            "Windows object chunk mismatch"
        );
    }
    ensure!(
        hex::encode(whole.finish()) == binary.sha256,
        "Windows object hash mismatch"
    );
    Ok((sequence, HashMap::from([(binary.sha256, file)])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_limit_stays_at_32_mib() {
        for (size, valid) in [(32_u64 << 20, true), ((32_u64 << 20) + 1, false)] {
            let binary = Binary {
                sha256: "a".repeat(64),
                size,
                chunks: vec!["b".repeat(64); size.div_ceil(BLOCK) as usize],
            };
            assert_eq!(binary.valid(MAX_BINARY), valid);
        }
    }

    #[test]
    fn versions_match_the_windows_resource_format() {
        for version in ["0.7.20", "0.7.20.0", "0.0.0", "65535.65535.65535.65535"] {
            assert!(valid_version(version), "{version}");
        }
        for version in [
            "",
            "1",
            "1.2",
            ".0.1",
            "1..2",
            "1.2.3.",
            "1.2.3.4.5",
            "1.0.01",
            "1.2.+3",
            "1.2.-3",
            "1.2.3 ",
            "1.2.3-rc",
            "1.65536.0",
            "1.2.３",
        ] {
            assert!(!valid_version(version), "{version}");
        }
    }
}
