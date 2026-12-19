use super::{actions, Fault};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use std::{
    fs::File,
    io::{self, Cursor, Read},
    path::Path,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use tokio::{
    io::AsyncWriteExt,
    net::TcpStream,
    sync::{Mutex, Semaphore},
};

const MAX_IMAGE: usize = 4 * 1024 * 1024;
const MAX_DECODE: usize = 4096 * 4096 * 8;
const URL: &str = "/private/notice-images/";
const NATIVE_URL: &str = "/private-game/private/notice-images/";
static IMAGE_JOBS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(2)));
static IMAGE_RESPONSES: Semaphore = Semaphore::const_new(4);
static PUBLIC_FEED: Mutex<Option<(Instant, Value)>> = Mutex::const_new(None);

struct Image {
    width: i32,
    height: i32,
    digest: String,
    data: Vec<u8>,
}

pub(super) fn plain(
    value: &Value,
    name: &str,
    limit: usize,
    multiline: bool,
) -> Result<Option<String>, Fault> {
    let Some(v) = value.get(name) else {
        return Ok(None);
    };
    let text = v.as_str().ok_or(Fault::bad())?.replace("\r\n", "\n");
    let s = text.trim();
    if s.is_empty()
        || s.chars().count() > limit
        || s.chars()
            .any(|c| matches!(c, '<' | '>') || (c.is_control() && !(multiline && c == '\n')))
    {
        return Err(Fault::bad());
    }
    Ok(Some(s.to_owned()))
}
fn dims(w: u32, h: u32) -> Result<(), Fault> {
    if (1..=4096).contains(&w) && (1..=4096).contains(&h) {
        Ok(())
    } else {
        Err(Fault::bad())
    }
}
fn load(path: &str) -> Result<Image, Fault> {
    let path = Path::new(path);
    // Filesystem imports are restricted to a core administrator and local regular files.
    let spelling = path.as_os_str().to_string_lossy();
    if spelling.starts_with("\\\\") || spelling.starts_with("//") {
        return Err(Fault::bad());
    }
    if !path.metadata().map_err(|_| Fault::bad())?.is_file() {
        return Err(Fault::bad());
    }
    let mut data = Vec::new();
    File::open(path)
        .map_err(|_| Fault::bad())?
        .take(MAX_IMAGE as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|_| Fault::bad())?;
    if data.is_empty() || data.len() > MAX_IMAGE {
        return Err(Fault::bad());
    }
    let (width, height) = if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        let mut decoder = png::Decoder::new(Cursor::new(&data));
        decoder.set_limits(png::Limits { bytes: MAX_DECODE });
        let mut reader = decoder.read_info().map_err(|_| Fault::bad())?;
        let (w, h) = (reader.info().width, reader.info().height);
        dims(w, h)?;
        let mut px = vec![0; reader.output_buffer_size()];
        reader.next_frame(&mut px).map_err(|_| Fault::bad())?;
        reader.finish().map_err(|_| Fault::bad())?;
        (w, h)
    } else {
        let mut d = jpeg_decoder::Decoder::new(Cursor::new(&data));
        d.set_max_decoding_buffer_size(MAX_DECODE);
        d.read_info().map_err(|_| Fault::bad())?;
        let info = d.info().ok_or(Fault::bad())?;
        let (w, h) = (u32::from(info.width), u32::from(info.height));
        dims(w, h)?;
        let raw = d.decode().map_err(|_| Fault::bad())?;
        let (kind, pixels) = match info.pixel_format {
            jpeg_decoder::PixelFormat::RGB24 => (png::ColorType::Rgb, raw),
            jpeg_decoder::PixelFormat::L8 => (png::ColorType::Grayscale, raw),
            jpeg_decoder::PixelFormat::CMYK32 => {
                let mut rgb = Vec::with_capacity(raw.len() / 4 * 3);
                for p in raw.chunks_exact(4) {
                    for c in &p[..3] {
                        rgb.push((((255 - u16::from(*c)) * (255 - u16::from(p[3]))) / 255) as u8)
                    }
                }
                (png::ColorType::Rgb, rgb)
            }
            _ => return Err(Fault::bad()),
        };
        let scale = 1.0_f64.min(1770.0 / f64::from(w)).min(732.0 / f64::from(h));
        let (nw, nh) = (
            (f64::from(w) * scale).round().max(1.0) as u32,
            (f64::from(h) * scale).round().max(1.0) as u32,
        );
        let pixels = if (w, h) == (nw, nh) {
            pixels
        } else {
            let channels = if kind == png::ColorType::Grayscale {
                1
            } else {
                3
            };
            let mut out = Vec::with_capacity((nw * nh) as usize * channels);
            for y in 0..nh {
                for x in 0..nw {
                    let src = (((y * h / nh) * w + x * w / nw) as usize) * channels;
                    out.extend_from_slice(&pixels[src..src + channels]);
                }
            }
            out
        };
        let (w, h) = (nw, nh);
        let mut encoded = Vec::new();
        let mut enc = png::Encoder::new(&mut encoded, w, h);
        enc.set_color(kind);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header()
            .map_err(|_| Fault::bad())?
            .write_image_data(&pixels)
            .map_err(|_| Fault::bad())?;
        if encoded.len() > MAX_IMAGE {
            return Err(Fault::bad());
        }
        data = encoded;
        (w, h)
    };
    Ok(Image {
        width: width as i32,
        height: height as i32,
        digest: hex::encode(Sha256::digest(&data)),
        data,
    })
}
async fn images(v: &Value) -> Result<Option<Vec<Image>>, Fault> {
    let Some(list) = v.get("images") else {
        return Ok(None);
    };
    let list = list
        .as_array()
        .filter(|l| l.len() <= 4)
        .ok_or(Fault::bad())?;
    let paths = list
        .iter()
        .map(|p| {
            p.as_str()
                .filter(|s| !s.is_empty() && s.len() < 32768)
                .map(str::to_owned)
                .ok_or(Fault::bad())
        })
        .collect::<Result<Vec<_>, _>>()?;
    if paths.is_empty() {
        return Ok(Some(vec![]));
    }
    let permit = IMAGE_JOBS
        .clone()
        .try_acquire_owned()
        .map_err(|_| Fault(429, "rate_limited"))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        paths.iter().map(|p| load(p)).collect::<Result<Vec<_>, _>>()
    })
    .await
    .map_err(|_| Fault(503, "storage_error"))?
    .map(Some)
}

