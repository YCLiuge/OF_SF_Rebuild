use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    net::TcpStream,
    sync::watch,
    time::timeout,
};

mod capacity;
mod delivery;
mod live;
mod rate;
use rate::Rate;

const LEGACY_INDEX: &str = "legacy-index.json";
const MANIFEST_LIMIT: u64 = 2 * 1024 * 1024;
const INDEX_LIMIT: u64 = 4 * 1024 * 1024;
const CHUNK: usize = 64 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyIndex {
    schema: u32,
    files: BTreeMap<String, LegacyEntry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyEntry {
    sha256: String,
    size: u64,
}

#[derive(Deserialize)]
struct Manifest {
    schema: u32,
    realm: String,
    channel: String,
    sequence: u64,
    release_id: String,
    host_abi: String,
    issued_at: u64,
    expires_at: u64,
    objects: Vec<ManifestObject>,
}

#[derive(Deserialize)]
struct ManifestObject {
    sha256: String,
    size: u64,
    #[serde(rename = "type")]
    kind: String,
    path: String,
}

struct ActiveManifest {
    bytes: Vec<u8>,
    signature: String,
    etag: String,
}

struct Artifact {
    file: File,
    path: PathBuf,
    size: u64,
}

impl Artifact {
    fn open(path: &Path, size: Option<u64>) -> Result<Self> {
        reject_reparse(path)?;
        let canonical = path.canonicalize()?;
        ensure!(
            canonical == path,
            "indexed path changed before open: {}",
            path.display()
        );
        let path = canonical;
        let file = open_verified(&path)?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file(),
            "expected regular file {}",
            path.display()
        );
        let actual = metadata.len();
        ensure!(
            size.is_none_or(|expected| actual == expected),
            "content length changed: {}",
            path.display()
        );
        Ok(Self {
            file,
            path,
            size: actual,
        })
    }

    fn hash(&self) -> Result<String> {
        // Hash the pinned file itself. Downloads open their own independent cursor.
        let mut read = (&self.file).take(self.size.saturating_add(1));
        let mut digest = Sha256::new();
        let count = io::copy(&mut read, &mut digest)?;
        ensure!(
            count == self.size,
            "content changed while indexing {}",
            self.path.display()
        );
        Ok(hex::encode(digest.finalize()))
    }

    async fn read(&self) -> Result<tokio::fs::File> {
        let path = self.path.clone();
        let size = self.size;
        let stable = self.file.metadata()?;
        let file = tokio::task::spawn_blocking(move || {
            let file = open_verified(&path)?;
            let observed = file.metadata()?;
            ensure!(
                observed.is_file() && observed.len() == size,
                "content changed: {}",
                path.display()
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                ensure!(
                    (observed.dev(), observed.ino()) == (stable.dev(), stable.ino()),
                    "content replaced: {}",
                    path.display()
                );
            }
            #[cfg(not(unix))]
            ensure!(stable.len() == size, "content changed: {}", path.display());
            Ok::<_, anyhow::Error>(file)
        })
        .await??;
        Ok(tokio::fs::File::from_std(file))
    }
}

#[derive(Default)]
struct Catalog {
    manifests: BTreeMap<(String, String), ActiveManifest>,
    objects: HashMap<String, Artifact>,
}

impl Catalog {
    fn legacy(root: &Path) -> Result<HashMap<String, Artifact>> {
        let index: LegacyIndex =
            serde_json::from_slice(&read_small(&root.join(LEGACY_INDEX), INDEX_LIMIT)?)?;
        ensure!(
            index.schema == 1 && !index.files.is_empty(),
            "expected a schema 1 legacy file index"
        );
        let mut entries = HashMap::new();
        for (name, entry) in index.files {
            let key = legacy_key(&name)?;
            ensure!(hash_string(&entry.sha256), "invalid SHA-256 for {name}");
            ensure!(
                entry.size <= i32::MAX as u64,
                "legacy frame length exceeded for {name}"
            );
            let path = root.join("legacy").join(relative(&name)?);
            let artifact = Artifact::open(&path, Some(entry.size))
                .with_context(|| format!("legacy object {name}"))?;
            ensure!(
                artifact.hash()? == entry.sha256,
                "legacy object digest mismatch: {name}"
            );
            ensure!(
                entries.insert(key, artifact).is_none(),
                "duplicate legacy path: {name}"
            );
        }
        Ok(entries)
    }

