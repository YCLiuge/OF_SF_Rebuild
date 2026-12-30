//! Unpublished images stay in a bounded, account-scoped cache. Only a successful
//! notice transaction makes bytes durable or reachable from the game listener.
use super::{
    actions, decode, load, Arc, Duration, Fault, Image, Instant, Mutex, PgPool, Principal, Row,
    Semaphore, Value, IMAGE_JOBS, MAX_IMAGE,
};
use serde_json::json;
use std::collections::VecDeque;
use tokio::sync::SemaphorePermit;

const LIFETIME: Duration = Duration::from_secs(15 * 60);
const MAX_PENDING: usize = 8; // Two full notices, at most 32 MiB.
static PENDING: Mutex<VecDeque<Pending>> = Mutex::const_new(VecDeque::new());
static PREVIEWS: Semaphore = Semaphore::const_new(8);

struct Pending {
    actor: String,
    revision: i64,
    at: Instant,
    image: Arc<Image>,
}
impl Pending {
    fn matches(&self, user: &Principal, digest: &str) -> bool {
        user.root
            && self.actor == user.name
            && self.revision == user.revision()
            && self.image.digest == digest
    }
}
pub(in crate::management) struct Preview {
    image: Arc<Image>,
    _slot: SemaphorePermit<'static>,
}
impl Preview {
    pub(in crate::management) fn bytes(&self) -> &[u8] {
        &self.image.data
    }
}

pub(super) fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

async fn process(
    job: impl FnOnce() -> Result<Image, Fault> + Send + 'static,
) -> Result<Arc<Image>, Fault> {
    let permit = IMAGE_JOBS
        .clone()
        .try_acquire_owned()
        .map_err(|_| Fault(429, "rate_limited"))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        job().map(Arc::new)
    })
    .await
    .map_err(|_| Fault(503, "storage_error"))?
}

pub(in crate::management) async fn stage(
    user: &Principal,
    data: Vec<u8>,
    mime: &'static str,
) -> Result<Value, Fault> {
    if !user.root {
        return Err(Fault(403, "forbidden"));
    }
    let image = process(move || decode(data, mime)).await?;
    let metadata = json!({"sha256":image.digest,"mime":"image/png","size":image.data.len(),
        "width":image.width,"height":image.height});
    let mut pending = PENDING.lock().await;
    pending.retain(|p| p.at.elapsed() < LIFETIME && !p.matches(user, &image.digest));
    while pending.len() >= MAX_PENDING {
        pending.pop_front();
    }
    pending.push_back(Pending {
        actor: user.name.clone(),
        revision: user.revision(),
        at: Instant::now(),
        image,
    });
    Ok(metadata)
}

async fn lookup(db: &PgPool, user: &Principal, digest: &str) -> Result<Arc<Image>, Fault> {
    if !valid_digest(digest) {
        return Err(Fault::bad());
    }
    if user.root {
        let mut pending = PENDING.lock().await;
        pending.retain(|p| p.at.elapsed() < LIFETIME);
        if let Some(hit) = pending.iter().find(|p| p.matches(user, digest)) {
            return Ok(hit.image.clone());
        }
    }
    let row = sqlx::query(
        "SELECT i.width,i.height,i.data FROM of_native_notice_images i
        JOIN of_native_notices n ON n.id=i.notice_id WHERE i.digest=$1 AND n.active
        AND octet_length(i.data) BETWEEN 1 AND $2 LIMIT 1",
    )
    .bind(digest)
    .bind(MAX_IMAGE as i32)
    .fetch_optional(db)
    .await?
    .ok_or(Fault(404, "not_found"))?;
    Ok(Arc::new(Image {
        width: row.get("width"),
        height: row.get("height"),
        data: row.get("data"),
        digest: digest.to_owned(),
    }))
}

pub(in crate::management) async fn preview(
    db: &PgPool,
    user: &Principal,
    digest: &str,
) -> Result<Preview, Fault> {
    if !user.can("maintenance.list") {
        return Err(Fault(403, "forbidden"));
    }
    let slot = PREVIEWS
        .try_acquire()
        .map_err(|_| Fault(429, "rate_limited"))?;
    Ok(Preview {
        image: lookup(db, user, digest).await?,
        _slot: slot,
    })
}

pub(super) async fn images(
    db: &PgPool,
    user: &Principal,
    value: &Value,
) -> Result<Option<Vec<Arc<Image>>>, Fault> {
    let Some(input) = value.get("images") else {
        return Ok(None);
    };
    let sources = input
        .as_array()
        .filter(|l| l.len() <= 4)
        .ok_or(Fault::bad())?;
    if !user.root && !sources.is_empty() {
        return Err(Fault(403, "forbidden"));
    }
    let mut result = Vec::with_capacity(sources.len());
    for source in sources {
        let image = if let Some(path) = source.as_str() {
            let path = path.to_owned();
            process(move || load(&path)).await?
        } else {
            actions::only(source, &["sha256"])?;
            lookup(db, user, source["sha256"].as_str().ok_or(Fault::bad())?).await?
        };
        result.push(image);
    }
    Ok(Some(result))
}

pub(super) async fn committed(user: &Principal, images: &[Arc<Image>]) {
    if !images.is_empty() {
        PENDING
            .lock()
            .await
            .retain(|p| !images.iter().any(|img| p.matches(user, &img.digest)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_upload_requires_one_complete_static_image_and_matching_mime() {
        let mut data = Vec::new();
        let mut encoder = png::Encoder::new(&mut data, 1, 1);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        {
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[42, 100, 77]).unwrap();
            writer.finish().unwrap();
        }
        let image = decode(data.clone(), "image/png").unwrap();
        assert_eq!(image.data, data);
        assert_eq!((image.width, image.height), (1, 1));
        assert!(valid_digest(&image.digest));
        assert!(!valid_digest(&"A".repeat(64)));
        assert!(!valid_digest(&format!("{}/", image.digest)));
        assert!(decode(data.clone(), "image/jpeg").is_err());
        assert!(decode([data.as_slice(), data.as_slice()].concat(), "image/png").is_err());
        data.pop();
        assert!(decode(data, "image/png").is_err());
        assert!(decode(vec![0; MAX_IMAGE + 1], "image/png").is_err());
    }
}
