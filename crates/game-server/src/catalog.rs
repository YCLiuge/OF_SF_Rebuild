//! The public extension catalog. Its manifest identifies the exact UTF-8 bytes returned to launchers.
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    env,
    ffi::OsString,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const LIMIT: usize = 64 * 1024;
const EMPTY: &[u8] = br#"{"contract_version":"0.1.0","items":[]}"#;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    contract_version: String,
    items: Vec<Item>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
enum Item {
    Guide {
        id: String,
        title: String,
        text: String,
    },
    Minigame {
        id: String,
        title: String,
        entry: String,
    },
}

fn identifier(value: &str) -> bool {
    (3..=96).contains(&value.len())
        && value.contains('.')
        && value.split('.').all(|s| {
            s.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                && s.bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        })
}

fn display(value: &str, max: usize, multiline: bool) -> bool {
    !value.trim().is_empty()
        && (multiline || value == value.trim())
        && value.chars().count() <= max
        && value
            .chars()
            .all(|c| !c.is_control() || (multiline && c == '\n'))
}

struct Pages {
    content: Arc<[u8]>,
    realm: Arc<[u8]>,
    count: usize,
    digest: String,
}
impl Pages {
    fn parse(raw: &[u8]) -> Result<Self> {
        ensure!(raw.len() <= LIMIT, "extension catalog exceeds 64 KiB");
        let raw = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw);
        let doc: Document = serde_json::from_slice(raw)?;
        ensure!(
            doc.contract_version == "0.1.0" && doc.items.len() <= 128,
            "invalid catalog version or size"
        );
        let mut seen = HashSet::new();
        for item in &doc.items {
            let (id, title) = match item {
                Item::Guide { id, title, text } => {
                    ensure!(display(text, 2048, true), "invalid guide text");
                    (id, title)
                }
                Item::Minigame { id, title, entry } => {
                    ensure!(identifier(entry), "invalid minigame entry");
                    (id, title)
                }
            };
            ensure!(
                identifier(id) && display(title, 80, false) && seen.insert(id),
                "invalid or duplicate catalog item"
            );
        }
        // The legacy manifest hashes compact JSON in the publisher's member order.
        // All scalar tokens in the validated grammar are strings. Normalize escapes
        // and whitespace without sorting member names or changing their order.
        let mut tail = raw;
        let mut content = Vec::with_capacity(raw.len());
        while let Some((&first, rest)) = tail.split_first() {
            if first == b'"' {
                let mut strings = serde_json::Deserializer::from_slice(tail).into_iter::<String>();
                let value = strings.next().context("missing catalog string")??;
                serde_json::to_writer(&mut content, &value)?;
                tail = &tail[strings.byte_offset()..];
            } else {
                if !first.is_ascii_whitespace() {
                    content.push(first);
                }
                tail = rest;
            }
        }
        let digest = format!("{:x}", Sha256::digest(&content));
        let realm = serde_json::to_vec(
            &json!({"contract_id":"ofsf.extensions.v1","contract_version":"0.1.0",
            "baseline":"ofsf.native","client_profile":"ofsf.pc.native.v1","content_manifest":digest,
            "ruleset_revision":null,"capabilities":["content.catalog.v1"]}),
        )?;
        Ok(Self {
            content: content.into(),
            realm: realm.into(),
            count: doc.items.len(),
            digest,
        })
    }
}

