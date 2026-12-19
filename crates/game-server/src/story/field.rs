use super::*;

pub(super) async fn migrate(db: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::query(
        "ALTER TABLE of_native_intro ADD COLUMN IF NOT EXISTS overlay bytea NOT NULL DEFAULT ''",
    )
    .execute(db)
    .await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS of_native_intro_boxes(
        uid bigint NOT NULL REFERENCES of_native_players(uid) ON DELETE CASCADE,idx bigint NOT NULL,
        template int NOT NULL,opened bool NOT NULL DEFAULT false,claimed bool NOT NULL DEFAULT false,
        PRIMARY KEY(uid,idx))").execute(db).await?;
    sqlx::query("CREATE UNIQUE INDEX IF NOT EXISTS of_native_intro_box_pending ON of_native_intro_boxes(uid,template) WHERE NOT claimed").execute(db).await?;
    Ok(())
}
fn loot(template: u32) -> Option<(u32, i64)> {
    Some(match template {
        30001 => (101, 10),
        30002 => (102, 10),
        3001 => (101, 100),
        3002 => (101, 1000),
        _ => return None,
    })
}
fn display(template: u32) -> Option<pb::ItemDetail> {
    let (id, num) = loot(template)?;
    Some(pb::ItemDetail {
        pack_type: 2,
        extra_quality: if id == 102 { 3 } else { 0 },
        main_item: Some(pb::ItemInfo {
            item_id: id,
            item_tag: 9,
            item: Some(pb::item_info::Item::BaseItem(pb::BaseItem {
                item_id: id,
                num,
            })),
            ..Default::default()
        }),
        ..Default::default()
    })
}
enum Event {
    Crystal(u32),
    Mob(pb::MonsterDeadReq),
    Spawn(u32),
    Open(pb::TreasureBoxOpenReq),
    Pick(pb::TreasureBoxPickupReq),
}
impl Event {
    fn parse(p: &Packet) -> Result<Option<Self>, prost::DecodeError> {
        let b = p.body.clone();
        Ok(match p.msg_id {
            1741 => {
                let id = pb::CollectingReq::decode(b)?.item_id;
                matches!(id, 10800001 | 10800002).then_some(Self::Crystal(id))
            }
            1851 => Some(Self::Mob(pb::MonsterDeadReq::decode(b)?)),
            1451 => {
                let q = pb::GamePlayRewardReq::decode(b)?;
                match q.reward_id {
                    1001 => Some(Self::Spawn(3001)),
                    1002 => Some(Self::Spawn(3002)),
                    _ => None,
                }
            }
            1745 => Some(Self::Open(pb::TreasureBoxOpenReq::decode(b)?)),
            1747 => Some(Self::Pick(pb::TreasureBoxPickupReq::decode(b)?)),
            _ => None,
        })
    }
}
pub(super) async fn handle(
    db: &PgPool,
    scene: &Scene,
    p: &Peer,
    packet: &Packet,
) -> anyhow::Result<bool> {
    if !matches!(packet.msg_id, 1741 | 1851 | 1451 | 1745 | 1747)
        || !scene.location(p).is_some_and(|k| k.0 == 100)
    {
        return Ok(false);
    }
    let Some(event) = Event::parse(packet)? else {
        return Ok(false);
    };
    let pid = packet.packet_id;
    if let Event::Mob(m) = event {
        let ok = m.monster_index == 0 && matches!(m.monster_id, 1206 | 1022);
        send(
            p,
            vec![native(
                1852,
                pid,
                pb::MonsterDeadRsp {
                    status: if ok { 1 } else { 3 },
                    monster_index: 0,
                    drop_item: None,
                },
            )],
        )?;
        return Ok(true);
    }
    let uid = i64::from(p.player.uid);
    let (mut tx, _) = lock(db, p).await?;
    let raw: Vec<u8> = sqlx::query_scalar("SELECT overlay FROM of_native_intro WHERE uid=$1")
        .bind(uid)
        .fetch_one(&mut *tx)
        .await?;
    let mut overlay = pb::SceneData::decode(raw.as_slice())?;
    let mut dirty = false;
    let mut frames = Vec::new();
    match event {
        Event::Mob(_) => unreachable!(),
        Event::Crystal(id) => {
            let mut rsp = pb::CollectingRsp {
                status: pb::StatusCode::AlreadyCollected as i32,
                ..Default::default()
            };
            if overlay.collections.is_empty() {
                overlay.collections.push(pb::CollectionData {
                    r#type: 8,
                    level: 1,
                    ..Default::default()
                });
            }
            let group = overlay
                .collections
                .iter_mut()
                .find(|g| g.r#type == 8)
                .ok_or_else(|| anyhow::anyhow!("invalid intro collection group"))?;
            if let std::collections::hash_map::Entry::Vacant(v) = group.item_map.entry(id) {
                let item = pb::PbCollectionRewardData {
                    item_id: id,
                    status: 1,
                };
                v.insert(item);
                group.level = 1 + group.item_map.len() as u32;
                group.exp = 0;
                dirty = true;
                let (items, mut updates) =
                    economy::story_grant(&mut tx, uid, &[(103, 1)], false).await?;
                frames.append(&mut updates);
                rsp.status = 1;
                rsp.items = items;
                rsp.collections.push(pb::CollectionData {
                    r#type: 8,
                    level: group.level,
                    exp: 0,
                    item_map: std::collections::HashMap::from([(id, item)]),
                });
            }
            frames.push(native(1742, pid, rsp));
        }
        Event::Spawn(template) => {
            let pending=sqlx::query_scalar::<_,i64>("SELECT idx FROM of_native_intro_boxes WHERE uid=$1 AND template=$2 AND NOT claimed")
                .bind(uid).bind(template as i32).fetch_optional(&mut *tx).await?;
            let idx = if let Some(idx) = pending {
                idx
            } else {
                sqlx::query_scalar("INSERT INTO of_native_intro_boxes(uid,idx,template) SELECT $1,coalesce(max(idx),0)+1,$2 FROM of_native_intro_boxes WHERE uid=$1 RETURNING idx")
                    .bind(uid).bind(template as i32).fetch_one(&mut *tx).await?
            };
            frames.push(native(
                1452,
                pid,
                pb::GamePlayRewardRsp {
                    status: 1,
                    dynamic_treasure_box_info: Some(pb::DynamicTreasureBoxBaseData {
                        box_id: template,
                        index: u32::try_from(idx)?,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ));
        }
        Event::Open(q) => {
            let mut rsp = pb::TreasureBoxOpenRsp {
                status: 3,
                ..Default::default()
            };
            if q.loc_type == 0 && q.box_type == 0 {
                if q.treasure_box_index <= 1 {
                    let id = 30001 + q.treasure_box_index;
                    let pos = if let Some(pos) = overlay
                        .treasure_boxes
                        .iter()
                        .position(|b| b.index == q.treasure_box_index)
                    {
                        pos
                    } else {
                        overlay.treasure_boxes.push(pb::TreasureBoxData {
                            index: q.treasure_box_index,
                            box_id: id,
                            r#type: 1,
                            state: 1,
                            rewards: vec![display(id).unwrap()],
                            ..Default::default()
                        });
                        dirty = true;
                        overlay.treasure_boxes.len() - 1
                    };
                    rsp.status = 1;
                    rsp.items.clone_from(&overlay.treasure_boxes[pos].rewards);
                } else {
                    rsp.status = 841
                }
            } else if q.loc_type == 0 && q.box_type == 1 {
                let row:Option<(i32,bool)>=sqlx::query_as("UPDATE of_native_intro_boxes SET opened=true WHERE uid=$1 AND idx=$2 RETURNING template,claimed")
                    .bind(uid).bind(i64::from(q.treasure_box_index)).fetch_optional(&mut *tx).await?;
                rsp.status = if row.is_some() { 1 } else { 841 };
                if let Some((id, false)) = row {
                    rsp.items.extend(display(id as u32))
                }
            }
            frames.push(native(1746, pid, rsp));
        }
        Event::Pick(q) => {
            let mut rsp = pb::TreasureBoxPickupRsp {
                status: 3,
                ..Default::default()
            };
            let mut award = None;
            if q.loc_type == 0 && matches!(q.box_type, 0 | 1) {
                let state = if q.box_type == 0 {
                    overlay
                        .treasure_boxes
                        .iter()
                        .find(|r| r.index == q.box_index)
                        .map(|r| (r.box_id, !r.rewards.is_empty()))
                } else {
                    sqlx::query_as::<_,(i32,bool)>("SELECT template,NOT claimed FROM of_native_intro_boxes WHERE uid=$1 AND idx=$2 AND opened")
                        .bind(uid).bind(i64::from(q.box_index)).fetch_optional(&mut *tx).await?.map(|(id,open)|(id as u32,open))
                };
                rsp.status = match state {
                    None => 841,
                    Some((_, false)) if q.pick_index == -1 => 1,
                    Some((template, true)) if matches!(q.pick_index, -1 | 1) => {
                        award = loot(template);
                        1
                    }
                    _ => 3,
                };
            }
            if let Some(amount) = award {
                let (items, mut updates) =
                    economy::story_grant(&mut tx, uid, &[amount], false).await?;
                frames.append(&mut updates);
                rsp.items = items;
                if q.box_type == 0 {
                    overlay
                        .treasure_boxes
                        .iter_mut()
                        .find(|r| r.index == q.box_index)
                        .unwrap()
                        .rewards
                        .clear();
                    dirty = true;
                } else {
                    sqlx::query(
                        "UPDATE of_native_intro_boxes SET claimed=true WHERE uid=$1 AND idx=$2",
                    )
                    .bind(uid)
                    .bind(i64::from(q.box_index))
                    .execute(&mut *tx)
                    .await?;
                }
            }
            frames.push(native(1748, pid, rsp));
        }
    }
    if dirty {
        sqlx::query("UPDATE of_native_intro SET overlay=$2 WHERE uid=$1")
            .bind(uid)
            .bind(overlay.encode_to_vec())
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    if dirty {
        scene.remember_intro_overlay(p, overlay)?
    }
    send(p, frames)?;
    Ok(true)
}
