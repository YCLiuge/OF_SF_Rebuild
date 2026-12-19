//! This adapter only speaks the local, credential-free control contract.
//! No HTTP listener or player worker can send arbitrary commands to Sakura.
use super::{
    identity::{Authority, Principal},
    Fault,
};
use of_line_control::{now, Change, Command, Edit, Mailbox, Outcome, Report};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::{path::PathBuf, sync::Mutex, time::Duration};

pub(super) const VIEW: &str = "sakura.lines";
pub(super) const MANAGE: &str = "sakura.manage";
const OFFLINE: Fault = Fault(503, "sakura_unavailable");
const STALE: Fault = Fault(409, "sakura_changed");
static WRITER: Mutex<()> = Mutex::new(());
type Result<T> = std::result::Result<T, Fault>;

fn directory() -> Option<PathBuf> {
    std::env::var_os("OFSF_SAKURA_CONTROL")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn snapshot(root: PathBuf) -> Result<Value> {
    let files = Mailbox::open(root).map_err(|_| OFFLINE)?;
    let report = files.report().map_err(|_| OFFLINE)?;
    let at = now();
    let waiting = files
        .command()
        .map_err(|_| OFFLINE)?
        .filter(|cmd| cmd.pending(&report, at))
        .map(|cmd| cmd.request);
    Ok(json!({"enabled":true,"at":at,"fresh":report.fresh(at),"pending":waiting,"report":report}))
}

pub(super) async fn read() -> Result<Value> {
    let Some(root) = directory() else {
        return Ok(json!({"enabled":false}));
    };
    tokio::task::spawn_blocking(move || snapshot(root))
        .await
        .map_err(|_| OFFLINE)?
}

fn parse(input: &Value) -> Result<Change> {
    let mut fields = input.as_object().cloned().ok_or_else(Fault::bad)?;
    let id = fields
        .remove("id")
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(Fault::bad)?;
    let expected_revision = fields
        .remove("expected_revision")
        .and_then(|v| v.as_str().map(str::to_owned))
        .ok_or_else(Fault::bad)?;
    let edit = serde_json::from_value(Value::Object(fields)).map_err(|_| Fault::bad())?;
    let change = Change {
        id,
        expected_revision,
        edit,
    };
    if !change.valid() {
        return Err(Fault::bad());
    }
    Ok(change)
}

fn enqueue(files: &Mailbox, cmd: &Command) -> Result<()> {
    let _guard = WRITER.lock().map_err(|_| OFFLINE)?;
    let report = files.report().map_err(|_| OFFLINE)?;
    let at = now();
    if !report.fresh(at) || cmd.expired(at) {
        return Err(OFFLINE);
    }
    if !report
        .lines
        .iter()
        .any(|l| l.id == cmd.change.id && l.revision == cmd.change.expected_revision)
    {
        return Err(STALE);
    }
    if files
        .command()
        .map_err(|_| OFFLINE)?
        .is_some_and(|prev| prev.pending(&report, at))
    {
        return Err(Fault(409, "sakura_busy"));
    }
    files.send(cmd).map_err(|_| OFFLINE)
}

fn outcome(report: Report, id: i64) -> Option<&'static str> {
    Some(
        match report
            .receipt
            .iter()
            .chain(report.recent.iter())
            .find(|r| r.request == id)?
            .outcome
        {
            Outcome::Sending => return None,
            Outcome::Stored => "stored",
            Outcome::Unchanged => "unchanged",
            Outcome::Conflict => "conflict",
            Outcome::Unavailable => "unavailable",
            Outcome::Unknown => "unknown",
            Outcome::Expired => "expired",
            Outcome::Invalid => "invalid",
        },
    )
}

// Reconcile the receipt independently of the browser, including on navigation
// or cancellation. No database connection is retained while waiting.
async fn reconcile(files: Mailbox, db: PgPool, id: i64) {
    let mut result = "unknown";
    for _ in 0..65 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let reader = files.clone();
        if let Ok(Some(status)) =
            tokio::task::spawn_blocking(move || reader.report().ok().and_then(|r| outcome(r, id)))
                .await
        {
            result = status;
            break;
        }
    }
    audit(&db, id, result).await
}

async fn audit(db: &PgPool, id: i64, result: &str) {
    if sqlx::query("UPDATE of_native_management_audit SET outcome=$1 WHERE seq=$2")
        .bind(result)
        .bind(id)
        .execute(db)
        .await
        .is_err()
    {
        eprintln!("sakura.manage audit {id} retained as prepared");
    }
}

pub(super) async fn edit(
    db: &PgPool,
    authority: &Authority,
    actor: &Principal,
    input: &Value,
) -> Result<Value> {
    if !actor.can(VIEW) || !actor.can(MANAGE) {
        return Err(Fault(403, "forbidden"));
    }
    let root = directory().ok_or(OFFLINE)?;
    let change = parse(input)?;
    let detail = match &change.edit {
        Edit::Note { .. } => json!({"route":change.id,"action":"note"}),
        Edit::Maintenance { maintenance } => {
            json!({"route":change.id,"action":"maintenance","enabled":maintenance})
        }
    };
    let files = tokio::task::spawn_blocking(move || Mailbox::open(root))
        .await
        .map_err(|_| OFFLINE)?
        .map_err(|_| OFFLINE)?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO of_native_management_audit(actor,operation,outcome,detail)
        VALUES($1,$2,'prepared',$3) RETURNING seq",
    )
    .bind(&actor.name)
    .bind(MANAGE)
    .bind(detail.to_string())
    .fetch_one(db)
    .await?;
    let guard = match authority.operation_guard(actor, MANAGE).await {
        Ok(guard) => guard,
        Err(e) => {
            audit(db, id, "rejected").await;
            return Err(e);
        }
    };
    // Once submitted, finish auditing even if the requester disconnects.
    let db = db.clone();
    tokio::spawn(async move {
        let writer = files.clone();
        let sent = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            enqueue(
                &writer,
                &Command {
                    request: id,
                    issued_at: now(),
                    change,
                },
            )
        })
        .await
        .unwrap_or(Err(OFFLINE));
        if sent.is_ok() {
            tokio::spawn(reconcile(files, db, id));
        } else {
            audit(&db, id, "rejected").await;
        }
        sent
    })
    .await
    .map_err(|_| OFFLINE)??;
    Ok(json!({"request":id,"queued":true}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_unexpected_fields() {
        let mut v =
            json!({"id":5,"expected_revision":"a".repeat(64),"action":"note","note":"沿海"});
        assert!(parse(&v).is_ok());
        for key in [
            "remote",
            "local_port",
            "target",
            "url",
            "extra",
            "maintenance",
            "type",
        ] {
            v[key] = json!(1);
            assert!(parse(&v).is_err());
            v.as_object_mut().unwrap().remove(key);
        }
        v["action"] = json!("delete");
        assert!(parse(&v).is_err());
    }
}
