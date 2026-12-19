//! One-time correction for imported or previously redeemed full saves.
//! The caller holds the player row lock and has verified OFFULLSAVE.
use super::{pb, Trade, Tx};
use crate::story::badges;

pub(crate) async fn restore_owned(
    tx: &mut Tx<'_>,
    uid: i64,
) -> anyhow::Result<Vec<pb::ItemDetail>> {
    let first = sqlx::query(
        "INSERT INTO of_native_recovery VALUES ($1,'full_progress','effects-v1','1')
         ON CONFLICT DO NOTHING",
    )
    .bind(uid)
    .execute(&mut **tx)
    .await?;
    if first.rows_affected() == 0 {
        return Ok(Vec::new());
    }
    let ids: Vec<_> = super::super::equipment::get()?.inscription_ids().collect();
    let mut bag = Trade::load(tx, uid, &ids).await?;
    let mut items = if bag.maximize_owned_inscriptions()? {
        bag.save(tx, uid).await?.items
    } else {
        Vec::new()
    };
    items.extend(badges::complete_nodes(tx, uid).await?);
    Ok(items)
}
