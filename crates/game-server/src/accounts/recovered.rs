//! Approved public labels for newly registered accounts only. Storage keys
//! and wire IDs always come from a fresh, monotonically advancing sequence.
use sqlx::{PgPool, Postgres, Transaction};

type Tx<'a> = Transaction<'a, Postgres>;

/// Take the namespace lock *before* the INSERT takes its shared lock. Two
/// registrations trying to upgrade shared locks would otherwise deadlock.
/// The exclusive lock also keeps identity journal revisions in commit order.
pub(super) async fn prepare(tx: &mut Tx<'_>) -> Result<bool, sqlx::Error> {
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM of_native_recovered_labels WHERE claimed_uid IS NULL)",
    )
    .fetch_one(&mut **tx)
    .await?;
    if pending {
        sqlx::query("SELECT pg_advisory_xact_lock(0,3951)")
            .execute(&mut **tx)
            .await?;
    }
    Ok(pending)
}

/// Called only on the same transaction that inserted this native player.
/// Recheck conflicts at issuance, even when the seed operation checked them.
/// Only the exact reviewed deletion receipt is exempt from the audit check.
pub(super) async fn claim(tx: &mut Tx<'_>, uid: i64, via: &str) -> Result<bool, sqlx::Error> {
    let rules = crate::management::rules::active();
    let lower = i64::from(rules.uid_start.max(rules.public_max.saturating_add(1)));
    // Keep the checks correlated with one pending row. Independent anti-joins
    // may sort and scan the complete ledger and audit on every registration.
    let label: Option<i64> = sqlx::query_scalar(
        "WITH candidate AS (
            SELECT r.label FROM of_native_recovered_labels r
            WHERE r.claimed_uid IS NULL AND r.label >= $3 AND r.label < $1
            AND (SELECT a.uid=r.label AND a.operation='accounts.delete' AND a.at<=r.seeded_at
                FROM of_native_management_audit a WHERE a.seq=r.audit_seq)
            AND NOT EXISTS (
                SELECT FROM of_native_players p
                WHERE p.uid=r.label OR coalesce(p.public_label,p.uid)=r.label
                OR coalesce(p.wire_id,p.uid)=r.label OR p.source_local_uid=r.label
                UNION ALL SELECT FROM of_native_recovered_labels used WHERE used.claimed_uid=r.label
                UNION ALL SELECT FROM of_native_import_uid_holds h WHERE h.label=r.label OR h.uid=r.label
                UNION ALL SELECT FROM of_native_import_name_holds h WHERE h.uid=r.label
                UNION ALL SELECT FROM of_native_identity_changes c
                    WHERE c.uid=r.label OR c.wire=r.label OR c.label=r.label
                UNION ALL SELECT FROM of_native_reports b WHERE b.reporter=r.label OR b.target=r.label
                UNION ALL SELECT FROM of_native_management_audit a WHERE a.uid=r.label AND a.seq<>r.audit_seq)
            ORDER BY r.label LIMIT 1 FOR UPDATE OF r SKIP LOCKED
        )
        UPDATE of_native_recovered_labels r
        SET claimed_uid=$1,claimed_at=clock_timestamp(),claimed_via=$2
        FROM candidate c WHERE r.label=c.label AND r.claimed_uid IS NULL RETURNING r.label",
    )
    .bind(uid)
    .bind(via)
    .bind(lower)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(label) = label else { return Ok(false) };
    // The existing UPDATE trigger records the identity change. An INSERT
    // with public_label already populated would bypass that journal.
    sqlx::query_scalar::<_, i64>(
        "UPDATE of_native_players SET public_label=$2
         WHERE uid=$1 AND public_label IS NULL AND wire_id IS NULL AND source_local_uid IS NULL
         AND epoch=0 AND last_join=0 RETURNING uid",
    )
    .bind(uid)
    .bind(label)
    .fetch_one(&mut **tx)
    .await?;
    Ok(true)
}

pub(super) async fn finish(db: &PgPool, tx: Tx<'static>, changed: bool) -> Result<(), sqlx::Error> {
    if changed {
        crate::identities::commit(db, tx).await
    } else {
        tx.commit().await
    }
}

#[cfg(test)]
mod tests;
