use super::furniture::{adjust, occupied};
use super::*;
use std::collections::BTreeMap;
struct Released {
    bag: Vec<pb::ItemDetail>,
    held: Option<(i64, i64)>,
    placed: Vec<(pb::SceneGardenFurnitureRemoveNotice, u32)>,
}

impl Housing {
    pub(super) async fn recover(db: &PgPool) -> Result<()> {
        let roles:Vec<i64>=sqlx::query_scalar("SELECT player FROM of_native_home_hand UNION SELECT player FROM of_native_home_furniture f WHERE NOT EXISTS(SELECT FROM of_native_players p WHERE p.uid=f.room)").fetch_all(db).await?;
        for uid in roles {
            let mut tx = Self::begin(db).await?;
            Self::release(&mut tx, uid, None).await?;
            Self::commit(tx).await?;
        }
        sqlx::query("DELETE FROM of_native_home_receipts")
            .execute(db)
            .await?;
        Ok(())
    }
    async fn release(
        tx: &mut Tx<'_>,
        uid: i64,
        room: Option<i64>,
    ) -> Result<Released> {
        let held: Option<(i64, i64)> = sqlx::query_as(
            "DELETE FROM of_native_home_hand WHERE player=$1 AND ($2::bigint IS NULL OR room=$2)
             RETURNING fid,item",
        )
        .bind(uid)
        .bind(room)
        .fetch_optional(&mut **tx)
        .await?;
        let rows:Vec<(i64,i64,i32)>=sqlx::query_as("DELETE FROM of_native_home_furniture f WHERE player=$1 AND ($2::bigint IS NULL OR room=$2) AND NOT EXISTS(SELECT FROM of_native_players p WHERE p.uid=f.room) RETURNING fid,item,points").bind(uid).bind(room).fetch_all(&mut **tx).await?;
        let mut back = BTreeMap::<u32, i64>::new();
        if let Some((_, item)) = held {
            *back.entry(item as u32).or_default() += 1
        }
        let mut removals = Vec::new();
        for (fid, item, points) in rows {
            *back.entry(item as u32).or_default() += 1;
            removals.push((pb::SceneGardenFurnitureRemoveNotice {
                status: 1,
                furniture_id: fid,
                item_id: item as u32,
                ..Default::default()
            }, points as u32));
        }
        let mut bag = Vec::new();
        let reserved = occupied(tx, uid).await?;
        for (item, amount) in back {
            let mut d = adjust(tx, uid, item, amount)
                .await?
                .context("reserved furniture has no refundable stack")?;
            if let Some(pb::item_info::Item::BaseItem(b)) =
                d.main_item.as_mut().and_then(|m| m.item.as_mut())
            {
                b.num += reserved.get(&item).copied().unwrap_or(0);
            }
            bag.push(d)
        }
        Ok(Released { bag, held, placed: removals })
    }
    pub(crate) fn active_room(&self, player: u32) -> Option<Key> {
        self.activity.lock().unwrap().get(&player).copied()
    }

    pub async fn leave(
        &self,
        db: &PgPool,
        s: &Scene,
        p: &Peer,
        old: Key,
        disconnect: bool,
    ) -> Result<()> {
        if self.active_room(p.player.uid) != Some(old) {
            return Ok(());
        }
        let room = furniture_room(old);
        let _gate = self.gate(room).await;
        let uid = i64::from(p.player.uid);
        let mut tx = Self::begin(db).await?;
        Self::db_gate(&mut tx, room).await?;
        sqlx::query_scalar::<_, i64>(
            "SELECT uid FROM of_native_players WHERE uid=$1 FOR NO KEY UPDATE",
        )
        .bind(uid)
        .fetch_one(&mut *tx)
        .await?;
        let Released { bag: items, held, placed: removes } = Self::release(&mut tx, uid, Some(room)).await?;
        if disconnect {
            sqlx::query("DELETE FROM of_native_home_receipts WHERE player=$1 AND epoch=$2")
                .bind(uid)
                .bind(p.player.epoch)
                .execute(&mut *tx)
                .await?;
        }
        let active = Self::public_active(&mut tx, old).await?;
        Self::commit(tx).await?;
        self.mark_room(old, active);
        let retired: Vec<_> = held.into_iter().map(|(fid, item)| (fid, item as u32))
            .chain(removes.iter().map(|(msg, _)| (msg.furniture_id, msg.item_id)))
            .flat_map(|(fid, item)| self.seats.handles(fid, item))
            .collect();
        if held.is_some() || !removes.is_empty() {
            s.patch_garden(old, &retired, |data| {
                let Some(garden) = data.scene_garden_data.as_mut() else { return };
                if let Some((fid, _)) = held {
                    garden.player_handing_furniture_info_map.remove(&fid);
                }
                for (msg, points) in &removes {
                    layout::remove(garden, msg.furniture_id, *points);
                }
            });
        }
        self.activity.lock().unwrap().remove(&p.player.uid);
        let mut released = BTreeMap::<u32, i64>::new();
        for (msg, _) in removes {
            *released.entry(msg.item_id).or_default() += 1;
            if msg.item_id == 5044010 {
                s.remove_board(old, msg.furniture_id)
            }
            s.publish_furniture(old, 1698, msg.item_id, msg.encode_to_vec().into(), None)
        }
        if !disconnect && !items.is_empty() {
            send(
                p,
                1400,
                0,
                pb::PackNotice {
                    status: 1,
                    items,
                    ..Default::default()
                },
            )?;
            for (item, count) in released {
                furniture::release_notice(p, item, count)?;
            }
        }
        Ok(())
    }
}
pub async fn reserved(pool: &PgPool, uid: i64) -> Result<HashMap<u32, i64>> {
    let mut tx = pool.begin().await?;
    let rows = occupied(&mut tx, uid).await?;
    tx.commit().await?;
    Ok(rows)
}
pub fn add_reserved(items: &mut [pb::ItemDetail], counts: &HashMap<u32, i64>) {
    for detail in items {
        if let Some(m) = &mut detail.main_item {
            if let Some(n) = counts.get(&m.item_id) {
                if let Some(pb::item_info::Item::BaseItem(b)) = &mut m.item {
                    b.num += n;
                }
            }
        }
    }
}
