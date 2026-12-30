use super::{actions, identity::Principal, Fault};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use std::{
    fs::File,
    io::{self, Cursor, Read},
    path::{Component, Path},
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use tokio::{
    io::AsyncWriteExt,
    net::TcpStream,
    sync::{Mutex, Semaphore},
};

mod layout;
mod upload;
pub(super) use upload::{preview, stage, Preview};
pub(super) const MAX_IMAGE: usize = 4 * 1024 * 1024;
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
fn load(spelling: &str) -> Result<Image, Fault> {
    // This legacy root-only input denotes an existing local file, never a browser upload.
    let path = Path::new(spelling);
    if spelling.is_empty()
        || spelling.len() >= 32768
        || spelling.starts_with('\\')
        || spelling.starts_with("//")
        || spelling.contains("://")
        || spelling.chars().any(char::is_control)
        || path.components().count() > 64
        || path.components().any(|c| matches!(c, Component::ParentDir)
            || matches!(c, Component::Normal(s) if s.to_string_lossy().contains(':')))
    {
        return Err(Fault::bad());
    }
    let mime = match path.extension().and_then(|s| s.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        _ => return Err(Fault::bad()),
    };
    for item in path.ancestors().filter(|p| !p.as_os_str().is_empty()).collect::<Vec<_>>().into_iter().rev() {
        let meta = item.symlink_metadata().map_err(|_| Fault::bad())?;
        if meta.is_symlink() {
            return Err(Fault::bad());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err(Fault::bad());
            }
        }
    }
    let meta = path.metadata().map_err(|_| Fault::bad())?;
    if !meta.is_file() || meta.len() > MAX_IMAGE as u64 {
        return Err(Fault::bad());
    }
    let mut data = Vec::new();
    File::open(path)
        .map_err(|_| Fault::bad())?
        .take(MAX_IMAGE as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|_| Fault::bad())?;
    decode(data, mime)
}
// The PNG decoder stops at the first IEND and can read ahead. Check the chunk
// boundaries as well, since a valid PNG is stored byte-for-byte.
fn single_png(data: &[u8]) -> bool {
    let Some(mut chunks) = data.strip_prefix(b"\x89PNG\r\n\x1a\n") else {
        return false;
    };
    while chunks.len() >= 12 {
        if &chunks[4..8] == b"IEND" {
            return chunks == b"\0\0\0\0IEND\xaeB\x60\x82";
        }
        let size = u32::from_be_bytes(chunks[..4].try_into().unwrap()) as usize;
        if size > chunks.len() - 12 {
            return false;
        }
        chunks = &chunks[size + 12..];
    }
    false
}
fn decode(mut data: Vec<u8>, mime: &str) -> Result<Image, Fault> {
    if data.is_empty() || data.len() > MAX_IMAGE {
        return Err(Fault::bad());
    }
    let (width, height) = if mime == "image/png" && single_png(&data) {
        let mut decoder = png::Decoder::new(Cursor::new(&data));
        decoder.set_limits(png::Limits { bytes: MAX_DECODE });
        decoder.set_ignore_text_chunk(true);
        decoder.set_ignore_iccp_chunk(true);
        let mut reader = decoder.read_info().map_err(|_| Fault::bad())?;
        let (w, h) = (reader.info().width, reader.info().height);
        dims(w, h)?;
        if reader.info().animation_control.is_some() || reader.output_buffer_size() > MAX_DECODE {
            return Err(Fault::bad());
        }
        let mut px = vec![0; reader.output_buffer_size()];
        reader.next_frame(&mut px).map_err(|_| Fault::bad())?;
        reader.finish().map_err(|_| Fault::bad())?;
        (w, h)
    } else if mime == "image/jpeg"
        && data.starts_with(b"\xff\xd8\xff")
        && data.ends_with(b"\xff\xd9")
    {
        let mut source = Cursor::new(&data);
        let mut d = jpeg_decoder::Decoder::new(&mut source);
        d.set_max_decoding_buffer_size(MAX_DECODE);
        d.read_info().map_err(|_| Fault::bad())?;
        let info = d.info().ok_or(Fault::bad())?;
        let (w, h) = (u32::from(info.width), u32::from(info.height));
        dims(w, h)?;
        let raw = d.decode().map_err(|_| Fault::bad())?;
        if source.position() != data.len() as u64 {
            return Err(Fault::bad());
        }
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
    } else {
        return Err(Fault::bad());
    };
    Ok(Image {
        width: width as i32,
        height: height as i32,
        digest: hex::encode(Sha256::digest(&data)),
        data,
    })
}
pub(super) async fn write(db: &PgPool, user: &Principal, op: &str, v: &Value) -> Result<Value, Fault> {
    actions::only(
        v,
        match op {
            "notice.publish" => &["title", "body", "images", "blocks"],
            "notice.edit" => &["id", "title", "body", "images", "blocks"],
            "notice.withdraw" => &["id"],
            _ => return Err(Fault::unknown()),
        },
    )?;
    let title = plain(v, "title", 96, false)?;
    let body = plain(v, "body", 1600, true)?;
    let files = upload::images(db, user, v).await?;
    let layout = v.get("blocks");
    let mut tx = db.begin().await?;
    let (id, content): (i64, String) = if op == "notice.publish" {
        let query="INSERT INTO of_native_notices(title,content,published) VALUES($1,$2,(extract(epoch FROM clock_timestamp())*1000)::bigint) RETURNING id,content";
        sqlx::query_as(query)
            .bind(title.ok_or(Fault::bad())?)
            .bind(body.ok_or(Fault::bad())?)
            .fetch_one(&mut *tx)
            .await?
    } else {
        let id = v["id"].as_i64().filter(|n| *n > 0).ok_or(Fault::bad())?;
        if op == "notice.edit" && title.is_none() && body.is_none() && files.is_none() && layout.is_none() {
            return Err(Fault::bad());
        }
        let query="UPDATE of_native_notices SET title=coalesce($2,title),content=coalesce($3,content),active=$4,
        blocks=CASE WHEN $5 OR coalesce($3,content)<>content THEN NULL ELSE blocks END,
        published=greatest(published+1,(extract(epoch FROM clock_timestamp())*1000)::bigint) WHERE id=$1 AND active RETURNING id,content";
        sqlx::query_as(query)
            .bind(id)
            .bind(title)
            .bind(body)
            .bind(op == "notice.edit")
            .bind(files.is_some() || op == "notice.withdraw")
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Fault(404, "not_found"))?
    };
    // The row is now locked. A request without images refers to its existing
    // attachments, so validate against that exact set before committing any edit.
    if let Some(blocks) = layout {
        let count = match &files {
            Some(images) => images.len(),
            None if op == "notice.publish" => 0,
            None => sqlx::query_scalar::<_, i64>("SELECT count(*) FROM of_native_notice_images WHERE notice_id=$1")
                .bind(id).fetch_one(&mut *tx).await? as usize,
        };
        let blocks = layout::checked(blocks, &content, count)?;
        sqlx::query("UPDATE of_native_notices SET blocks=$2::text::jsonb WHERE id=$1")
            .bind(id).bind(blocks.to_string()).execute(&mut *tx).await?;
    }
    if files.is_some() || op == "notice.withdraw" {
        sqlx::query("DELETE FROM of_native_notice_images WHERE notice_id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        for (pos, image) in files.as_deref().unwrap_or_default().iter().enumerate() {
            sqlx::query("INSERT INTO of_native_notice_images(notice_id,position,digest,width,height,data) VALUES($1,$2,$3,$4,$5,$6)")
                .bind(id).bind(pos as i16).bind(&image.digest).bind(image.width).bind(image.height).bind(&image.data).execute(&mut *tx).await?;
        }
    }
    actions::audit(&mut tx, &user.name, op, None, "ok", &id.to_string()).await?;
    tx.commit().await?;
    upload::committed(user, files.as_deref().unwrap_or_default()).await;
    *PUBLIC_FEED.lock().await = None;
    Ok(json!({"id":id}))
}

pub(super) async fn feed(db: &PgPool, before: i64, limit: i64) -> Result<Value, sqlx::Error> {
    let rows=sqlx::query("SELECT n.id,n.title,n.content,n.published,n.blocks::text AS blocks,(SELECT json_agg(json_build_object(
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
        // Older binaries may have edited the body or attachments during a rollback.
        // Ignore stale layout metadata rather than masking any of the saved content.
        if let Some(raw) = row.get::<Option<String>, _>("blocks") {
            let body = n["content"].as_str().unwrap_or_default();
            let count = n["images"].as_array().map_or(0, Vec::len);
            if let Some(blocks) = serde_json::from_str(&raw).ok()
                .and_then(|v| layout::checked(&v, body, count).ok())
            {
                n["blocks"] = blocks;
            }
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
        if !upload::valid_digest(digest) {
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
