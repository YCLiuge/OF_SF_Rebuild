use super::*;
use std::collections::{BTreeMap, BTreeSet};

async fn owner_layout(tx: &mut Tx<'_>, owner: i64) -> Result<Vec<pb::FurnitureDetailsInfo>> {
    let rows: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT data FROM of_native_home_furniture WHERE room=$1 AND player=$1 ORDER BY fid",
    )
    .bind(owner)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .iter()
        .map(|b| pb::FurnitureDetailsInfo::decode(b.as_slice()))
        .collect::<Result<Vec<_>, _>>()?)
}
async fn read(
    tx: &mut Tx<'_>,
    owner: i64,
    slot: u32,
) -> Result<Option<Vec<pb::FurnitureDetailsInfo>>> {
    let raw:Option<Vec<u8>>=sqlx::query_scalar("SELECT layout FROM of_native_home_schemes WHERE owner=$1 AND slot=$2 AND layout IS NOT NULL").bind(owner).bind(slot as i32).fetch_optional(&mut **tx).await?;
    Ok(raw
        .map(|b| pb::GardenFurnitureBatchUpdateNotice::decode(b.as_slice()))
        .transpose()?
        .map(|b| b.new_furniture_list))
}
struct Replaced {
    status: i32,
    pack: Vec<pb::ItemDetail>,
    layout: pb::GardenFurnitureBatchUpdateNotice,
    removed: Vec<u32>,
    vacated: Vec<i64>,
    boards: Vec<i64>,
}
impl Replaced {
    fn new(status: i32) -> Self {
        Self {
            status,
            pack: vec![],
            removed: vec![],
            vacated: vec![],
            boards: vec![],
            layout: Default::default(),
        }
    }
}
impl Housing {
    pub(super) async fn schemes(
        &self,
        db: &PgPool,
        s: &Scene,
        p: &Peer,
        key: Key,
        packet: &Packet,
    ) -> Result<()> {
        let mut tx = Self::begin(db).await?;
        let uid = i64::from(p.player.uid);
        let own = key == (PLAZA, p.player.uid);
        let msg = packet.msg_id;
        let pid = packet.packet_id;
        if own {
            Self::db_gate(&mut tx, key.1).await?;
            Self::actor(&mut tx, p).await?;
        }
        match msg {
            2623 => {
                pb::GardenFurnitureSchemeReq::decode(packet.body.clone())?;
                let mut result = pb::GardenFurnitureSchemeRsp {
                    status: if own { 1 } else { 3 },
                    ..Default::default()
                };
                if own {
                    result.schemes.extend((0..3).map(|k| (k, String::new())));
                    let rows: Vec<(i32, String)> = sqlx::query_as(
                        "SELECT slot,name FROM of_native_home_schemes WHERE owner=$1",
                    )
                    .bind(uid)
                    .fetch_all(&mut *tx)
                    .await?;
                    result
                        .schemes
                        .extend(rows.into_iter().map(|(k, n)| (k as u32, n)));
                }
                Self::commit(tx).await?;
                send(p, 2624, pid, result)
            }
            2615 => {
                let slot = pb::GardenFurnitureSaveReq::decode(packet.body.clone())?.scheme_id;
                let valid = own && slot < 3;
                if valid {
                    let layout = pb::GardenFurnitureBatchUpdateNotice {
                        new_furniture_list: owner_layout(&mut tx, uid).await?,
                        ..Default::default()
                    };
                    sqlx::query("INSERT INTO of_native_home_schemes(owner,slot,layout) VALUES($1,$2,$3) ON CONFLICT(owner,slot) DO UPDATE SET layout=EXCLUDED.layout").bind(uid).bind(slot as i32).bind(layout.encode_to_vec()).execute(&mut *tx).await?;
                }
                Self::commit(tx).await?;
                send(
                    p,
                    2616,
                    pid,
                    pb::GardenFurnitureSaveRsp {
                        status: if valid { 1 } else { 3 },
                        scheme_id: slot,
                    },
                )
            }
            2621 => {
                let r = pb::GardenFurnitureSchemeSetNameReq::decode(packet.body.clone())?;
                let name = r.name.trim();
                let valid = own
                    && r.scheme_id < 3
                    && !name.is_empty()
                    && name.len() <= 128
                    && !name.chars().any(char::is_control);
                if valid {
                    sqlx::query("INSERT INTO of_native_home_schemes(owner,slot,name) VALUES($1,$2,$3) ON CONFLICT(owner,slot) DO UPDATE SET name=EXCLUDED.name").bind(uid).bind(r.scheme_id as i32).bind(name).execute(&mut *tx).await?;
                }
                Self::commit(tx).await?;
                send(
                    p,
                    2622,
                    pid,
                    pb::GardenFurnitureSchemeSetNameRsp {
                        status: if valid { 1 } else { 3 },
                        scheme_id: r.scheme_id,
                        name: if valid {
                            name.to_owned()
                        } else {
                            String::new()
                        },
                    },
                )
            }
            2619 => {
                let slot = pb::GardenSchemeFurnitureListReq::decode(packet.body.clone())?.scheme_id;
                let valid = own && slot < 3;
                let items = if valid {
                    read(&mut tx, uid, slot)
                        .await?
                        .unwrap_or_default()
                        .into_iter()
                        .map(|v| v.furniture_item_id)
                        .filter(|&item| p.furniture_view.allows(item))
                        .collect()
                } else {
                    Vec::new()
                };
                Self::commit(tx).await?;
                send(
                    p,
                    2620,
                    pid,
                    pb::GardenSchemeFurnitureListRsp {
                        status: if valid { 1 } else { 3 },
                        scheme_id: slot,
                        furniture_item_id: items,
                    },
                )
            }
            _ => {
                let (slot, target) = if msg == 2611 {
                    pb::GardenFurnitureRemoveAllReq::decode(packet.body.clone())?;
                    (0, own.then(Vec::new))
                } else {
                    let slot =
                        pb::GardenFurnitureApplySchemeReq::decode(packet.body.clone())?.scheme_id;
                    (
                        slot,
                        if own && slot < 3 {
                            read(&mut tx, uid, slot).await?
                        } else {
                            None
                        },
                    )
                };
                let result = if let Some(t) = target {
                    self.replace(&mut tx, uid, t).await?
                } else {
                    Replaced::new(3)
                };
                if result.status == 1 {
                    Self::commit(tx).await?;
                    for id in result.boards {
                        s.remove_board(key, id)
                    }
                    s.patch_garden(key, &result.vacated, |data| {
                        layout::scheme(data, &result.layout, &result.removed);
                    });
                    for id in result.removed {
                        s.publish_room(
                            key,
                            2628,
                            pb::GardenPlaceCharacterNotice {
                                status: 1,
                                remove_character_id: id,
                                ..Default::default()
                            }
                            .encode_to_vec()
                            .into(),
                            None,
                        )
                    }
                    // The layout is committed even if the owner's queue closes.
                    let delivered = if !result.pack.is_empty() {
                        send(
                            p,
                            1400,
                            0,
                            pb::PackNotice {
                                status: 1,
                                items: result.pack,
                                ..Default::default()
                            },
                        )
                    } else {
                        Ok(())
                    };
                    s.publish_layout(key, result.layout);
                    delivered?;
                } else {
                    tx.rollback().await?;
                }
                if msg == 2611 {
                    send(
                        p,
                        2612,
                        pid,
                        pb::GardenFurnitureRemoveAllRsp {
                            status: result.status,
                        },
                    )
                } else {
                    send(
                        p,
                        2618,
                        pid,
                        pb::GardenFurnitureApplySchemeRsp {
                            status: result.status,
                            scheme_id: slot,
                        },
                    )
                }
            }
        }
    }
    async fn replace(
        &self,
        tx: &mut Tx<'_>,
        uid: i64,
        mut target: Vec<pb::FurnitureDetailsInfo>,
    ) -> Result<Replaced> {
        let current = owner_layout(tx, uid).await?;
        let mut changes = BTreeMap::<u32, i64>::new();
        for d in &current {
            *changes.entry(d.furniture_item_id).or_default() += 1
        }
        let mut target_points = 0_i64;
        for d in &target {
            let Some(&points) = self.furniture.get(&d.furniture_item_id) else {
                return Ok(Replaced::new(12));
            };
            if furniture::absent(d.furniture_item_id) {
                return Ok(Replaced::new(12));
            }
            target_points += i64::from(points);
            *changes.entry(d.furniture_item_id).or_default() -= 1;
        }
        let capacity = self.home_capacity(tx, uid, uid).await?;
        let after = match capacity.replace(target.len() as i64, target_points) {
            Ok(after) => after,
            Err(status) => return Ok(Replaced::new(status as i32)),
        };
        let mut result = Replaced::new(1);
        for (&item, &diff) in &changes {
            if diff != 0 {
                let Some(value) = furniture::adjust(tx, uid, item, diff).await? else {
                    return Ok(Replaced::new(13));
                };
                if matches!(value.main_item.as_ref().and_then(|m|m.item.as_ref()),Some(pb::item_info::Item::BaseItem(b)) if b.num>i64::from(u32::MAX))
                {
                    return Ok(Replaced::new(902));
                }
                result.pack.push(value);
            }
        }
        sqlx::query("DELETE FROM of_native_home_furniture WHERE room=$1 AND player=$1")
            .bind(uid)
            .execute(&mut **tx)
            .await?;
        let taken:Vec<i64>=sqlx::query_scalar("SELECT fid FROM of_native_home_furniture WHERE room=$1 UNION ALL SELECT fid FROM of_native_home_hand").bind(uid).fetch_all(&mut **tx).await?;
        let mut blocked: HashSet<i64> = taken
            .into_iter()
            .chain(self.seats.fixed.home_ids())
            .collect();
        let reserved: BTreeSet<i64> = target
            .iter()
            .map(|t| t.furniture_id)
            .filter(|id| !blocked.contains(id))
            .collect();
        let mut alternatives = HashMap::<u32, Vec<i64>>::new();
        for d in &current {
            if !reserved.contains(&d.furniture_id) && !blocked.contains(&d.furniture_id) {
                alternatives
                    .entry(d.furniture_item_id)
                    .or_default()
                    .push(d.furniture_id)
            }
        }
        for d in &mut target {
            if d.furniture_id <= 0 || blocked.contains(&d.furniture_id) {
                let alt = alternatives.entry(d.furniture_item_id).or_default();
                while alt.last().is_some_and(|id| blocked.contains(id)) {
                    alt.pop();
                }
                d.furniture_id = if let Some(id) = alt.pop() {
                    id
                } else {
                    loop {
                        let id = furniture::next(tx, uid).await?;
                        if !blocked.contains(&id) && !reserved.contains(&id) {
                            break id;
                        }
                    }
                };
            }
            blocked.insert(d.furniture_id);
        }
        let by_id: HashMap<_, _> = target.iter().map(|v| (v.furniture_id, v)).collect();
        let removed_item = |v: &&pb::FurnitureDetailsInfo| {
            by_id
                .get(&v.furniture_id)
                .is_none_or(|new| new.furniture_item_id != v.furniture_item_id)
        };
        let removed: Vec<i64> = current
            .iter()
            .filter(removed_item)
            .map(|v| v.furniture_id)
            .collect();
        result.boards = current
            .iter()
            .filter(|v| v.furniture_item_id == 5044010 && removed_item(v))
            .map(|v| v.furniture_id)
            .collect();
        // Match a single placement: moving a chair also ends the live ride.
        // Stored residents and boards stay with an unchanged item identity.
        result.vacated = current
            .iter()
            .filter(|v| by_id.get(&v.furniture_id) != Some(v))
            .flat_map(|v| self.seats.handles(v.furniture_id, v.furniture_item_id))
            .collect();
        result.removed=sqlx::query_scalar::<_,i64>("DELETE FROM of_native_home_residents WHERE owner=$1 AND fid=ANY($2) RETURNING character").bind(uid).bind(removed).fetch_all(&mut **tx).await?.into_iter().map(|id|id as u32).collect();
        sqlx::query("INSERT INTO of_native_home_furniture SELECT $1,fid,$1,item,points,data FROM unnest($2::bigint[],$3::bigint[],$4::int[],$5::bytea[]) layout(fid,item,points,data)")
            .bind(uid).bind(target.iter().map(|v|v.furniture_id).collect::<Vec<_>>()).bind(target.iter().map(|v|i64::from(v.furniture_item_id)).collect::<Vec<_>>())
            .bind(target.iter().map(|v|self.furniture[&v.furniture_item_id]).collect::<Vec<_>>()).bind(target.iter().map(Message::encode_to_vec).collect::<Vec<_>>()).execute(&mut **tx).await?;
        let reserved = furniture::occupied(tx, uid).await?;
        add_reserved(&mut result.pack, &reserved);
        result.layout = pb::GardenFurnitureBatchUpdateNotice {
            status: 1,
            player_id: uid as u32,
            furniture_point_num: u32::try_from(after).unwrap_or(u32::MAX),
            new_furniture_list: target,
        };
        Ok(result)
    }
}
