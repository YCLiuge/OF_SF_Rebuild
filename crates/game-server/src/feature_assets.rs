//! Immutable artwork generations. File validation runs off the game executor.
mod catalog;
mod unity;
use anyhow::{Context, Result};
use catalog::Repository;
use serde_json::{json, Value};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, RwLock},
};
use tokio::{io::AsyncWriteExt, net::TcpStream, sync::Semaphore};

const PREFIX: &str = "/private/releases/";
const PLAN_LIMIT: usize = 16_384 + 512;
struct Publication {
    root: PathBuf,
    external: bool,
    versions: RwLock<Vec<Arc<Repository>>>,
}
static ITEMS: OnceLock<Publication> = OnceLock::new();
static TRANSFERS: Semaphore = Semaphore::const_new(16);

pub(crate) fn install(resources: &Path) -> Result<()> {
    let specified = std::env::var_os("OFSF_FEATURE_ASSETS");
    let adjacent = std::env::current_exe()?
        .parent()
        .context("executable directory")?
        .join("feature-assets");
    let external = specified.is_some();
    let root = specified.map(PathBuf::from).unwrap_or_else(|| {
        if adjacent.is_dir() {
            adjacent
        } else {
            resources.join("operator")
        }
    });
    let initial = Repository::load(&root, external).unwrap_or_else(|error| {
        eprintln!("Feature catalog unavailable: {error:#}");
        Repository::empty()
    });
    ITEMS
        .set(Publication {
            root,
            external,
            versions: RwLock::new(vec![Arc::new(initial)]),
        })
        .map_err(|_| anyhow::anyhow!("feature catalog already initialized"))
}

fn publication() -> &'static Publication {
    ITEMS.get().expect("feature catalog initialized")
}
pub(crate) async fn prepare() -> Result<Repository> {
    let p = publication();
    tokio::task::spawn_blocking(move || Repository::load(&p.root, p.external)).await?
}
pub(crate) fn publish(next: Repository) -> Value {
    let mut versions = publication().versions.write().unwrap();
    if versions[0].revision != next.revision {
        versions.insert(0, Arc::new(next));
        versions.truncate(2);
    }
    versions[0].summary.clone()
}
pub(crate) fn summary() -> Value {
    publication().versions.read().unwrap()[0].summary.clone()
}
pub(crate) fn plan(plan: &mut Value) -> Result<Vec<u8>, serde_json::Error> {
    // Older bridges validate the nested calendar as a closed schema.
    plan["poster_recruitment"] = Value::Bool(true);
    let repo = publication().versions.read().unwrap()[0].clone();
    if !repo.objects.is_empty() {
        plan["feature_assets"] =
            json!({"version":1,"revision":repo.revision,"url":format!("{PREFIX}{}",repo.revision)});
        let encoded = serde_json::to_vec(plan)?;
        if encoded.len() <= PLAN_LIMIT {
            return Ok(encoded);
        }
        plan.as_object_mut().unwrap().remove("feature_assets");
    }
    serde_json::to_vec(plan)
}

pub(crate) async fn download(
    stream: &mut TcpStream,
    method: &str,
    path: &str,
    condition: Option<&str>,
) -> io::Result<bool> {
    let Some(key) = path.strip_prefix(PREFIX) else {
        return Ok(false);
    };
    let object = publication()
        .versions
        .read()
        .unwrap()
        .iter()
        .find_map(|r| r.objects.get(key).cloned());
    let Some(object) = object else {
        return Ok(false);
    };
    let bytes = &object.bytes;
    let etag = format!("\"{key}\"");
    let cache=format!("ETag: {etag}\r\nCache-Control: public, max-age=31536000, immutable\r\nConnection: close\r\n");
    if condition.is_some_and(|c| {
        c.split(',')
            .map(str::trim)
            .any(|v| v == "*" || v.strip_prefix("W/").unwrap_or(v) == etag)
    }) {
        stream
            .write_all(format!("HTTP/1.1 304 Not Modified\r\n{cache}\r\n").as_bytes())
            .await?;
        return Ok(true);
    }
    let mime = if object.index {
        "application/json; charset=utf-8"
    } else {
        "application/octet-stream"
    };
    let header = format!(
        "HTTP/1.1 200 OK\r\n{cache}Content-Type: {mime}\r\nContent-Length: {}\r\n\r\n",
        bytes.len()
    );
    if method == "HEAD" || object.index {
        stream.write_all(header.as_bytes()).await?;
        if method != "HEAD" {
            stream.write_all(bytes).await?;
        }
        return Ok(true);
    }
    let Ok(_permit) = TRANSFERS.try_acquire() else {
        stream.write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
        return Ok(true);
    };
    stream.write_all(header.as_bytes()).await?;
    socket2::SockRef::from(&*stream).set_send_buffer_size(128 * 1024)?;
    for chunk in bytes.chunks(64 * 1024) {
        stream.write_all(chunk).await?;
    }
    Ok(true)
}
