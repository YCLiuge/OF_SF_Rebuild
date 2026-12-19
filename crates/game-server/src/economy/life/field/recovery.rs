use super::*;

/// Reconstruct the lower bounds proved by national map markers and saved collection packets.
/// Only count unique item IDs. Ambiguous records can still prove a global achievement.
pub(crate) async fn recover_personal(tx: &mut Tx<'_>, uid: i64) -> Result<(), sqlx::Error> {
    let a = atlas()?;
    let mut found = Map::<u32, (u32, u32)>::new();
    let markers: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT scene,kind,point FROM of_native_map_markers WHERE uid=$1 ORDER BY scene,kind,point",
    )
    .bind(uid)
    .fetch_all(&mut **tx)
    .await?;
    for (scene, group, item) in markers {
        let kind = match group {
            1 => 2,
            3 => 8,
            5 => 6,
            6 => 1,
            7 => 3,
            8 => 4,
            9 => 5,
            _ => continue,
        };
        if a.items
            .get(&(item as u32))
            .is_some_and(|c| c.kind == kind && c.maps.contains(&(scene as u32)))
        {
            found.insert(item as u32, (kind, scene as u32));
        }
    }
    let rows:Vec<(i64,i32,Vec<u8>,Option<i64>)>=sqlx::query_as("SELECT c.item,c.kind,c.payload,o.scene FROM of_native_world_collections c LEFT JOIN of_native_collection_origin o USING(uid,item) WHERE c.uid=$1").bind(uid).fetch_all(&mut **tx).await?;
    for (item, kind, raw, source) in rows {
        let id = item as u32;
        let Some(c) = a.items.get(&id).filter(|c| c.kind == kind as u32) else {
            continue;
        };
        let data = pb::PbCollectionRewardData::decode(raw.as_slice())
            .map_err(|e| invalid(&e.to_string()))?;
        if data.item_id != id || matches!(kind, 8 | 9) && data.status != 1 {
            continue;
        }
        let map = source.unwrap_or_else(|| match c.maps.as_slice() {
            [] => i64::from(region(id)),
            [s] => i64::from(*s),
            _ => 0,
        });
        if let Ok(map) = u32::try_from(map) {
            found.insert(id, (c.kind, map));
        }
    }
    let mut scopes = Map::<(u32, u32), i64>::new();
    let mut goals = Map::<u32, i64>::new();
    for (id, (kind, scene)) in found {
        for &(key, _) in a.exact.get(&id).into_iter().flatten() {
            goals.insert(key, 1);
        }
        for map in std::iter::once(0).chain((scene != 0).then_some(scene)) {
            if conditions(kind)
                .iter()
                .any(|condition| a.goals.contains_key(&(*condition, map)))
            {
                *scopes.entry((map, kind)).or_default() += 1;
            }
        }
    }
    let (mut scenes, mut kinds, mut counts) = (vec![], vec![], vec![]);
    for ((s, k), n) in scopes {
        scenes.push(i64::from(s));
        kinds.push(i64::from(k));
        counts.push(n);
    }
    let totals:Vec<(i64,i64,i64)>=sqlx::query_as("INSERT INTO of_native_field_counters AS c SELECT $1,s,'collection_count',k,n FROM unnest($2::bigint[],$3::bigint[],$4::bigint[]) q(s,k,n) ON CONFLICT(uid,scene,kind,point) DO UPDATE SET count=greatest(c.count,excluded.count) RETURNING scene,point,count").bind(uid).bind(scenes).bind(kinds).bind(counts).fetch_all(&mut **tx).await?;
    for (s, k, n) in totals {
        for condition in conditions(k as u32) {
            for &(id, target) in a.goals.get(&(*condition, s as u32)).into_iter().flatten() {
                let count = goals.entry(id).or_default();
                *count = (*count).max(n.min(i64::from(target)));
            }
        }
    }
    let (keys, counts): (Vec<_>, Vec<_>) =
        goals.into_iter().map(|(id, n)| (i64::from(id), n)).unzip();
    sqlx::query("INSERT INTO of_native_econ_achievements AS a SELECT $1,* FROM unnest($2::bigint[],$3::bigint[]) ON CONFLICT(uid,achievement) DO UPDATE SET count=greatest(a.count,excluded.count)").bind(uid).bind(keys).bind(counts).execute(&mut **tx).await?;
    Ok(())
}
