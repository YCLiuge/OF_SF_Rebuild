use super::{
    actions::{audit, only},
    Fault,
};
use crate::moderation::config::Settings;
use serde_json::Value;
use sqlx::PgPool;

static PUBLISH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(super) async fn get(db: &PgPool, v: &Value) -> Result<Value, Fault> {
    only(v, &[])?;
    let (revision, config) = Settings::read(db)
        .await
        .map_err(|_| Fault(503, "storage_error"))?;
    Ok(config.view(revision))
}
pub(super) async fn set(db: &PgPool, actor: &str, v: &Value) -> Result<Value, Fault> {
    only(v, &["revision", "rules", "chat"])?;
    let expected = v["revision"]
        .as_i64()
        .filter(|n| *n >= 0)
        .ok_or(Fault::bad())?;
    let mut input = v.clone();
    input
        .as_object_mut()
        .ok_or(Fault::bad())?
        .remove("revision");
    let config: Settings = serde_json::from_value(input).map_err(|_| Fault::bad())?;
    if !config.valid() {
        return Err(Fault::bad());
    }
    let serialized = serde_json::to_string(&config).map_err(|_| Fault::bad())?;
    let _order = PUBLISH.lock().await;
    let mut tx = db.begin().await?;
    sqlx::query(
        "INSERT INTO of_native_safety(singleton,settings) VALUES(true,$1::jsonb)
                 ON CONFLICT(singleton) DO NOTHING",
    )
    .bind(&serialized)
    .execute(&mut *tx)
    .await?;
    let revision: i64 = sqlx::query_scalar(
        "UPDATE of_native_safety SET settings=$1::jsonb,revision=revision+1
         WHERE singleton AND revision=$2 RETURNING revision",
    )
    .bind(&serialized)
    .bind(expected)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Fault(409, "revision_conflict"))?;
    audit(
        &mut tx,
        actor,
        "safety.set",
        None,
        "changed",
        &v.to_string(),
    )
    .await?;
    tx.commit().await?;
    config.publish(revision);
    Ok(config.view(revision))
}
