use super::*;
pub(super) async fn save_box(tx: &mut Tx<'_>, uid: i64, did: u32, d: &pb::TreasureBoxData) -> Result<()> {
    sqlx::query("INSERT INTO of_native_dungeon_chests VALUES($1,$2,$3,$4,$5) ON CONFLICT(uid,did,idx) DO UPDATE SET data=excluded.data,refresh=excluded.refresh").bind(uid).bind(i64::from(did)).bind(i64::from(d.index)).bind(d.encode_to_vec()).bind(d.next_refresh_time).execute(&mut **tx).await?;
    Ok(())
}
pub(super) async fn handle(
    cfg: &Catalog,
    tx: &mut Tx<'_>,
    uid: i64,
    d: &mut pb::DungeonData,
    stage: &catalog::Stage,
    q: &Packet,
    level: u32,
    selected: u32,
) -> Result<bag::Outcome<(Vec<u8>, Frames)>> {
    let did = d.dungeon_id;
    let (index, kind, loc, pick) = if q.msg_id == 1745 {
        let v = pb::TreasureBoxOpenReq::decode(q.body.clone())?;
        (v.treasure_box_index, v.box_type, v.loc_type, None)
    } else {
        let v = pb::TreasureBoxPickupReq::decode(q.body.clone())?;
        (v.box_index, v.box_type, v.loc_type, Some(v.pick_index))
    };
    if loc != 1 || !matches!(kind, 0 | 1) {
        return Ok(Err(3));
    }
    if kind == 1 {
        return Ok(Err(841));
    }
    let Some(&(template, box_kind, reward_kind)) = stage.boxes.get(&index) else {
        return Ok(Err(841));
    };
    let old: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT data FROM of_native_dungeon_chests WHERE uid=$1 AND did=$2 AND idx=$3",
    )
    .bind(uid)
    .bind(i64::from(did))
    .bind(i64::from(index))
    .fetch_optional(&mut **tx)
    .await?;
    let saved = old
        .as_deref()
        .map(pb::TreasureBoxData::decode)
        .transpose()?;
    if stage.mission==7 {return cfg.material_box(tx,uid,d,stage,index,saved,pick,selected).await;}
    let mut frames = vec![];
    if let Some(pick) = pick {
        let Some(mut entry) = saved else {
            return Ok(Err(841));
        };
        let take = if pick == -1 {
            std::mem::take(&mut entry.rewards)
        } else if (1..=entry.rewards.len() as i32).contains(&pick) {
            vec![entry.rewards.remove(pick as usize - 1)]
        } else {
            return Ok(Err(3));
        };
        let (items, frames) = match bag::receive(tx, uid, &take).await? {
            Ok(v) => v,
            Err(code) => return Ok(Err(code)),
        };
        save_box(tx, uid, did, &entry).await?;
        return Ok(Ok((
            pb::TreasureBoxPickupRsp { status: 1, items }.encode_to_vec(),
            frames,
        )));
    }
    let now = stamp();
    let policy = loot::get()?;
    let duration = policy.refresh.get(&template).copied().unwrap_or(0);
    let mut entry = saved.filter(|b| {
        (b.next_refresh_time == 0 || b.next_refresh_time > now)
            && !(duration > 0 && b.next_refresh_time == 0 && b.rewards.is_empty())
    });
    if let Some(b) = entry.as_mut() {
        if duration > 0 && b.next_refresh_time == 0 {
            b.next_refresh_time = now + policy.refresh_duration(tx, uid, stage.scene, duration).await?;
            save_box(tx, uid, did, b).await?;
        }
    } else {
        let box_data = pb::TreasureBoxData {
            index,
            box_id: template,
            r#type: box_kind,
            state: 1,
            next_refresh_time: if duration > 0 {
                now + policy.refresh_duration(tx, uid, stage.scene, duration).await?
            } else {
                0
            },
            rewards: policy.roll(tx, uid, template, level, selected).await?,
            ..Default::default()
        };
        if fact(tx, uid, did, "box", index, 0).await? {
            if reward_kind == 4 {
                d.is_open_secret_box = true
            }
            let (_, f) = track(tx, uid, d, stage, true).await?;
            frames.extend(f)
        }
        save_box(tx, uid, did, &box_data).await?;
        frames.extend(
            crate::economy::prayer::record(tx, uid, 119, &[], 1)
                .await?
                .into_iter()
                .map(|(id, b)| (id, 0, b)),
        );
        entry = Some(box_data)
    }
    let b = entry.unwrap();
    Ok(Ok((
        pb::TreasureBoxOpenRsp {
            status: 1,
            items: b.rewards,
            next_refresh_time: b.next_refresh_time * 1000,
        }
        .encode_to_vec(),
        frames,
    )))
}
