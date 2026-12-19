//! Read only the historic SQLite database whose content is bound by the manifest.
use super::proof::{digest, Proof};
use crate::proto::ItemDetail;
use anyhow::{ensure, Context, Result};
use prost::Message;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};
pub(super) type Inventory = BTreeMap<u32, (u32, ItemDetail)>;

struct Temporary(PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn extract(path: &Path) -> Result<Temporary> {
    let mut zip = zip::ZipArchive::new(fs::File::open(path)?)?;
    let mut names = BTreeSet::new();
    for index in 0..zip.len() {
        let member = zip.by_index(index)?;
        ensure!(
            member.is_file()
                && member.enclosed_name().is_some()
                && !member.is_symlink()
                && names.insert(member.name().to_owned()),
            "invalid or duplicate backup member"
        );
    }
    let manifest: Value = serde_json::from_reader(zip.by_name("manifest.json")?)?;
    ensure!(
        manifest["format"] == "overfield-private-state/1",
        "unsupported realm backup"
    );
    let files = manifest["files"]
        .as_object()
        .context("missing backup file catalogue")?;
    ensure!(
        files.contains_key("identity.sqlite3")
            && files.contains_key("game.sqlite")
            && names.len() == files.len() + 1,
        "backup members differ from manifest"
    );
    let dirs = manifest["dirs"]
        .as_array()
        .context("missing backup directories")?
        .iter()
        .map(|v| v.as_str().context("invalid backup directory"))
        .collect::<Result<BTreeSet<_>>>()?;
    let mut paths = BTreeSet::new();
    for name in dirs.iter().copied().chain(files.keys().map(String::as_str)) {
        let safe = name.split('/').all(|part| {
            !part.is_empty()
                && !matches!(part, "." | "..")
                && !part.ends_with(['.', ' '])
                && !part.chars().any(|c| c < ' ' || "<>:\"|?*\\".contains(c))
        });
        ensure!(
            safe && paths.insert(name.to_lowercase())
                && name
                    .rsplit_once('/')
                    .is_none_or(|(parent, _)| dirs.contains(parent)),
            "invalid backup path"
        );
    }
    for (name, meta) in files {
        let lower = name.to_ascii_lowercase();
        ensure!(
            !["game.sqlite", "identity.sqlite3"].iter().any(|db| lower
                .strip_prefix(db)
                .is_some_and(|s| matches!(s, "-wal" | "-shm" | "-journal"))),
            "backup contains database sidecar"
        );
        let member = zip.by_name(&format!("data/{name}"))?;
        ensure!(
            meta["size"].as_u64() == Some(member.size())
                && meta["sha256"].as_str().is_some_and(|s| s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))),
            "invalid archived file metadata"
        );
    }
    let path = std::env::temp_dir().join(format!(
        "ofsf-fishing-{:032x}.sqlite",
        rand::random::<u128>()
    ));
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut dst = options.open(&path)?;
    let temp = Temporary(path);
    let mut source = zip.by_name("data/game.sqlite")?;
    let mut hash = Sha256::new();
    let mut size = 0u64;
    let mut buf = [0; 64 * 1024];
    loop {
        let n = source.read(&mut buf)?;
        if n == 0 {
            break;
        }
        ensure!(
            size + n as u64 <= source.size(),
            "archive exceeded its declared database size"
        );
        hash.update(&buf[..n]);
        dst.write_all(&buf[..n])?;
        size += n as u64;
    }
    ensure!(
        size == source.size() && files["game.sqlite"]["sha256"] == hex::encode(hash.finalize()),
        "invalid archived game database digest"
    );
    drop(dst);
    Ok(temp)
}

pub(super) fn load(
    path: &Path,
    player: i64,
    slot: &str,
    receipt: &str,
    proof: &Proof,
) -> Result<Inventory> {
    let temp = extract(path)?;
    let db = Connection::open_with_flags(&temp.0, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let (archived,counts):(String,String)=db.query_row("SELECT id,counts FROM private_import_receipt WHERE player=? AND slot=? AND state='applied' AND sealed=1",(player,slot),|r|Ok((r.get(0)?,r.get(1)?)))?;
    let counts: Value = serde_json::from_str(&counts)?;
    ensure!(
        archived == receipt
            && counts.get("探索员鱼竿").is_none()
            && counts["装备"].as_u64() == Some(proof.count as u64),
        "archived and current equipment receipts differ"
    );
    let mut stmt = db.prepare(
        "SELECT instance_id,item_detail_blob FROM items_s WHERE player_id=? ORDER BY instance_id",
    )?;
    let mut rows = stmt.query([player])?;
    let mut items = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let iid: u32 = row.get(0)?;
        let raw: Vec<u8> = row.get(1)?;
        items.insert(iid, ItemDetail::decode(raw.as_slice())?);
    }
    let [index, template, ..] = proof.rods[0];
    let id = |item: &ItemDetail| item.main_item.as_ref().map_or(0, |i| i.item_id);
    let mut start = None;
    for (&iid, item) in &items {
        if id(item) != template {
            continue;
        }
        let Some(first) = iid.checked_sub(index - 1) else {
            continue;
        };
        let Some(last) = first.checked_add(proof.count as u32 - 1) else {
            continue;
        };
        let ordered: Vec<_> = items.range(first..=last).map(|(_, i)| id(i)).collect();
        if ordered.len() == proof.count && digest(&ordered) == proof.digest {
            ensure!(
                start.replace(first).is_none(),
                "ambiguous historical imported equipment"
            );
        }
    }
    let start = start.context("historical inventory does not match complete imported equipment")?;
    Ok(proof
        .rods
        .iter()
        .map(|&[index, ..]| {
            let iid = start + (index - 1);
            (index, (iid, items.remove(&iid).unwrap()))
        })
        .collect())
}
