use super::*;
impl Housing {
    pub(super) async fn decor(
        &self,
        db: &PgPool,
        s: &Scene,
        p: &Peer,
        key: Key,
        packet: &Packet,
    ) -> Result<()> {
        let req = pb::SetRoomDecorReq::decode(packet.body.clone())?;
        let uid = i64::from(p.player.uid);
        let fail = |status| send(p, 2748, packet.packet_id, pb::SetRoomDecorRsp { status });
        if key != (PLAZA, p.player.uid) || req.decor_list.is_empty() {
            return fail(3);
        }
        let mut seen = HashSet::new();
        let mut needs = HashSet::new();
        for d in &req.decor_list {
            if !seen.insert(d.pos_id) || d.item_id != d.decor_id {
                return fail(3);
            }
            if d.item_id == 0 {
                if !self.slots.values().any(|pos| pos.contains(&d.pos_id)) {
                    return fail(3);
                }
            } else {
                if !self
                    .slots
                    .get(&d.item_id)
                    .is_some_and(|pos| pos.contains(&d.pos_id))
                {
                    return fail(3);
                }
                needs.insert(d.item_id);
            }
        }
        let mut tx = db.begin().await?;
        Self::db_gate(&mut tx, key.1).await?;
        Self::actor(&mut tx, p).await?;
        let mut changed = false;
        for item in needs {
            let (bag,occupied):(Option<Vec<u8>>,bool)=sqlx::query_as("SELECT (SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND NOT instance AND item_key=$2),EXISTS(SELECT FROM of_native_home_hand WHERE player=$1 AND item=$2) OR EXISTS(SELECT FROM of_native_home_furniture WHERE player=$1 AND item=$2)").bind(uid).bind(i64::from(item)).fetch_one(&mut *tx).await?;
            if !occupied
                && !matches!(pb::ItemDetail::decode(bag.as_deref().unwrap_or_default())?.main_item.and_then(|i|i.item),Some(pb::item_info::Item::BaseItem(b)) if b.num>0)
            {
                return fail(13);
            }
        }
        for d in &req.decor_list {
            let q = if d.item_id == 0 {
                sqlx::query("DELETE FROM of_native_home_decor WHERE owner=$1 AND pos=$2")
                    .bind(uid)
                    .bind(d.pos_id as i32)
            } else {
                sqlx::query("INSERT INTO of_native_home_decor VALUES($1,$2,$3) ON CONFLICT(owner,pos) DO UPDATE SET data=EXCLUDED.data WHERE of_native_home_decor.data<>EXCLUDED.data").bind(uid).bind(d.pos_id as i32).bind(d.encode_to_vec())
            };
            changed |= q.execute(&mut *tx).await?.rows_affected() > 0;
        }
        tx.commit().await?;
        if changed {
            s.patch_garden(key, &[], |data| {
                data.room_decor_list.retain(|d| !seen.contains(&d.pos_id));
                data.room_decor_list.extend(req.decor_list.iter().filter(|d| d.item_id != 0).copied());
                data.room_decor_list.sort_unstable_by_key(|d| d.pos_id);
            });
            s.publish_room(
                key,
                2750,
                pb::RoomDecorNotice {
                    status: 1,
                    decor_list: req.decor_list,
                }
                .encode_to_vec()
                .into(),
                None,
            );
        }
        fail(1)
    }
}
