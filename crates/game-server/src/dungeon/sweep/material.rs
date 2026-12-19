use super::*;
impl Catalog {
    pub(in crate::dungeon) async fn material_visit(
        &self,
        tx: &mut Tx<'_>,
        uid: i64,
        d: &pb::DungeonData,
        new: bool,
    ) -> Result<HashSet<u32>> {
        let did = i64::from(d.dungeon_id);
        let visit = i64::from(d.enter_times);
        if new {
            let rows:Vec<(i64,Vec<u8>,i32,bool)>=sqlx::query_as("SELECT idx,data,multiplier,paid FROM of_native_dungeon_chests WHERE uid=$1 AND did=$2").bind(uid).bind(did).fetch_all(&mut **tx).await?;
            let mut carry = vec![];
            for (index, b, m, paid) in rows {
                if (m == 0 || paid)
                    && !pb::TreasureBoxData::decode(b.as_slice())?
                        .rewards
                        .is_empty()
                {
                    carry.push(index);
                }
            }
            sqlx::query(
                "DELETE FROM of_native_dungeon_chests WHERE uid=$1 AND did=$2 AND NOT(idx=ANY($3))",
            )
            .bind(uid)
            .bind(did)
            .bind(&carry)
            .execute(&mut **tx)
            .await?;
            sqlx::query("UPDATE of_native_dungeon_chests SET visit=$3,paid=true WHERE uid=$1 AND did=$2 AND idx=ANY($4)").bind(uid).bind(did).bind(visit).bind(&carry).execute(&mut **tx).await?;
            return Ok(carry.into_iter().map(|v| v as u32).collect());
        }
        Ok(sqlx::query_scalar::<_, i64>(
            "SELECT idx FROM of_native_dungeon_chests WHERE uid=$1 AND did=$2 AND visit=$3",
        )
        .bind(uid)
        .bind(did)
        .bind(visit)
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(|id| id as u32)
        .collect())
    }
    #[allow(clippy::too_many_arguments)]
    pub(in crate::dungeon) async fn material_box(
        &self,
        tx: &mut Tx<'_>,
        uid: i64,
        d: &mut pb::DungeonData,
        stage: &catalog::Stage,
        index: u32,
        saved: Option<pb::TreasureBoxData>,
        pick: Option<i32>,
        world: u32,
    ) -> Result<bag::Outcome<(Vec<u8>, Frames)>> {
        let did = d.dungeon_id;
        let Some(c) = self.sweep_config.plans.get(&did) else {
            return Ok(Err(12));
        };
        let (template, kind, reward_kind) = stage.boxes[&index];
        let prior:Option<(i32,bool)>=sqlx::query_as("SELECT multiplier,paid FROM of_native_dungeon_chests WHERE uid=$1 AND did=$2 AND idx=$3 AND visit=$4").bind(uid).bind(i64::from(did)).bind(i64::from(index)).bind(i64::from(d.enter_times)).fetch_optional(&mut **tx).await?;
        let mut frames = Vec::new();
        if let Some(i) = pick {
            let (Some(mut data), Some((mult, paid))) = (saved, prior) else {
                return Ok(Err(841));
            };
            let items = if i == -1 {
                std::mem::take(&mut data.rewards)
            } else if i >= 0 && (i as usize) < data.rewards.len() {
                vec![data.rewards.remove(i as usize)]
            } else {
                return Ok(Err(3));
            };
            if items.is_empty() {
                return Ok(Ok((
                    pb::TreasureBoxPickupRsp { status: 1, items }.encode_to_vec(),
                    frames,
                )));
            }
            let mut pack = pb::PackNotice {
                status: 1,
                ..Default::default()
            };
            if !paid && mult > 0 && c.mode == 2 {
                match crate::economy::payments::pay(
                    tx,
                    uid,
                    &[(c.cost, i64::from(c.amount) * i64::from(mult))].into(),
                )
                .await?
                {
                    Err(code) => return Ok(Err(code)),
                    Ok(cost) => pack.items = cost.items,
                }
            }
            let xp = items
                .iter()
                .filter_map(|v| v.main_item.as_ref())
                .filter(|v| v.item_id == 1)
                .filter_map(|v| match v.item.as_ref()? {
                    pb::item_info::Item::BaseItem(v) => Some(v.num),
                    _ => None,
                })
                .sum();
            let (items, notices) = match bag::receive(tx, uid, &items).await? {
                Ok(r) => r,
                Err(code) => return Ok(Err(code)),
            };
            for (id, pid, b) in notices {
                if id == 1400 {
                    let mut n = pb::PackNotice::decode(b.as_slice())?;
                    n.items.extend(std::mem::take(&mut pack.items));
                    pack = n;
                } else {
                    frames.push((id, pid, b));
                }
            }
            if !pack.items.is_empty() {
                frames.insert(0, (1400, 0, pack.encode_to_vec()));
            }
            if let Some(v) = crate::economy::experience(tx, uid, xp).await? {
                frames.push((1520, 0, v.encode_to_vec()));
            }
            chests::save_box(tx, uid, did, &data).await?;
            sqlx::query(
                "UPDATE of_native_dungeon_chests SET paid=true WHERE uid=$1 AND did=$2 AND idx=$3",
            )
            .bind(uid)
            .bind(i64::from(did))
            .bind(i64::from(index))
            .execute(&mut **tx)
            .await?;
            return Ok(Ok((
                pb::TreasureBoxPickupRsp { status: 1, items }.encode_to_vec(),
                frames,
            )));
        }
        if let Some(v) = saved.filter(|_| prior.is_some()) {
            return Ok(Ok((
                pb::TreasureBoxOpenRsp {
                    status: 1,
                    items: v.rewards,
                    ..Default::default()
                }
                .encode_to_vec(),
                frames,
            )));
        }
        let mult = multiple(tx, uid, did).await?;
        if c.stacks.is_empty()
            || (c.stacks.len() == 1 && c.stacks.contains_key(&1) && c.gear.is_empty())
        {
            return Ok(Err(12));
        }
        let mut items = c
            .stacks
            .iter()
            .map(|(&id, &qty)| loot::get()?.preview(id, qty * mult))
            .collect::<Result<Vec<_>>>()?;
        if !c.gear.is_empty() {
            let affinity = loot::WeaponAffinity::load(tx, uid).await?;
            let Some(pool) =
                loot::get()?.sweep_gear(&c.gear, c.monster, world, c.rolls * mult as usize, affinity)
            else {
                return Ok(Err(12));
            };
            let picks: Vec<_> = pool.into_iter().map(|(id, n)| (id, Some(n))).collect();
            match crate::economy::reserve_gear(tx, uid, &picks).await? {
                Ok(b) => items.extend(b),
                Err(code) => return Ok(Err(code)),
            }
        }
        for i in &mut items {
            i.pack_type = 2;
        }
        let data = pb::TreasureBoxData {
            index,
            box_id: template,
            state: 1,
            r#type: kind,
            rewards: items,
            ..Default::default()
        };
        chests::save_box(tx, uid, did, &data).await?;
        sqlx::query("UPDATE of_native_dungeon_chests SET visit=$4,multiplier=$5,paid=false WHERE uid=$1 AND did=$2 AND idx=$3").bind(uid).bind(i64::from(did)).bind(i64::from(index)).bind(i64::from(d.enter_times)).bind(mult as i32).execute(&mut **tx).await?;
        if fact(tx, uid, did, "box", index, 0).await? {
            if reward_kind == 4 {
                d.is_open_secret_box = true
            }
            frames.extend(track(tx, uid, d, stage, true).await?.1);
        }
        frames.extend(
            crate::economy::prayer::record(tx, uid, 119, &[], 1)
                .await?
                .into_iter()
                .map(|(id, b)| (id, 0, b)),
        );
        frames.push((
            2760,
            0,
            pb::DungeonOpenFinalBoxNotice {
                status: 1,
                dungeon_id: did,
            }
            .encode_to_vec(),
        ));
        Ok(Ok((
            pb::TreasureBoxOpenRsp {
                status: 1,
                items: data.rewards,
                ..Default::default()
            }
            .encode_to_vec(),
            frames,
        )))
    }
}