    fn index_object(&mut self, root: &Path, hash: &str, size: u64) -> Result<()> {
        ensure!(hash_string(hash), "invalid object SHA-256");
        if let Some(previous) = self.objects.get(hash) {
            ensure!(previous.size == size, "conflicting object sizes");
            return Ok(());
        }
        let artifact = Artifact::open(&root.join("objects").join(hash), Some(size))?;
        ensure!(artifact.hash()? == hash, "object digest mismatch: {hash}");
        self.objects.insert(hash.to_owned(), artifact);
        Ok(())
    }

    fn read_manifests(&mut self, root: &Path) -> Result<()> {
        let base = root.join("manifests");
        reject_reparse(&base)?;
        for realm in fs::read_dir(base)? {
            let realm = realm?;
            ensure!(
                realm.file_type()?.is_dir(),
                "unexpected manifest entry {}",
                realm.path().display()
            );
            let realm_name = name(&realm)?;
            for channel in fs::read_dir(realm.path())? {
                let channel = channel?;
                ensure!(
                    channel.file_type()?.is_dir(),
                    "unexpected manifest entry {}",
                    channel.path().display()
                );
                let channel_name = name(&channel)?;
                let bytes = read_small(&channel.path().join("current.json"), MANIFEST_LIMIT)?;
                let signature =
                    String::from_utf8(read_small(&channel.path().join("current.sig"), 256)?)?
                        .trim()
                        .to_owned();
                ensure!(
                    lower_hex(&signature, 128),
                    "signature must be P-256 IEEE P1363 lower hex"
                );
                let manifest: Manifest = serde_json::from_slice(&bytes)?;
                ensure!(
                    manifest.schema == 1
                        && manifest.realm == realm_name
                        && manifest.channel == channel_name,
                    "manifest does not match its realm and channel"
                );
                ensure!(
                    (1..=(1 << 53) - 1).contains(&manifest.sequence)
                        && manifest.expires_at > manifest.issued_at
                        && valid_segment(&manifest.release_id)
                        && valid_segment(&manifest.host_abi)
                        && manifest.objects.len() <= 2048,
                    "invalid manifest metadata"
                );
                let mut paths = HashMap::new();
                for object in &manifest.objects {
                    ensure!(
                        hash_string(&object.sha256)
                            && matches!(object.kind.as_str(), "host" | "module" | "media" | "data"),
                        "invalid manifest object"
                    );
                    ensure!(
                        !object.path.contains('\\'),
                        "manifest paths require slash separators"
                    );
                    relative(&object.path)?;
                    ensure!(
                        paths
                            .insert(object.path.to_lowercase(), &object.sha256)
                            .is_none(),
                        "duplicate install path {}",
                        object.path
                    );
                    self.index_object(root, &object.sha256, object.size)?;
                }
                self.manifests.insert(
                    (realm_name.clone(), channel_name),
                    ActiveManifest {
                        etag: format!("\"{}\"", hex::encode(Sha256::digest(&bytes))),
                        bytes,
                        signature,
                    },
                );
            }
        }
        ensure!(!self.manifests.is_empty(), "no active manifests");
        Ok(())
    }
}

pub struct Server {
    legacy: HashMap<String, Artifact>,
    catalogs: watch::Receiver<live::Catalogs>,
    delivery: Option<delivery::Downloads>,
    deadline: Duration,
    rate: Rate,
}

