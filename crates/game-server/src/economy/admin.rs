use super::{catalog, characters, decode, grants, settle, Tx};
use crate::proto::{item_info::Item, ItemDetail};
use prost::Message;

pub(crate) async fn remove(
    tx: &mut Tx<'_>,
    uid: i64,
    id: u32,
    instance: bool,
) -> Result<bool, sqlx::Error> {
    if instance {
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_econ_inventory WHERE uid=$1 AND instance AND item_key=$2)")
            .bind(uid).bind(i64::from(id)).fetch_one(&mut **tx).await?;
        if !exists {
            return Ok(false);
        }
        for mut ch in characters(&mut **tx, uid).await? {
            let mut changed = false;
            let mut clear = |slot: &mut u32| {
                if *slot == id {
                    *slot = 0;
                    changed = true
                }
            };
            clear(&mut ch.gather_weapon);
            for preset in &mut ch.equipment_presets {
                clear(&mut preset.weapon);
                for a in &mut preset.armors {
                    clear(&mut a.armor_id)
                }
                for p in &mut preset.posters {
                    clear(&mut p.poster_id)
                }
            }
            if changed {
                sqlx::query("INSERT INTO of_native_econ_characters VALUES($1,$2,$3) ON CONFLICT(uid,character_id) DO UPDATE SET payload=excluded.payload")
                .bind(uid).bind(i64::from(ch.character_id)).bind(ch.encode_to_vec()).execute(&mut **tx).await?;
            }
        }
    }
    sqlx::query("WITH deleted AS(DELETE FROM of_native_econ_items WHERE uid=$1 AND instance=$2 AND item_key=$3)
        INSERT INTO of_native_econ_removed VALUES($1,$2,$3) ON CONFLICT DO NOTHING").bind(uid).bind(instance).bind(i64::from(id)).execute(&mut **tx).await?;
    Ok(true)
}
pub(crate) async fn set(
    tx: &mut Tx<'_>,
    uid: i64,
    id: u32,
    count: i64,
) -> Result<bool, sqlx::Error> {
    if count == 0 {
        return remove(tx, uid, id, false).await;
    }
    if id == 1 || !(1..=2_000_000_000).contains(&count) {
        return Ok(false);
    }
    let template = catalog::get()?.items.get(&id);
    if template.is_some_and(|t| matches!(t.tag, 2 | 3 | 5 | 53 | 56)) {
        return Ok(false);
    }
    let bytes:Option<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND NOT instance AND item_key=$2")
        .bind(uid).bind(i64::from(id)).fetch_optional(&mut **tx).await?;
    let mut item: ItemDetail = if let Some(v) = bytes {
        decode(&v)?
    } else {
        let Some(t) = template else { return Ok(false) };
        if t.tag == 21 && count == 1 {
            let mut bag = settle::Trade::load(tx, uid, &[i64::from(id)]).await?;
            if bag.grant(id, None).is_err() {
                return Ok(false);
            }
            bag.save(tx, uid).await?;
            return Ok(true);
        }
        if matches!(t.tag, 7 | 17 | 21) {
            return Ok(false);
        }
        grants::delta(id, count, t.tag, t.quality)
    };
    match item.main_item.as_mut().and_then(|m| m.item.as_mut()) {
        Some(Item::BaseItem(q)) => q.num = count,
        Some(Item::Outfit(_)) if count == 1 => {}
        _ => return Ok(false),
    }
    sqlx::query("INSERT INTO of_native_econ_items VALUES($1,false,$2,$3) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload")
        .bind(uid).bind(i64::from(id)).bind(item.encode_to_vec()).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO of_native_econ_owned VALUES($1,$2) ON CONFLICT DO NOTHING")
        .bind(uid)
        .bind(i64::from(id))
        .execute(&mut **tx)
        .await?;
    Ok(true)
}
