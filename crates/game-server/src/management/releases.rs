use super::{actions, notices, Fault};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use std::{io, path::Path, sync::OnceLock, time::Duration};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::Semaphore,
    time::timeout,
};

const PREFIX: &str = "/private/releases/";
const MAX: u64 = 4 * 1024 * 1024 * 1024;
const CHUNK: usize = 1024 * 1024;
static UPLOAD: Semaphore = Semaphore::const_new(1);
static DOWNLOADS: Semaphore = Semaphore::const_new(2);
static MEDIA_DB: OnceLock<PgPool> = OnceLock::new();
pub(super) fn media(db: &PgPool) -> &'static PgPool {
    MEDIA_DB.get_or_init(|| {
        db.options()
            .clone()
            .max_connections(2)
            .acquire_timeout(Duration::from_secs(3))
            .connect_lazy_with(
                db.connect_options()
                    .as_ref()
                    .clone()
                    .application_name("ofsf-media"),
            )
    })
}
fn desc(r: &sqlx::postgres::PgRow) -> Value {
    let digest: String = r.get("digest");
    json!({"filename":r.get::<String,_>("filename"),"sha256":digest,"url":format!("{PREFIX}{digest}"),"version":r.get::<String,_>("version"),
        "size":r.get::<i64,_>("size"),"notes":r.get::<String,_>("notes"),"published":r.get::<i64,_>("published")})
}
pub(super) async fn metadata(db: &PgPool) -> Result<Value, sqlx::Error> {
    Ok(
        sqlx::query("SELECT * FROM of_native_release WHERE singleton AND visible")
            .fetch_optional(db)
            .await?
            .as_ref()
            .map_or(Value::Null, desc),
    )
}
fn digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn filename(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    let Some(extension) = [".zip", ".7z", ".exe", ".tar.gz"]
        .into_iter()
        .find(|e| lower.ends_with(e))
    else {
        return false;
    };
    let name = &s[..s.len() - extension.len()];
    if name.is_empty()
        || name.chars().count() > 85
        || name.starts_with(['.', ' '])
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || "_. ()-".contains(c))
    {
        return false;
    }
    let base = lower.split('.').next().unwrap_or("");
    !matches!(base, "con" | "nul" | "prn" | "aux")
        && !(base.len() == 4
            && (base.starts_with("com") || base.starts_with("lpt"))
            && (b'1'..=b'9').contains(&base.as_bytes()[3]))
}
pub(super) async fn change(db: &PgPool, actor: &str, op: &str, v: &Value) -> Result<Value, Fault> {
    let permit = UPLOAD
        .try_acquire()
        .map_err(|_| Fault(409, "publication_busy"))?;
    if op == "release.withdraw" {
        actions::only(v, &["version"])?;
        // Older clients send {}. The Manager pins the version it displayed,
        // even when a newer publication reuses the same package digest.
        let expected = v
            .get("version")
            .map(|_| actions::text(v, "version", 24))
            .transpose()?;
        let mut tx = db.begin().await?;
        let result = sqlx::query(
            "UPDATE of_native_release SET visible=false
             WHERE singleton AND ($1::text IS NULL OR (visible AND version=$1))",
        )
        .bind(expected)
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() != 1 {
            if expected.is_some() {
                return Err(Fault(409, "revision_conflict"));
            }
            return Err(Fault(404, "not_found"));
        }
        actions::audit(&mut tx, actor, op, None, "withdrawn", "").await?;
        tx.commit().await?;
        notices::invalidate().await;
        return Ok(json!({"withdrawn":true}));
    }
    actions::only(v, &["file", "version", "sha256", "notes"])?;
    let path = actions::text(v, "file", 32767)?;
    if path.starts_with("\\\\") || path.starts_with("//") || path.contains("://") {
        return Err(Fault::bad());
    }
    let name = Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| filename(s))
        .ok_or(Fault::bad())?;
    let expected = actions::text(v, "sha256", 64)?;
    let version = actions::text(v, "version", 24)?;
    let parts: Vec<_> = version.split('.').collect();
    if !digest(expected)
        || !(3..=4).contains(&parts.len())
        || parts.iter().any(|p| {
            p.is_empty()
                || p.len() > 5
                || !p.bytes().all(|c| c.is_ascii_digit())
                || p.len() > 1 && p.starts_with('0')
        })
    {
        return Err(Fault::bad());
    }
    let notes = notices::plain(v, "notes", 1200, true)?.ok_or(Fault::bad())?;
    let meta = tokio::fs::metadata(path).await.map_err(|_| Fault::bad())?;
    if !meta.is_file() || !(1..=MAX).contains(&meta.len()) {
        return Err(Fault::bad());
    }
    let mut input = File::open(path).await.map_err(|_| Fault::bad())?;
    let size = meta.len();
    let mut left = size;
    let mut h = Sha256::new();
    let mut tx = db.begin().await?;
    let previous: Option<String> =
        sqlx::query_scalar("SELECT version FROM of_native_release WHERE singleton FOR UPDATE")
            .fetch_optional(&mut *tx)
            .await?;
    fn numeric_version(s: &str) -> [u32; 4] {
        let mut numbers = [0; 4];
        for (i, part) in s.split('.').take(4).enumerate() {
            numbers[i] = part.parse().unwrap_or(0)
        }
        numbers
    }
    if previous.is_some_and(|old| numeric_version(version) <= numeric_version(&old)) {
        return Err(Fault(409, "version_must_increase"));
    }
    let mut i = 0i32;
    let mut bytes = vec![0; CHUNK];
    while left != 0 {
        let n = left.min(CHUNK as u64) as usize;
        input
            .read_exact(&mut bytes[..n])
            .await
            .map_err(|_| Fault::bad())?;
        h.update(&bytes[..n]);
        sqlx::query("INSERT INTO of_native_release_chunks(digest,chunk,data) VALUES($1,$2,$3) ON CONFLICT DO NOTHING").bind(expected).bind(i).bind(&bytes[..n]).execute(&mut *tx).await?;
        left -= n as u64;
        i += 1;
    }
    if input
        .read(&mut bytes[..1])
        .await
        .map_err(|_| Fault::bad())?
        != 0
        || hex::encode(h.finalize()) != expected
    {
        return Err(Fault(400, "digest_mismatch"));
    }
    let r=sqlx::query("INSERT INTO of_native_release(singleton,digest,filename,version,notes,size,published,visible) VALUES(true,$1,$2,$3,$4,$5,
        floor(extract(epoch FROM clock_timestamp())*1000)::bigint,true) ON CONFLICT(singleton) DO UPDATE SET digest=excluded.digest,filename=excluded.filename,
        version=excluded.version,notes=excluded.notes,size=excluded.size,published=excluded.published,visible=true RETURNING *").bind(expected).bind(name).bind(version).bind(notes)
        .bind(size as i64).fetch_one(&mut *tx).await?;
    sqlx::query("DELETE FROM of_native_release_chunks WHERE digest<>$1")
        .bind(expected)
        .execute(&mut *tx)
        .await?;
    actions::audit(&mut tx, actor, op, None, "published", expected).await?;
    tx.commit().await?;
    notices::invalidate().await;
    drop(permit);
    Ok(desc(&r))
}
pub(crate) async fn download(
    db: &PgPool,
    sock: &mut TcpStream,
    method: &str,
    path: &str,
) -> io::Result<()> {
    async fn error(s: &mut TcpStream, code: &str) -> io::Result<()> {
        s.write_all(format!("HTTP/1.1 {code}\r\nContent-Length: 0\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n").as_bytes()).await
    }
    let Some(sha) = path.strip_prefix(PREFIX).filter(|s| digest(s)) else {
        return error(sock, "404 Not Found").await;
    };
    let Ok(_permit) = DOWNLOADS.try_acquire() else {
        return error(sock, "429 Too Many Requests").await;
    };
    let pool = media(db);
    let mut tx = pool.begin().await.map_err(io::Error::other)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(io::Error::other)?;
    let size: Option<i64> = sqlx::query_scalar(
        "SELECT size FROM of_native_release WHERE singleton AND visible AND digest=$1",
    )
    .bind(sha)
    .fetch_optional(&mut *tx)
    .await
    .map_err(io::Error::other)?;
    let Some(size) = size else {
        return error(sock, "404 Not Found").await;
    };
    sock.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {size}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n").as_bytes()).await?;
    if method == "GET" {
        let mut left = size as usize;
        let mut i = 0i32;
        while left != 0 {
            let bytes: Vec<u8> = sqlx::query_scalar(
                "SELECT data FROM of_native_release_chunks WHERE digest=$1 AND chunk=$2",
            )
            .bind(sha)
            .bind(i)
            .fetch_one(&mut *tx)
            .await
            .map_err(io::Error::other)?;
            if bytes.len() != left.min(CHUNK) {
                return Err(io::Error::other("incomplete release chunk"));
            }
            timeout(Duration::from_secs(12), sock.write_all(&bytes)).await??;
            left -= bytes.len();
            i += 1;
        }
    }
    tx.commit().await.map_err(io::Error::other)
}
