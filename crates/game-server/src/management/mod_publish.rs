//! Authorized publication of immutable, signed managed Mod generations.
mod manifest;
mod store;
mod uploads;

use super::{
    actions,
    identity::{Authority, Principal},
    Fault,
};
use manifest::*;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::sync::{LazyLock, Mutex};
use store::unavailable;
use uploads::Uploads;

pub(super) const OP: &str = "mod.publish";
type Result<T> = std::result::Result<T, Fault>;
static UPLOADS: LazyLock<Mutex<Uploads>> = LazyLock::new(Default::default);

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Request {
    Status {
        sequence: Option<u64>,
    },
    Chunk {
        sha256: String,
        size: usize,
        offset: usize,
        data: String,
    },
    #[serde(rename = "set_modules")]
    SetModules {
        base_sequence: u64,
        modules: Vec<store::Toggle>,
    },
    Publish {
        base_sequence: u64,
        files: Vec<Object>,
    },
}

fn limits() -> Value {
    json!({"chunk_bytes":CHUNK, "file_bytes":FILE_BYTES,"total_bytes":TOTAL_BYTES,"files":MAX_FILES})
}

fn parse(input: &Value) -> Result<Request> {
    if input.get("sequence").is_some_and(Value::is_null)
        || input["files"].as_array().is_some_and(|files| {
            files.iter().any(|f| {
                ["module_id", "priority"]
                    .iter()
                    .any(|k| f.get(*k).is_some_and(Value::is_null))
            })
        })
    {
        return Err(Fault::bad());
    }
    serde_json::from_value(input.clone()).map_err(|_| Fault::bad())
}

async fn blocking<T: Send + 'static>(
    run: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(run)
        .await
        .map_err(|_| unavailable())?
}

pub(super) async fn execute(
    db: &PgPool,
    authority: &Authority,
    actor: &Principal,
    input: &Value,
) -> Result<Value> {
    if !actor.can(OP) {
        return Err(Fault(403, "forbidden"));
    }
    let request = parse(input)?;
    let Some(store) = blocking(store::Store::configured).await? else {
        return match request {
            Request::Status { .. } => {
                Ok(json!({"enabled":false,"sequence":0,"files":[],"history":[],"limits":limits()}))
            }
            _ => Err(unavailable()),
        };
    };
    let scope = (actor.name.clone(), actor.revision());
    let (store, base_sequence, files, switches) = match request {
        Request::Status { sequence } => return blocking(move || store.status(sequence)).await,
        Request::Chunk {
            sha256,
            size,
            offset,
            data,
        } => {
            return blocking(move || {
                UPLOADS
                    .lock()
                    .map_err(|_| unavailable())?
                    .append(scope, sha256, size, offset, &data)
            })
            .await;
        }
        Request::SetModules {
            base_sequence,
            modules,
        } => {
            blocking(move || {
                let files = store.toggle_files(base_sequence, modules)?;
                Ok((store, base_sequence, files, true))
            })
            .await?
        }
        Request::Publish {
            base_sequence,
            files,
        } => (store, base_sequence, files, false),
    };
    validate(&files)?;
    let owned = scope.clone();
    let candidate = files.clone();
    let prepared = blocking(move || {
        let uploads = if switches {
            uploads::Objects::new()
        } else {
            UPLOADS
                .lock()
                .map_err(|_| unavailable())?
                .ready(&owned, &candidate)
        };
        store.prepare(base_sequence, candidate, uploads)
    })
    .await;
    let pending = match prepared {
        Ok(pending) => pending,
        Err(error) => {
            let mut tx = db.begin().await?;
            actions::audit(&mut tx, &actor.name, OP, None, "rejected", error.1).await?;
            tx.commit().await?;
            return Err(error);
        }
    };
    let guard = authority.operation_guard(actor, OP).await?;
    let mut detail = json!({"base_sequence":base_sequence,
        "sequence":pending.result["sequence"],"digest":pending.result["digest"],"files":files.len()});
    if !pending.changes.is_null() {
        detail["modules"] = pending.changes.clone();
    }
    let detail = detail.to_string();
    // Commit the actor and intent before changing the filesystem. Failure
    // to record an intent must never expose a new active generation.
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO of_native_management_audit(actor,operation,outcome,detail)
        VALUES($1,$2,'prepared',$3) RETURNING seq",
    )
    .bind(&actor.name)
    .bind(OP)
    .bind(&detail)
    .fetch_one(db)
    .await?;
    let result = pending.activate();
    drop(guard);
    let outcome = if result.is_ok() {
        "published"
    } else {
        "failed"
    };
    // The pointer is authoritative once swapped. Never report a failed
    // publish solely because finalizing its already-durable audit failed.
    if sqlx::query("UPDATE of_native_management_audit SET outcome=$1 WHERE seq=$2")
        .bind(outcome)
        .bind(id)
        .execute(db)
        .await
        .is_err()
    {
        eprintln!("mod.publish audit {id} retained as prepared");
    }
    if result.is_ok() && !switches {
        if let Ok(mut uploads) = UPLOADS.lock() {
            uploads.release(&scope, &files);
        }
    }
    result
}
