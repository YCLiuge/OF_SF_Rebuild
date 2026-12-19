//! Rebuild old discovery records once, from the same inventory the player receives.
//! Normal grants already update the ledger. Viewing a gallery never decodes a bag.
use super::{equipment, operation_session, seed, treasure, Tx};
use crate::proto::ItemDetail;
use sqlx::PgPool;
use std::{collections::BTreeSet, sync::OnceLock};

fn templates() -> Result<&'static BTreeSet<u32>, sqlx::Error> {
    static IDS: OnceLock<BTreeSet<u32>> = OnceLock::new();
    if let Some(ids) = IDS.get() {
        return Ok(ids);
    }
    let posters = equipment::get()?.illustrations.values().flatten().copied();
    let exhibits = treasure::illustrated_items()?;
    Ok(IDS.get_or_init(|| posters.chain(exhibits).collect()))
}

/// Runs inside the personal-save import transaction, so undo also restores discoveries.
pub(crate) async fn record_import<'a>(
    tx: &mut Tx<'_>,
    uid: i64,
    items: impl Iterator<Item = &'a ItemDetail>,
) -> Result<(), sqlx::Error> {
    let eligible = templates()?;
    let ids: BTreeSet<_> = items
        .filter_map(seed::positive)
        .filter(|id| eligible.contains(id))
        .map(i64::from)
        .collect();
    if !ids.is_empty() {
        sqlx::query("INSERT INTO of_native_econ_owned SELECT $1,unnest($2::bigint[]) ON CONFLICT DO NOTHING")
            .bind(uid)
            .bind(ids.into_iter().collect::<Vec<_>>())
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

pub(crate) async fn repair_discoveries(
    db: &PgPool,
    uid: i64,
    epoch: i64,
    items: &[ItemDetail],
) -> Result<(), sqlx::Error> {
    let mut tx = db.begin().await?;
    operation_session(&mut tx, uid, epoch).await?;
    let first = sqlx::query(
        "INSERT INTO of_native_recovery(uid,kind,key,value)
         VALUES($1,'discovery_index','v1','1') ON CONFLICT DO NOTHING",
    )
    .bind(uid)
    .execute(&mut *tx)
    .await?;
    if first.rows_affected() == 1 {
        record_import(&mut tx, uid, items.iter()).await?;
        let posters: Vec<_> = equipment::get()?
            .illustrations
            .values()
            .flatten()
            .copied()
            .map(i64::from)
            .collect();
        sqlx::query(
            "INSERT INTO of_native_econ_owned(uid,item)
             SELECT DISTINCT uid,item FROM of_native_econ_recruit_log
             WHERE uid=$1 AND item=ANY($2) ON CONFLICT DO NOTHING",
        )
        .bind(uid)
        .bind(posters)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

/// Read just the requested catalog. Legacy importers can still add stackable
/// exhibits directly, so reconcile positive stacks by key, never scan instances.
pub(super) async fn known(
    tx: &mut Tx<'_>,
    uid: i64,
    ids: Vec<i64>,
    check_stacks: bool,
) -> Result<BTreeSet<u32>, sqlx::Error> {
    let (root, saved, stacks): (Option<String>, Vec<i64>, Vec<Vec<u8>>) = sqlx::query_as(
        "SELECT version,
           ARRAY(SELECT item FROM of_native_econ_owned WHERE uid=$1 AND item=ANY($2)),
           ARRAY(SELECT payload FROM of_native_econ_items
                 WHERE $3 AND uid=$1 AND NOT instance AND item_key=ANY($2))
         FROM of_native_econ_roots WHERE uid=$1",
    )
    .bind(uid)
    .bind(&ids)
    .bind(check_stacks)
    .fetch_one(&mut **tx)
    .await?;
    let mut owned: BTreeSet<_> = saved.into_iter().map(|id| id as u32).collect();
    for raw in stacks {
        owned.extend(seed::positive(&super::decode::<ItemDetail>(&raw)?));
    }
    if root.as_deref() == Some(seed::starter_version()?) {
        static STARTER: OnceLock<BTreeSet<u32>> = OnceLock::new();
        let starter = STARTER.get_or_init(|| seed::starter_owned().collect());
        owned.extend(
            ids.into_iter()
                .map(|id| id as u32)
                .filter(|id| starter.contains(id)),
        );
    } else if root.is_some() {
        // A retired shared starter may include consumed items absent from today's starter.
        owned.extend(super::settle::owned(tx, uid).await?);
    }
    Ok(owned)
}
