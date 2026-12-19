use super::*;
pub(super) async fn advance_opened(tx: &mut Tx<'_>, p: &Peer, out: &mut Frames) -> Result<()> {
    let uid = i64::from(p.player.uid);
    let paid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_goal_claims WHERE uid=$1 AND system='area_first_unlock' AND key=1001)").bind(uid).fetch_one(&mut **tx).await?;
    let area: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT payload FROM of_native_region_devices WHERE uid=$1 AND scene=1 AND area=1001",
    )
    .bind(uid)
    .fetch_optional(&mut **tx)
    .await?;
    let open = area
        .as_deref()
        .map(pb::AreaData::decode)
        .transpose()?
        .is_some_and(|a| a.area_state == 1);
    if paid || open {
        checked(tx, p, 100023, 11000231, out).await?;
    }
    Ok(())
}
pub(in crate::story::directory) async fn device(
    mut tx: Tx<'_>,
    scene: &Scene,
    p: &Peer,
    req: &Packet,
) -> Result<bool> {
    let uid = i64::from(p.player.uid);
    let id = pb::AreaUnlockReq::decode(req.body.clone())?.area_id;
    let open = req.msg_id == 1903;
    let map = scene
        .location(p)
        .context("missing device owner location")?
        .0;
    let mut rsp = pb::AreaUnlockRsp {
        status: 3,
        area: None,
    };
    let mut frames = vec![];
    let mut remember = None;
    if scene.dungeon(p).is_none() && cfg().areas.contains(&(map, id)) && map != 100 {
        let saved: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT payload FROM of_native_region_devices WHERE uid=$1 AND scene=$2 AND area=$3",
        )
        .bind(uid)
        .bind(i64::from(map))
        .bind(i64::from(id))
        .fetch_optional(&mut *tx)
        .await?;
        let plaza = map == 1 && id == 1001;
        if saved.is_none() && !open && !plaza {
            rsp.status = 1420
        } else {
            let mut area = match saved {
                Some(v) => pb::AreaData::decode(v.as_slice())?,
                None => pb::AreaData {
                    area_id: id,
                    ..Default::default()
                },
            };
            let already = area.area_state == 1;
            area.items.clear();
            area.level = area.level.max(1);
            area.area_state = i32::from(open);
            sqlx::query("INSERT INTO of_native_region_devices VALUES($1,$2,$3,$4) ON CONFLICT(uid,scene,area) DO UPDATE SET payload=excluded.payload WHERE of_native_region_devices.payload<>excluded.payload")
                .bind(uid).bind(i64::from(map)).bind(i64::from(id)).bind(area.encode_to_vec()).execute(&mut *tx).await?;
            remember = Some(area.clone());
            if plaza && (already || open) {
                let first=sqlx::query("INSERT INTO of_native_goal_claims VALUES($1,'area_first_unlock',$2) ON CONFLICT DO NOTHING").bind(uid).bind(i64::from(id)).execute(&mut *tx).await?.rows_affected()>0;
                if first && open && !already {
                    let amounts = [(1, 300), (102, 10), (101, 1000)];
                    let (_, updates) = economy::story_grant(&mut tx, uid, &amounts, false).await?;
                    frames.extend(updates);
                    area.items
                        .extend(amounts.map(|(item_id, num)| pb::BaseItem { item_id, num }));
                }
            }
            if (map, id, area.level) == (1, 1006, 4) {
                area.items.extend(
                    [(102, 10), (192, 10), (1, 300)]
                        .map(|(item_id, num)| pb::BaseItem { item_id, num }),
                );
            }
            if open {
                super::super::regions::marker(&mut tx, p, map, 12, id, &mut frames).await?;
                if plaza {
                    advance_opened(&mut tx, p, &mut frames).await?;
                }
            }
            rsp = pb::AreaUnlockRsp {
                status: 1,
                area: Some(area),
            };
        }
    }
    tx.commit().await?;
    if let Some(a) = remember {
        p.region_devices.lock().unwrap().insert((map, id), a);
    }
    frames.push(native(req.msg_id + 1, req.packet_id, rsp));
    send(p, frames)?;
    Ok(true)
}