fn path() -> PathBuf {
    env::var_os("OFSF_CONTENT_CATALOG")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("of-contracts-content.json"))
}
fn read(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub struct Catalog {
    file: PathBuf,
    cache: Arc<Mutex<Option<CachedFile>>>,
    archived: Arc<Option<Pages>>,
}
const ARCHIVED_SCHEMA:&str="CREATE TABLE IF NOT EXISTS public.of_native_archived_catalog(singleton boolean PRIMARY KEY CHECK(singleton), body bytea NOT NULL CHECK(octet_length(body)<=65537))";
pub(crate) async fn restore(
    conn: &mut sqlx::PgConnection,
    encoded: &serde_json::Value,
) -> Result<()> {
    if encoded.is_null() {
        return Ok(());
    }
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded.as_str().context("invalid archived Mod catalog")?)?;
    ensure!(bytes.len() <= LIMIT + 1, "oversized archived Mod catalog");
    sqlx::query(ARCHIVED_SCHEMA).execute(&mut *conn).await?;
    sqlx::query(
        "INSERT INTO public.of_native_archived_catalog VALUES(true,$1) ON CONFLICT DO NOTHING",
    )
    .bind(&bytes)
    .execute(&mut *conn)
    .await?;
    let matches: bool =
        sqlx::query_scalar("SELECT body=$1 FROM public.of_native_archived_catalog WHERE singleton")
            .bind(bytes)
            .fetch_one(conn)
            .await?;
    ensure!(
        matches,
        "archived Mod catalog conflicts with the original import"
    );
    Ok(())
}
struct CachedFile {
    // Holding the original handle prevents its file ID being reused after replacement.
    _handle: fs::File,
    signature: [u64; 5],
    pages: Option<Pages>,
}
#[cfg(windows)]
fn signature(file: &fs::File) -> io::Result<[u64; 5]> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // The file owns this handle for the duration of the call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let pair = |hi: u32, lo: u32| (u64::from(hi) << 32) | u64::from(lo);
    Ok([
        info.dwVolumeSerialNumber.into(),
        pair(info.nFileIndexHigh, info.nFileIndexLow),
        pair(info.nFileSizeHigh, info.nFileSizeLow),
        pair(
            info.ftLastWriteTime.dwHighDateTime,
            info.ftLastWriteTime.dwLowDateTime,
        ),
        0,
    ])
}
#[cfg(unix)]
fn signature(file: &fs::File) -> io::Result<[u64; 5]> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata()?;
    Ok([
        m.dev(),
        m.ino(),
        m.len(),
        m.ctime() as u64,
        m.ctime_nsec() as u64,
    ])
}
impl Pages {
    fn page(&self, realm: bool) -> Arc<[u8]> {
        if realm {
            self.realm.clone()
        } else {
            self.content.clone()
        }
    }
}
impl Catalog {
    pub async fn open(db: &sqlx::PgPool) -> Result<Self> {
        sqlx::query(ARCHIVED_SCHEMA).execute(db).await?;
        let archived: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT body FROM public.of_native_archived_catalog WHERE singleton",
        )
        .fetch_optional(db)
        .await?;
        Ok(Self {
            file: path(),
            cache: Default::default(),
            archived: Arc::new(Pages::parse(archived.as_deref().unwrap_or(EMPTY)).ok()),
        })
    }
    pub async fn page(&self, realm: bool) -> Result<Arc<[u8]>> {
        let file = self.file.clone();
        let cache = self.cache.clone();
        let archived = self.archived.clone();
        tokio::task::spawn_blocking(move || {
            let mut current = cache.lock().expect("catalog cache");
            let handle = match fs::File::open(&file) {
                Ok(v) => v,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    *current = None;
                    return Ok(archived
                        .as_ref()
                        .as_ref()
                        .context("invalid archived Mod catalog")?
                        .page(realm));
                }
                Err(e) => return Err(e.into()),
            };
            let key = signature(&handle)?;
            if !current.as_ref().is_some_and(|entry| entry.signature == key) {
                let mut bytes = Vec::new();
                (&handle).take((LIMIT + 1) as u64).read_to_end(&mut bytes)?;
                *current = Some(CachedFile {
                    _handle: handle,
                    signature: key,
                    pages: Pages::parse(&bytes).ok(),
                });
            }
            Ok(current
                .as_ref()
                .and_then(|entry| entry.pages.as_ref())
                .context("invalid public catalog")?
                .page(realm))
        })
        .await?
    }
}

pub fn command(mut args: impl Iterator<Item = OsString>) -> Result<()> {
    let mode = args.next().context("content validate|publish SOURCE")?;
    if mode == "--help" {
        println!("content validate|publish SOURCE");
        return Ok(());
    }
    let source = PathBuf::from(args.next().context("missing catalog source")?);
    ensure!(args.next().is_none(), "unexpected catalog argument");
    let pages = Pages::parse(&read(&source)?)?;
    if mode == "publish" {
        let target = path();
        let dir = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(dir)?;
        let stage = dir.join(format!(".of-content-{:032x}.tmp", rand::random::<u128>()));
        let mut out = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&stage)?;
        let result = (|| -> io::Result<()> {
            out.write_all(&pages.content)?;
            out.sync_all()?;
            drop(out);
            fs::rename(&stage, &target)?;
            #[cfg(unix)]
            fs::File::open(dir)?.sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&stage);
        }
        result?;
    } else if mode != "validate" {
        bail!("expected content validate or publish")
    }
    println!(
        "{}",
        json!({"items":pages.count,"content_manifest":pages.digest})
    );
    Ok(())
}
