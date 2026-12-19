use super::{actions, calendar::DATA, configuration::revision, Fault};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, Cursor, Read, Write},
    sync::{LazyLock, RwLock},
};
use tokio::sync::{Mutex, Semaphore};

const MAX: usize = 12 * 1024 * 1024;
static ACTIVE: LazyLock<RwLock<String>> = LazyLock::new(|| RwLock::new("auto".into()));
static WRITER: Mutex<()> = Mutex::const_new(());
pub(crate) static TRANSFERS: Semaphore = Semaphore::const_new(2);
pub(super) async fn reload(db:&PgPool,actor:&str,v:&Value)->Result<Value,Fault>{
    static REFRESH: Mutex<()>=Mutex::const_new(());
    actions::only(v,&[])?;
    let _order=REFRESH.try_lock().map_err(|_|Fault(409,"state_busy"))?;
    let next=crate::feature_assets::prepare().await.map_err(|e|{eprintln!("Feature catalog reload: {e:#}");Fault(409,"invalid_feature_catalog")})?;
    let mut tx=db.begin().await?;
    actions::audit(&mut tx,actor,"resources.features.reload",None,"published",&next.revision).await?;
    tx.commit().await?;
    Ok(crate::feature_assets::publish(next))
}
fn known(key: &str) -> bool {
    DATA["deltas"].get(key).is_some()
}
pub(crate) fn selected() -> String {
    ACTIVE.read().unwrap().clone()
}
pub(crate) async fn load(db: &PgPool) -> Result<(), sqlx::Error> {
    let current: Option<String> =
        sqlx::query_scalar("SELECT release FROM of_native_resource_plan WHERE singleton")
            .fetch_optional(db)
            .await?;
    let baseline = DATA["patch"].as_str().unwrap();
    let ready: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_resource_deltas WHERE release=$1)")
            .bind(baseline)
            .fetch_one(db)
            .await?;
    let release = current.as_deref().unwrap_or("auto");
    *ACTIVE.write().unwrap() = if !ready {
        "auto"
    } else if release == "auto" {
        baseline
    } else {
        release
    }
    .into();
    Ok(())
}
pub(super) async fn read(db: &PgPool, op: &str, data: &Value) -> Result<Value, Fault> {
    actions::only(data, &[])?;
    if op == "resources.get" {
        let current: Option<String> =
            sqlx::query_scalar("SELECT release FROM of_native_resource_plan WHERE singleton")
                .fetch_optional(db)
                .await?;
        return Ok(json!({"release":current.as_deref().unwrap_or("auto")}));
    }
    let names: BTreeSet<String> =
        sqlx::query_scalar("SELECT release FROM of_native_resource_deltas")
            .fetch_all(db)
            .await?
            .into_iter()
            .collect();
    let baseline = names.contains(DATA["patch"].as_str().unwrap());
    Ok(
        json!({"feature_assets":crate::feature_assets::summary(),"versions":DATA["deltas"].as_object().unwrap().keys().map(|k|json!({"release":k,"available":baseline&&names.contains(k)})).collect::<Vec<_>>()}),
    )
}
fn verified(path: &str, key: &str) -> Result<Vec<u8>, Fault> {
    let file = File::open(path).map_err(|_| Fault::bad())?;
    let metadata = file.metadata().map_err(|_| Fault::bad())?;
    if !metadata.is_file() || metadata.len() > MAX as u64 {
        return Err(Fault::bad());
    }
    let mut raw = Vec::new();
    file.take((MAX + 1) as u64)
        .read_to_end(&mut raw)
        .map_err(|_| Fault::bad())?;
    if raw.len() > MAX {
        return Err(Fault::bad());
    }
    let expected = DATA["deltas"][key].as_object().ok_or(Fault::bad())?;
    let mut archive = zip::ZipArchive::new(Cursor::new(&raw)).map_err(|_| Fault::bad())?;
    if archive.len() != expected.len() {
        return Err(Fault::bad());
    }
    let mut remaining = MAX as u64;
    let mut seen = BTreeSet::new();
    for i in 0..archive.len() {
        let member = archive.by_index(i).map_err(|_| Fault::bad())?;
        let digest = expected
            .get(member.name())
            .and_then(Value::as_str)
            .ok_or(Fault::bad())?;
        if !seen.insert(member.name().to_owned())
            || member.encrypted()
            || !member.is_file()
            || member.size() > remaining
        {
            return Err(Fault::bad());
        }
        let size = member.size();
        let mut hash = Sha256::new();
        struct Hashing<'a>(&'a mut Sha256);
        impl Write for Hashing<'_> {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.0.update(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let actual = io::copy(&mut member.take(size + 1), &mut Hashing(&mut hash))
            .map_err(|_| Fault::bad())?;
        if actual != size || hex::encode(hash.finalize()) != digest {
            return Err(Fault(400, "resource_hash_mismatch"));
        }
        remaining -= size;
    }
    drop(archive);
    Ok(raw)
}
pub(super) async fn change(
    db: &PgPool,
    actor: &str,
    op: &str,
    data: &Value,
    expected: Option<&str>,
) -> Result<Value, Fault> {
    let _guard = WRITER.lock().await;
    let key = actions::text(data, "release", 64)?;
    let importing = op == "resources.import";
    let blob = if importing {
        actions::only(data, &["release", "file"])?;
        if !known(key) {
            return Err(Fault::bad());
        }
        let path = actions::text(data, "file", 32767)?.to_owned();
        if path.starts_with("\\\\") || path.starts_with("//") || path.contains("://") {
            return Err(Fault::bad());
        }
        let release = key.to_owned();
        Some(
            tokio::task::spawn_blocking(move || verified(&path, &release))
                .await
                .map_err(|_| Fault(503, "reader_failed"))??,
        )
    } else {
        actions::only(data, &["release"])?;
        None
    };
    let mut tx = db.begin().await?;
    let stored: Option<String> =
        sqlx::query_scalar("SELECT release FROM of_native_resource_plan WHERE singleton")
            .fetch_optional(&mut *tx)
            .await?;
    let baseline = DATA["patch"].as_str().unwrap();
    if let Some(blob) = blob {
        sqlx::query("INSERT INTO of_native_resource_deltas(release,archive) VALUES($1,$2) ON CONFLICT DO NOTHING").bind(key).bind(blob).execute(&mut *tx).await?;
    } else {
        if expected
            .is_some_and(|s| s != revision(&json!({"release":stored.as_deref().unwrap_or("auto")})))
        {
            return Err(Fault(412, "config_changed"));
        }
        if key != "auto" {
            if !known(key) {
                return Err(Fault::bad());
            }
            let ready:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_resource_deltas WHERE release=$1) AND EXISTS(SELECT FROM of_native_resource_deltas WHERE release=$2)").bind(key).bind(baseline).fetch_one(&mut *tx).await?;
            if !ready {
                return Err(Fault(409, "missing_original_delta"));
            }
        }
        sqlx::query("INSERT INTO of_native_resource_plan VALUES(true,$1) ON CONFLICT(singleton) DO UPDATE SET release=excluded.release").bind(key).execute(&mut *tx).await?;
    }
    let ready: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_resource_deltas WHERE release=$1)")
            .bind(baseline)
            .fetch_one(&mut *tx)
            .await?;
    let release = if importing {
        stored.as_deref().unwrap_or("auto")
    } else {
        key
    };
    actions::audit(&mut tx, actor, op, None, "ok", key).await?;
    tx.commit().await?;
    *ACTIVE.write().unwrap() = if !ready {
        "auto"
    } else if release == "auto" {
        baseline
    } else {
        release
    }
    .into();
    Ok(json!({"release":key}))
}
pub(crate) async fn delta(db: &PgPool, key: &str) -> Result<Option<Vec<u8>>, sqlx::Error> {
    if !known(key) {
        return Ok(None);
    }
    let row = sqlx::query("SELECT archive FROM of_native_resource_deltas WHERE release=$1")
        .bind(key)
        .fetch_optional(super::releases::media(db))
        .await?;
    Ok(row.map(|r| r.get("archive")))
}
