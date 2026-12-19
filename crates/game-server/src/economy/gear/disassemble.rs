use super::*;

pub(super) async fn apply(
    tx: &mut Tx<'_>,
    uid: i64,
    fresh: bool,
    q: pb::EquipDisassembleReq,
) -> Result<ResultFrame, sqlx::Error> {
    let fail = |code| ResultFrame::new(code, pb::EquipDisassembleRsp::default());
    let count = q.weapon_ids.len() + q.armor_ids.len();
    if !(1..=256).contains(&count) {
        return Ok(fail(3));
    }
    let selected: BTreeSet<_> = q.weapon_ids.iter().chain(&q.armor_ids).copied().collect();
    if selected.len() != count {
        return Ok(fail(3));
    }
    let actors = roster(tx, uid, fresh).await?;
    if actors
        .values()
        .flat_map(|a| &a.equipment_presets)
        .flat_map(slots)
        .any(|(id, kind)| kind != 5 && selected.contains(&id))
    {
        return Ok(fail(3));
    }
    let bag = items(tx, uid, true, &selected).await?;
    let rules = equipment::get()?;
    let mut materials = BTreeMap::new();
    for (weapon, ids) in [(true, &q.weapon_ids), (false, &q.armor_ids)] {
        for id in ids {
            let Some((item, _, _)) = bag.get(id).and_then(kind) else {
                return Ok(fail(3));
            };
            let (template, level, index) = match item {
                Item::Weapon(w)
                    if weapon && w.wearer_id == 0 && !w.is_lock && w.inscription1 == 0 =>
                {
                    (w.weapon_id, w.level, w.property_index)
                }
                Item::Armor(a) if !weapon && a.wearer_id == 0 && !a.is_lock => {
                    (a.armor_id, a.level, a.property_index)
                }
                _ => return Ok(fail(3)),
            };
            if let Err(code) = rules.salvage(weapon, template, level, index, &mut materials) {
                return Ok(fail(code));
            }
        }
    }
    let mut response = pb::EquipDisassembleRsp {
        weapon_ids: q.weapon_ids,
        armor_ids: q.armor_ids,
        ..Default::default()
    };
    let mut frames = Vec::new();
    if !materials.is_empty() {
        match crate::economy::admin_rewards(tx, uid, &materials.into_iter().collect::<Vec<_>>())
            .await?
        {
            Ok((rewards, notices)) => {
                response.items = rewards;
                frames.extend(notices.into_iter().map(|(id, _, body)| (id, body)));
            }
            Err(code) => return Ok(fail(code)),
        }
    }
    let ids: Vec<_> = selected.into_iter().map(i64::from).collect();
    sqlx::query("WITH removed AS (DELETE FROM of_native_econ_items WHERE uid=$1 AND instance AND item_key=ANY($2)) INSERT INTO of_native_econ_removed(uid,instance,item_key) SELECT $1,true,unnest($2::bigint[]) ON CONFLICT DO NOTHING")
        .bind(uid).bind(ids).execute(&mut **tx).await?;
    frames.extend(crate::economy::prayer::record(tx, uid, 124, &[], 1).await?);
    for (trigger, event) in [
        (!response.weapon_ids.is_empty(), 150),
        (!response.armor_ids.is_empty(), 148),
    ] {
        if trigger {
            frames.extend(
                crate::progress::increment(tx, uid, event, crate::progress::Audience::Newcomer)
                    .await?,
            );
        }
    }
    let mut result = ResultFrame::new(1, response);
    result.notices = frames;
    Ok(result)
}