pub(super) async fn write(db: &PgPool, actor: &str, op: &str, v: &Value) -> Result<Value, Fault> {
    actions::only(
        v,
        match op {
            "notice.publish" => &["title", "body", "images"],
            "notice.edit" => &["id", "title", "body", "images"],
            "notice.withdraw" => &["id"],
            _ => return Err(Fault::unknown()),
        },
    )?;
    let title = plain(v, "title", 96, false)?;
    let body = plain(v, "body", 1600, true)?;
    let files = images(v).await?;
    let mut tx = db.begin().await?;
    let id: i64 = if op == "notice.publish" {
        let query="INSERT INTO of_native_notices(title,content,published) VALUES($1,$2,(extract(epoch FROM clock_timestamp())*1000)::bigint) RETURNING id";
        sqlx::query_scalar(query)
            .bind(title.ok_or(Fault::bad())?)
            .bind(body.ok_or(Fault::bad())?)
            .fetch_one(&mut *tx)
            .await?
    } else {
        let id = v["id"].as_i64().filter(|n| *n > 0).ok_or(Fault::bad())?;
        if op == "notice.edit" && title.is_none() && body.is_none() && files.is_none() {
            return Err(Fault::bad());
        }
        let query="UPDATE of_native_notices SET title=coalesce($2,title),content=coalesce($3,content),active=$4,
        published=greatest(published+1,(extract(epoch FROM clock_timestamp())*1000)::bigint) WHERE id=$1 AND active RETURNING id";
        sqlx::query_scalar(query)
            .bind(id)
            .bind(title)
            .bind(body)
            .bind(op == "notice.edit")
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Fault(404, "not_found"))?
    };
    if files.is_some() || op == "notice.withdraw" {
        sqlx::query("DELETE FROM of_native_notice_images WHERE notice_id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        for (pos, image) in files.unwrap_or_default().into_iter().enumerate() {
            sqlx::query("INSERT INTO of_native_notice_images(notice_id,position,digest,width,height,data) VALUES($1,$2,$3,$4,$5,$6)")
                .bind(id).bind(pos as i16).bind(image.digest).bind(image.width).bind(image.height).bind(image.data).execute(&mut *tx).await?;
        }
    }
    actions::audit(&mut tx, actor, op, None, "ok", &id.to_string()).await?;
    tx.commit().await?;
    *PUBLIC_FEED.lock().await = None;
    Ok(json!({"id":id}))
}

