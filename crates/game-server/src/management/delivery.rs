//! Administrator control of the independent Android / PC download budget.
use super::{
    identity::{Authority, Principal},
    Fault,
};
use of_delivery_control::{now, Control, Limits, STALE_SECONDS};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::sync::Mutex;

type Result<T> = std::result::Result<T, Fault>;
const OP: &str = "delivery.manage";
const UNAVAILABLE: Fault = Fault(503, "delivery_unavailable");
// A realm has a single active process. Serialize the read/compare/rename step
// there, including when an HTTP caller disconnects during its blocking task.
static WRITER: Mutex<()> = Mutex::new(());

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Request {
    Status {},
    Set {
        expected_revision: u64,
        bytes_per_second: u64,
        parallel: usize,
    },
}

fn view(files: &Control, desired: Limits) -> Value {
    let report = files.status().ok();
    let fresh = report.is_some_and(|r| now().abs_diff(r.sampled_at) <= STALE_SECONDS);
    let applied = fresh && report.is_some_and(|r| !r.read_error && r.applied == desired);
    json!({"enabled":true, "desired":desired,"status":report,"fresh":fresh,"confirmed":applied})
}

fn replace(files: &Control, expected: u64, next: Limits) -> Result<Value> {
    let _lock = WRITER.lock().map_err(|_| UNAVAILABLE)?;
    let current = files.limits().map_err(|_| UNAVAILABLE)?;
    if current.revision != expected {
        return Err(Fault(409, "delivery_changed"));
    }
    files.save(next).map_err(|_| UNAVAILABLE)?;
    Ok(view(files, next))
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
    let request: Request = serde_json::from_value(input.clone()).map_err(|_| Fault::bad())?;
    let Some(root) = std::env::var_os("OFSF_DELIVERY_CONTROL") else {
        return match request {
            Request::Status {} => Ok(json!({"enabled":false})),
            _ => Err(UNAVAILABLE),
        };
    };
    match request {
        Request::Status {} => tokio::task::spawn_blocking(move || {
            let files = Control::open(root).map_err(|_| UNAVAILABLE)?;
            let desired = files.limits().map_err(|_| UNAVAILABLE)?;
            Ok(view(&files, desired))
        })
        .await
        .map_err(|_| UNAVAILABLE)?,
        Request::Set {
            expected_revision,
            bytes_per_second,
            parallel,
        } => {
            let next = Limits {
                revision: expected_revision.checked_add(1).ok_or_else(Fault::bad)?,
                bytes_per_second,
                parallel,
            };
            if expected_revision == 0 || !next.valid() {
                return Err(Fault::bad());
            }
            let guard = authority.operation_guard(actor, OP).await?;
            let id:i64=sqlx::query_scalar("INSERT INTO of_native_management_audit(actor,operation,outcome,detail) VALUES($1,$2,'prepared',$3) RETURNING seq")
                .bind(&actor.name).bind(OP).bind(json!(next).to_string()).fetch_one(db).await?;
            let result = tokio::task::spawn_blocking(move || {
                let _guard = guard;
                let files = Control::open(root).map_err(|_| UNAVAILABLE)?;
                replace(&files, expected_revision, next)
            })
            .await
            .map_err(|_| UNAVAILABLE)?;
            let outcome = if result.is_ok() { "stored" } else { "rejected" };
            if sqlx::query("UPDATE of_native_management_audit SET outcome=$1 WHERE seq=$2")
                .bind(outcome)
                .bind(id)
                .execute(db)
                .await
                .is_err()
            {
                eprintln!("delivery.manage audit {id} retained as prepared");
            }
            result
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use of_delivery_control::Status;
    #[test]
    fn edits_require_current_revision_and_fresh_ack() {
        let dir = std::env::temp_dir().join(format!(
            "of-delivery-manager-{}-{}",
            std::process::id(),
            now()
        ));
        std::fs::create_dir(&dir).unwrap();
        for name in ["policy", "runtime"] {
            std::fs::create_dir(dir.join(name)).unwrap();
        }
        let files = Control::open(&dir).unwrap();
        let original = Limits {
            revision: 1,
            bytes_per_second: 4 << 20,
            parallel: 8,
        };
        let next = Limits {
            revision: 2,
            bytes_per_second: 64 << 20,
            ..original
        };
        files.save(original).unwrap();
        assert_eq!(replace(&files, 1, next).unwrap()["confirmed"], false);
        assert_eq!(replace(&files, 1, original).unwrap_err().0, 409);
        assert_eq!(files.limits().unwrap(), next);
        let status = Status {
            applied: next,
            active: 0,
            throughput: 0,
            sampled_at: now(),
            read_error: false,
        };
        for bad in [
            Status {
                applied: original,
                ..status
            },
            Status {
                read_error: true,
                ..status
            },
            Status {
                sampled_at: 1,
                ..status
            },
        ] {
            files.report(bad).unwrap();
            assert_eq!(view(&files, next)["confirmed"], false);
        }
        files.report(status).unwrap();
        assert_eq!(view(&files, next)["confirmed"], true);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
