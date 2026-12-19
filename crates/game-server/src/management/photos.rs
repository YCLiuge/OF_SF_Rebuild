use super::{actions, Fault};
use serde_json::{json, Value};
use sqlx::{PgPool, Row};
use std::io;
use tokio::{io::AsyncWriteExt, net::TcpStream, sync::Semaphore};

pub(super) async fn list(db: &PgPool, v: &Value) -> Result<Value, Fault> {
    actions::only(v, &["limit", "before"])?;
    let limit = v
        .get("limit")
        .map_or(Some(30), Value::as_i64)
        .filter(|v| (1..=100).contains(v))
        .ok_or(Fault::bad())?;
    let before = v
        .get("before")
        .map_or(Some(i64::MAX), Value::as_i64)
        .filter(|v| *v > 0)
        .ok_or(Fault::bad())?;
    let records=sqlx::query("SELECT code,name,title,activity,posted FROM of_native_photos WHERE code<$1 ORDER BY code DESC LIMIT $2")
        .bind(before).bind(limit).fetch_all(db).await?;
    Ok(json!({"photos":records.into_iter().map(|r|{
        let code:i64=r.get("code");json!({"code":code,"code_text":code.to_string(),"author":r.get::<String,_>("name"),"title":r.get::<String,_>("title"),"activity":r.get::<i64,_>("activity"),"posted_ms":r.get::<i64,_>("posted")})
    }).collect::<Vec<_>>()}))
}
pub(super) async fn withdraw(db: &PgPool, actor: &str, v: &Value) -> Result<Value, Fault> {
    actions::only(v, &["code"])?;
    let code = v["code"].as_i64().filter(|i| *i > 0).ok_or(Fault::bad())?;
    let mut tx = db.begin().await?;
    let owner: i64 =
        sqlx::query_scalar("DELETE FROM of_native_photos WHERE code=$1 RETURNING owner")
            .bind(code)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Fault(404, "not_found"))?;
    actions::audit(
        &mut tx,
        actor,
        "photos.withdraw",
        Some(owner),
        "withdrawn",
        &code.to_string(),
    )
    .await?;
    tx.commit().await?;
    Ok(json!({"withdrawn":code}))
}
static MEDIA: Semaphore = Semaphore::const_new(4);
pub(crate) async fn serve(
    db: &PgPool,
    s: &mut TcpStream,
    method: &str,
    path: &str,
) -> io::Result<()> {
    let key = path
        .strip_prefix("/private/photos/")
        .or_else(|| path.strip_prefix("/private-game/photos/"))
        .unwrap_or("");
    let key = key.strip_prefix("thumb/").unwrap_or(key);
    let code = (!key.starts_with('0') && key.bytes().all(|b| b.is_ascii_digit()))
        .then(|| key.parse::<i64>().ok())
        .flatten();
    let Ok(_slot) = MEDIA.try_acquire() else {
        return s
            .write_all(
                b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await;
    };
    let data = if let Some(id) = code {
        sqlx::query_as::<_,(i32,Option<Vec<u8>>)>("SELECT octet_length(image),CASE WHEN $2 THEN image ELSE NULL END FROM of_native_photo_media WHERE code=$1")
            .bind(id).bind(method=="GET").fetch_optional(super::releases::media(db)).await.map_err(io::Error::other)?
    } else {
        None
    };
    if let Some((size, body)) = data {
        s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: image/webp\r\nContent-Length: {size}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n").as_bytes()).await?;
        if let Some(bytes) = body {
            s.write_all(&bytes).await?;
        }
        Ok(())
    } else {
        s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
    }
}