pub(super) async fn feed(db: &PgPool, before: i64, limit: i64) -> Result<Value, sqlx::Error> {
    let rows=sqlx::query("SELECT n.id,n.title,n.content,n.published,(SELECT json_agg(json_build_object(
        'sha256',i.digest,'mime','image/png','url','/private/notice-images/'||i.digest,'size',octet_length(i.data),'width',i.width,'height',i.height)
        ORDER BY position)::text FROM of_native_notice_images i WHERE i.notice_id=n.id) AS images
        FROM of_native_notices n WHERE n.active AND n.id<$1 ORDER BY n.id DESC LIMIT $2").bind(before).bind(limit).fetch_all(db).await?;
    let mut notices = Vec::with_capacity(rows.len());
    for row in rows {
        let mut n = json!({"id":row.get::<i64,_>("id"),"title":row.get::<String,_>("title"),"content":row.get::<String,_>("content"),"published":row.get::<i64,_>("published")});
        if let Some(images) = row.get::<Option<String>, _>("images") {
            n["images"] =
                serde_json::from_str(&images).map_err(|e| sqlx::Error::Decode(e.into()))?;
        }
        notices.push(n)
    }
    Ok(json!({"notices":notices,"release":super::releases::metadata(db).await?}))
}
pub(super) async fn invalidate() {
    *PUBLIC_FEED.lock().await = None;
}
pub(crate) async fn public_feed(db:&PgPool)->io::Result<Value>{
    let mut cache=PUBLIC_FEED.lock().await;
    if cache.as_ref().is_none_or(|(at,_)|at.elapsed()>Duration::from_secs(5)){
        *cache=Some((Instant::now(),feed(db,i64::MAX,12).await.map_err(io::Error::other)?));
    }
    Ok(cache.as_ref().unwrap().1.clone())
}
pub(crate) async fn public_http(
    db: &PgPool,
    stream: &mut TcpStream,
    method: &str,
    path: &str,
) -> io::Result<()> {
    let mut outbound = None;
    let (code, mime, body) = if path == "/private/maintenance" {
        (
            200,
            "application/json; charset=utf-8",
            serde_json::to_vec(&public_feed(db).await?)?,
        )
    } else {
        let digest = path
            .strip_prefix(URL)
            .or_else(|| path.strip_prefix(NATIVE_URL))
            .unwrap_or("");
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        {
            (404, "application/json", b"{}".to_vec())
        } else if let Ok(permit) = IMAGE_RESPONSES.try_acquire() {
            outbound = Some(permit);
            let row:Option<Vec<u8>>=sqlx::query_scalar("SELECT data FROM of_native_notice_images i JOIN of_native_notices n ON n.id=i.notice_id
                WHERE digest=$1 AND n.active LIMIT 1").bind(digest).fetch_optional(db).await.map_err(io::Error::other)?;
            if let Some(data) = row {
                (200, "image/png", data)
            } else {
                (404, "application/json", b"{}".to_vec())
            }
        } else {
            (429, "application/json", b"{}".to_vec())
        }
    };
    let reason = match code {
        200 => "OK",
        404 => "Not Found",
        _ => "Too Many Requests",
    };
    let head=format!("HTTP/1.1 {code} {reason}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\r\n",body.len());
    stream.write_all(head.as_bytes()).await?;
    if method != "HEAD" {
        stream.write_all(&body).await?
    }
    drop(outbound);
    Ok(())
}