impl Server {
    pub fn load(
        root: &Path,
        legacy: bool,
        http: bool,
        deadline: Duration,
        bandwidth: u64,
    ) -> Result<Self> {
        reject_reparse(root)?;
        let root = root.canonicalize()?;
        let legacy = if legacy {
            Catalog::legacy(&root)?
        } else {
            HashMap::new()
        };
        let catalogs = live::load(&root, http)?;
        let active = catalogs.borrow().current.clone();
        let delivery = if http {
            delivery::Downloads::load(&root)?
        } else {
            None
        };
        ensure!(
            !http || !active.manifests.is_empty() || delivery.is_some(),
            "HTTP content requires a Mod catalog or delivery.json"
        );
        println!(
            "mod content indexed {} legacy paths, {} active manifests, {} signed objects",
            legacy.len(),
            active.manifests.len(),
            active.objects.len()
        );
        Ok(Self {
            legacy,
            catalogs,
            delivery,
            deadline,
            rate: Rate::new(bandwidth),
        })
    }

    pub async fn legacy(&self, mut socket: TcpStream) -> Result<()> {
        let name = timeout(self.deadline, async {
            let size = socket.read_i32().await?;
            if !(1..=4096).contains(&size) {
                return Ok(None);
            }
            let mut path = vec![0; size as usize];
            socket.read_exact(&mut path).await?;
            Ok::<_, io::Error>(String::from_utf8(path).ok())
        })
        .await??;
        let Some(key) = name.as_deref().and_then(|name| legacy_key(name).ok()) else {
            return self
                .legacy_error(&mut socket, 2, "请求无效或文件不可读取")
                .await;
        };
        let Some(artifact) = self.legacy.get(&key) else {
            return self.legacy_error(&mut socket, 1, "").await;
        };
        let Ok(mut file) = artifact.read().await else {
            return self
                .legacy_error(&mut socket, 2, "请求无效或文件不可读取")
                .await;
        };
        let mut head = [0; 5];
        head[1..].copy_from_slice(&(artifact.size as i32).to_be_bytes());
        timeout(self.deadline, socket.write_all(&head)).await??;
        self.transfer(&mut socket, &mut file, artifact.size, &self.rate)
            .await
    }

    async fn legacy_error(&self, socket: &mut TcpStream, code: u8, message: &str) -> Result<()> {
        let mut bytes = vec![code];
        bytes.extend_from_slice(&(message.len() as i32).to_be_bytes());
        bytes.extend_from_slice(message.as_bytes());
        timeout(self.deadline, socket.write_all(&bytes)).await??;
        Ok(())
    }

    pub async fn http(&self, mut socket: TcpStream) -> Result<()> {
        let mut bytes = Vec::new();
        let read = timeout(self.deadline, read_headers(&mut socket, &mut bytes)).await?;
        if read.is_err() {
            return self.header(&mut socket, "400 Bad Request", &[], 0).await;
        }
        let Some(request) = Request::parse(&bytes) else {
            return self.header(&mut socket, "400 Bad Request", &[], 0).await;
        };
        if !matches!(request.method, "GET" | "HEAD") {
            return self
                .header(
                    &mut socket,
                    "405 Method Not Allowed",
                    &[("Allow", "GET, HEAD")],
                    0,
                )
                .await;
        }
        let parts: Vec<_> = request.path.split('/').collect();
        if let Some(channel) = &self.delivery {
            if let Some(result) = channel.serve(self, &mut socket, &request).await {
                return result;
            }
        }
        // Pin one consistent view without holding a watch lock during any I/O.
        let catalogs = self.catalogs.borrow().clone();
        match parts.as_slice() {
            // An absent/revoked invitation must not resolve to a same-named Mod channel.
            ["", "mod", "v1", "realms", "ofsf", "channels", channel, "current"]
                if channel.starts_with("entry-") =>
            {
                self.header(
                    &mut socket,
                    "404 Not Found",
                    &[("Cache-Control", "no-store")],
                    0,
                )
                .await
            }
            // Missing Windows releases must not fall through to same-named Mod manifests.
            ["", "mod", "v1", "realms", "ofsf", "channels", delivery::LAUNCHER | delivery::COMPONENTS, "current"] => {
                self.header(&mut socket, "404 Not Found", &[], 0).await
            }
            ["", "mod", "v1", "realms", realm, "channels", channel, "current"]
                if valid_segment(realm) && valid_segment(channel) =>
            {
                let Some(manifest) = catalogs
                    .current
                    .manifests
                    .get(&(realm.to_string(), channel.to_string()))
                else {
                    return self.header(&mut socket, "404 Not Found", &[], 0).await;
                };
                let fields = [
                    ("Content-Type", "application/json"),
                    ("ETag", manifest.etag.as_str()),
                    ("X-OF-Signature", manifest.signature.as_str()),
                    ("Cache-Control", "no-cache"),
                ];
                if request.not_modified(&manifest.etag) {
                    return self
                        .header(&mut socket, "304 Not Modified", &fields, 0)
                        .await;
                }
                self.header(&mut socket, "200 OK", &fields, manifest.bytes.len() as u64)
                    .await?;
                if request.method == "GET" {
                    for chunk in manifest.bytes.chunks(CHUNK) {
                        self.rate.throttle(chunk.len()).await;
                        timeout(self.deadline, socket.write_all(chunk)).await??;
                    }
                }
                Ok(())
            }
            ["", "mod", "v1", "objects", hash] if hash_string(hash) => {
                let Some(artifact) = catalogs.object(hash) else {
                    return self.header(&mut socket, "404 Not Found", &[], 0).await;
                };
                self.http_object(&mut socket, &request, artifact, hash, &self.rate)
                    .await
            }
            _ => self.header(&mut socket, "404 Not Found", &[], 0).await,
        }
    }

