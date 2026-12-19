use super::{Fault, Principal};
use sqlx::{Postgres, Transaction};

pub(in crate::management) const CREATE: &str = "operators.create";
pub(in crate::management) const DELETE: &str = "operators.delete";

// Only identity writes take this transaction lock. This keeps creation and
// cascading revocation ordered across processes without touching game traffic.
pub(super) async fn lock(tx: &mut Transaction<'_, Postgres>) -> Result<(), Fault> {
    sqlx::query("SELECT pg_advisory_xact_lock(6177445160)")
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(super) async fn check_creator(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Principal,
    grants: &[String],
) -> Result<(), Fault> {
    if !actor.root && grants.iter().any(|p| super::DIRECT_ONLY.contains(&p.as_str())) {
        return Err(Fault(403, "forbidden"));
    }
    check_grant(tx, actor, CREATE, grants).await
}

pub(super) async fn check_grant(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Principal,
    operation: &str,
    grants: &[String],
) -> Result<(), Fault> {
    if actor.root {
        return Ok(());
    }
    let allowed: bool = sqlx::query_scalar(
        "SELECT EXISTS(
        SELECT 1 FROM of_manager_operators WHERE username=$1 AND revision=$2
        AND $3=ANY(permissions) AND $4::text[] <@ permissions)",
    )
    .bind(&actor.name)
    .bind(actor.revision)
    .bind(operation)
    .bind(grants)
    .fetch_one(&mut **tx)
    .await?;
    if !allowed {
        return Err(Fault(403, "forbidden"));
    }
    Ok(())
}

pub(super) async fn replace(
    tx: &mut Transaction<'_, Postgres>,
    name: &str,
    previous: &[String],
    grants: &[String],
) -> Result<(i64, i64), Fault> {
    // Track direct grants individually. A root-granted operation does not
    // exempt unrelated permissions on the same account from upstream removal.
    sqlx::query("UPDATE of_manager_operators o SET permissions=$2,revision=nextval('of_manager_operator_revision'),
        direct_permissions=ARRAY(SELECT op FROM unnest($2::text[]) op
          WHERE o.delegated_by IS NOT NULL AND (op=ANY($3::text[]) OR op=ANY(o.direct_permissions)
            OR NOT EXISTS(SELECT 1 FROM of_manager_operators p
                          WHERE p.username=o.delegated_by AND op=ANY(p.permissions)))) WHERE o.username=$1")
        .bind(name).bind(grants).bind(super::DIRECT_ONLY).execute(&mut **tx).await?;
    let sessions = sqlx::query("DELETE FROM of_manager_sessions WHERE username=$1")
        .bind(name)
        .execute(&mut **tx)
        .await?
        .rows_affected() as i64;
    let removed: Vec<_> = previous
        .iter()
        .filter(|p| !grants.contains(*p))
        .cloned()
        .collect();
    if removed.is_empty() {
        return Ok((0, sessions));
    }
    let (children,expired): (i64,i64) = sqlx::query_as("WITH RECURSIVE children(username,lost) AS (
          SELECT o.username, ARRAY(SELECT p FROM unnest($2::text[]) p
              WHERE p=ANY(o.permissions) AND NOT(p=ANY(o.direct_permissions)))
          FROM of_manager_operators o WHERE o.delegated_by=$1
          UNION ALL SELECT o.username, ARRAY(SELECT p FROM unnest(c.lost) p
              WHERE p=ANY(o.permissions) AND NOT(p=ANY(o.direct_permissions)))
          FROM of_manager_operators o JOIN children c ON o.delegated_by=c.username WHERE cardinality(c.lost)>0
        ), changed AS (
          UPDATE of_manager_operators o SET revision=nextval('of_manager_operator_revision'),
            permissions=ARRAY(SELECT p FROM unnest(o.permissions) AS p WHERE NOT(p=ANY(c.lost)) ORDER BY p)
          FROM children c WHERE o.username=c.username AND cardinality(c.lost)>0 RETURNING o.username
        ), expired AS (DELETE FROM of_manager_sessions s USING changed WHERE s.username=changed.username RETURNING s.username)
        SELECT (SELECT count(*) FROM changed),(SELECT count(*) FROM expired)")
        .bind(name).bind(removed).fetch_one(&mut **tx).await?;
    Ok((children, sessions + expired))
}