    async fn http_object(
        &self,
        socket: &mut TcpStream,
        request: &Request<'_>,
        artifact: &Artifact,
        hash: &str,
        rate: &Rate,
    ) -> Result<()> {
        let etag = format!("\"{hash}\"");
        let mut fields = vec![
            ("Content-Type", "application/octet-stream"),
            ("ETag", etag.as_str()),
            ("Cache-Control", "public, max-age=31536000, immutable"),
            ("Accept-Ranges", "bytes"),
        ];
        if request.not_modified(&etag) {
            return self.header(socket, "304 Not Modified", &fields, 0).await;
        }
        let mut offset = 0;
        let mut size = artifact.size;
        let mut status = "200 OK";
        let range_header;
        if let Some(range) = request
            .range
            .filter(|_| request.if_range.is_none_or(|value| value == etag))
        {
            if let Some((low, high)) = byte_range(range, size) {
                range_header = format!("bytes {low}-{high}/{size}");
                fields.push(("Content-Range", &range_header));
                offset = low;
                size = high - low + 1;
                status = "206 Partial Content";
            } else {
                range_header = format!("bytes */{size}");
                fields.push(("Content-Range", &range_header));
                return self
                    .header(socket, "416 Range Not Satisfiable", &fields, 0)
                    .await;
            }
        }
        if request.method == "HEAD" {
            return self.header(socket, status, &fields, size).await;
        }
        let Ok(mut file) = artifact.read().await else {
            return self.header(socket, "503 Service Unavailable", &[], 0).await;
        };
        file.seek(io::SeekFrom::Start(offset)).await?;
        self.header(socket, status, &fields, size).await?;
        self.transfer(socket, &mut file, size, rate).await
    }

    async fn header(
        &self,
        socket: &mut TcpStream,
        status: &str,
        fields: &[(&str, &str)],
        size: u64,
    ) -> Result<()> {
        let mut head = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
        if status != "304 Not Modified" {
            head.push_str(&format!("Content-Length: {size}\r\n"));
        }
        for (key, value) in fields {
            head.push_str(&format!("{key}: {value}\r\n"));
        }
        head.push_str("\r\n");
        timeout(self.deadline, socket.write_all(head.as_bytes())).await??;
        Ok(())
    }

    async fn transfer(
        &self,
        socket: &mut TcpStream,
        file: &mut tokio::fs::File,
        mut size: u64,
        rate: &Rate,
    ) -> Result<()> {
        let mut buffer = vec![0; CHUNK];
        while size > 0 {
            let take = size.min(CHUNK as u64) as usize;
            timeout(self.deadline, file.read_exact(&mut buffer[..take])).await??;
            rate.throttle(take).await;
            timeout(self.deadline, socket.write_all(&buffer[..take])).await??;
            rate.record(take);
            size -= take as u64;
        }
        Ok(())
    }
}

struct Request<'a> {
    method: &'a str,
    path: &'a str,
    range: Option<&'a str>,
    if_range: Option<&'a str>,
    if_none_match: Option<&'a str>,
}

impl<'a> Request<'a> {
    fn parse(bytes: &'a [u8]) -> Option<Self> {
        let mut lines = std::str::from_utf8(bytes).ok()?.split("\r\n");
        let mut parts = lines.next()?.split(' ');
        let method = parts.next()?;
        let path = parts.next()?;
        let version = parts.next()?;
        if parts.next().is_some()
            || !matches!(version, "HTTP/1.1" | "HTTP/1.0")
            || method.is_empty()
            || !path.bytes().all(|b| b.is_ascii_graphic())
        {
            return None;
        }
        let mut output = Self {
            method,
            path,
            range: None,
            if_range: None,
            if_none_match: None,
        };
        for line in lines.take_while(|line| !line.is_empty()) {
            let (key, value) = line.split_once(':')?;
            let value = value.trim();
            let field = match key.to_ascii_lowercase().as_str() {
                "range" => &mut output.range,
                "if-range" => &mut output.if_range,
                "if-none-match" => &mut output.if_none_match,
                "transfer-encoding" => return None,
                "content-length" if value != "0" => return None,
                _ => continue,
            };
            if field.replace(value).is_some() {
                return None;
            }
        }
        Some(output)
    }

    fn not_modified(&self, etag: &str) -> bool {
        self.if_none_match.is_some_and(|value| {
            value
                .split(',')
                .map(str::trim)
                .any(|tag| tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == etag)
        })
    }
}

async fn read_headers(socket: &mut TcpStream, bytes: &mut Vec<u8>) -> Result<()> {
    let mut buffer = [0; 1024];
    loop {
        let read = socket.read(&mut buffer).await?;
        ensure!(
            read > 0 && bytes.len() + read <= 16 * 1024,
            "invalid HTTP header"
        );
        let scan = bytes.len().saturating_sub(3);
        bytes.extend_from_slice(&buffer[..read]);
        if let Some(end) = bytes[scan..]
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
        {
            bytes.truncate(scan + end + 4);
            return Ok(());
        }
    }
}

fn byte_range(text: &str, size: u64) -> Option<(u64, u64)> {
    if size == 0 {
        return None;
    }
    let (start, end) = text.strip_prefix("bytes=")?.split_once('-')?;
    if start.is_empty() {
        let suffix: u64 = end.parse().ok()?;
        return (suffix > 0).then(|| (size.saturating_sub(suffix), size - 1));
    }
    let start: u64 = start.parse().ok()?;
    let end = if end.is_empty() {
        size - 1
    } else {
        end.parse::<u64>().ok()?.min(size - 1)
    };
    (start <= end).then_some((start, end))
}

fn legacy_key(path: &str) -> Result<String> {
    let normalized = path.replace('\\', "/");
    relative(&normalized)?;
    Ok(normalized.to_lowercase())
}

fn relative(path: &str) -> Result<PathBuf> {
    let mut out = PathBuf::new();
    for part in path.split('/') {
        let base = part
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        ensure!(
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.ends_with(['.', ' '])
                && !part
                    .chars()
                    .any(|ch| ch.is_control() || "\\:\"<>|?*".contains(ch))
                && !matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                && !matches!(
                    base.as_bytes(),
                    [b'C', b'O', b'M', b'1'..=b'9'] | [b'L', b'P', b'T', b'1'..=b'9']
                ),
            "invalid path component"
        );
        out.push(part);
    }
    Ok(out)
}

fn valid_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= 128
        && segment != "."
        && segment != ".."
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn name(entry: &fs::DirEntry) -> Result<String> {
    let name = entry
        .file_name()
        .into_string()
        .map_err(|_| anyhow::anyhow!("non-UTF-8 manifest path"))?;
    ensure!(valid_segment(&name), "invalid manifest segment");
    Ok(name)
}

fn hash_string(hash: &str) -> bool {
    lower_hex(hash, 64)
}

fn lower_hex(text: &str, len: usize) -> bool {
    text.len() == len
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn read_small(path: &Path, max: u64) -> Result<Vec<u8>> {
    let artifact =
        Artifact::open(path, None).with_context(|| format!("read {}", path.display()))?;
    ensure!(artifact.size <= max, "metadata exceeds size limit");
    let mut bytes = Vec::with_capacity(artifact.size as usize);
    (&artifact.file).take(max + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == artifact.size,
        "metadata changed during read"
    );
    Ok(bytes)
}

fn reject_reparse(path: &Path) -> Result<()> {
    for component in path.ancestors().filter(|item| !item.as_os_str().is_empty()) {
        let metadata = fs::symlink_metadata(component)?;
        ensure!(
            !metadata.file_type().is_symlink(),
            "symlink path: {}",
            component.display()
        );
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
            ensure!(
                metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
                "reparse point: {}",
                component.display()
            );
        }
    }
    Ok(())
}

fn open_verified(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_SEQUENTIAL_SCAN, FILE_SHARE_READ};
        options
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN);
    }
    let file = options.open(path)?;
    verify_open_path(&file, path)?;
    Ok(file)
}

#[cfg(windows)]
fn verify_open_path(file: &File, path: &Path) -> Result<()> {
    use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    let mut buffer = vec![0u16; 512];
    let mut len = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            0,
        )
    };
    if len as usize >= buffer.len() {
        buffer.resize(len as usize + 1, 0);
        len = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                0,
            )
        };
    }
    ensure!(
        len > 0 && (len as usize) < buffer.len(),
        "cannot resolve opened content"
    );
    let actual = PathBuf::from(std::ffi::OsString::from_wide(&buffer[..len as usize]));
    ensure!(actual == path, "opened file path changed");
    Ok(())
}

#[cfg(target_os = "linux")]
fn verify_open_path(file: &File, path: &Path) -> Result<()> {
    use std::os::fd::AsRawFd;
    let actual = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
    ensure!(actual == path, "opened file path changed");
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux")))]
fn verify_open_path(_file: &File, _path: &Path) -> Result<()> {
    anyhow::bail!("opened-path validation requires Windows or Linux");
}

pub fn index_legacy(root: &Path) -> Result<()> {
    reject_reparse(root)?;
    let root = root.canonicalize()?;
    let base = root.join("legacy");
    reject_reparse(&base)?;
    let mut dirs = vec![base.clone()];
    let mut index = LegacyIndex {
        schema: 1,
        files: BTreeMap::new(),
    };
    let mut keys = std::collections::HashSet::new();
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            reject_reparse(&path)?;
            if entry.file_type()?.is_dir() {
                dirs.push(path);
                continue;
            }
            let relative = path
                .strip_prefix(&base)?
                .to_str()
                .context("non-UTF-8 legacy path")?
                .replace('\\', "/");
            ensure!(
                keys.insert(legacy_key(&relative)?),
                "duplicate legacy path {relative}"
            );
            let artifact = Artifact::open(&path, None)?;
            ensure!(
                artifact.size <= i32::MAX as u64,
                "legacy frame length exceeded for {relative}"
            );
            index.files.insert(
                relative,
                LegacyEntry {
                    sha256: artifact.hash()?,
                    size: artifact.size,
                },
            );
        }
    }
    ensure!(
        !index.files.is_empty(),
        "legacy directory has no published files"
    );
    let bytes = serde_json::to_vec_pretty(&index)?;
    ensure!(
        bytes.len() as u64 <= INDEX_LIMIT,
        "legacy index exceeds size limit"
    );
    let output = root.join(LEGACY_INDEX);
    let mut handle = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&output)
        .with_context(|| format!("create {}", output.display()))?;
    use std::io::Write;
    handle.write_all(&bytes)?;
    handle.sync_all()?;
    println!(
        "indexed {} legacy paths in {}",
        index.files.len(),
        output.display()
    );
    Ok(())
}
