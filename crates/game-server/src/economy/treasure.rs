use super::{invalid, Tx};
mod archaeology;
pub(super) use archaeology::illustrated_items;
#[cfg(test)]
pub(super) use archaeology::illustration_regression;
mod requests;
pub(crate) use requests::treasure_request;
use crate::proto::{item_info::Item, ItemDetail, ItemInfo, TreasureInstance};
use rand::{rngs::OsRng, seq::SliceRandom};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::OnceLock,
};

type Places = BTreeMap<u32, Vec<(u32, u32)>>;
static PLACES: OnceLock<Places> = OnceLock::new();
type Cells=BTreeMap<(u32,u32,u32),(f64,f64,f64)>;
static CELLS:OnceLock<Cells>=OnceLock::new();
fn rows<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v[k].as_array().map(Vec::as_slice).unwrap_or_default()
}
pub(super) fn load(root: &Path) -> Result<(), sqlx::Error> {
    archaeology::load(root)?;
    let data: Value =
        serde_json::from_slice(&std::fs::read(root.join("data/ScenesConfigAsset.json"))?)
            .map_err(|_| invalid("invalid gathering map"))?;
    let mut fields = Places::new();
    let mut cells=Cells::new();
    for scene in data["Scenes"]
        .as_array()
        .ok_or_else(|| invalid("missing gathering scenes"))?
    {
        let Some(id) = scene["ID"].as_u64().filter(|id| (1..=5).contains(id)) else {
            continue;
        };
        let mut points = BTreeSet::new();
        for region in rows(scene, "GatherPointSetInfo") {
            let origin=&region["MinStartPoint"];let size=region["CellSize"].as_f64().unwrap_or_default();
            for group in rows(region, "GatherPointSets") {
                let group_id = group["Index"].as_u64().unwrap_or(0) as u32;
                let anchor=&group["SetIndex"];let axis=|k:&str|origin[k].as_f64().unwrap_or_default()+anchor[k].as_f64().unwrap_or_default()*size;
                for point in rows(group, "LifeGatherPointers") {
                    if let Some(key) = point["Index"].as_u64().filter(|p| *p > 0) {
                        points.insert((group_id, key as u32));
                        cells.insert((id as u32,group_id,key as u32),(axis("x"),axis("z"),size));
                    }
                }
            }
        }
        if !points.is_empty() {
            fields.insert(id as u32, points.into_iter().collect());
        }
    }
    if !fields.contains_key(&1) {
        return Err(invalid("first field has no eligible treasure sites"));
    }
    CELLS.set(cells).map_err(|_|invalid("duplicate treasure cells"))?;
    PLACES
        .set(fields)
        .map_err(|_| invalid("duplicate gathering catalog"))
}
pub(super) async fn import(tx: &mut Tx<'_>, uid: i64, seed: &Value) -> Result<(), sqlx::Error> {
    for row in rows(seed,"archaeology_counts"){sqlx::query("INSERT INTO of_native_archaeology_counts VALUES($1,$2,$3)").bind(uid).bind(row[0].as_i64().ok_or_else(||invalid("invalid archived archaeology reward"))?).bind(row[1].as_i64().ok_or_else(||invalid("invalid archived archaeology count"))?).execute(&mut **tx).await?;}
    for key in rows(seed,"treasure_illustrations"){sqlx::query("INSERT INTO of_native_world_receipts VALUES($1,'treasure_illustration',$2) ON CONFLICT DO NOTHING").bind(uid).bind(key.as_str().ok_or_else(||invalid("invalid archived exhibit"))?).execute(&mut **tx).await?;}
    let Some(values) = seed.get("treasure_fields") else {
        return Ok(());
    };
    let mut bits = 0i32;
    for id in values
        .as_array()
        .ok_or_else(|| invalid("invalid visited treasure fields"))?
    {
        let id = id
            .as_u64()
            .filter(|n| (2..=5).contains(n))
            .ok_or_else(|| invalid("invalid visited field ID"))?;
        bits |= 1 << id;
    }
    if bits != 0 {
        sqlx::query(
            "UPDATE of_native_players SET treasure_fields=treasure_fields | $2 WHERE uid=$1",
        )
        .bind(uid)
        .bind(bits)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}
pub(super) fn roll(id: u32, key: u32, quality: u32, visits: i32) -> Result<ItemDetail, i32> {
    let fields = PLACES.get().ok_or(12)?;
    let allowed: Vec<_> = fields
        .keys()
        .copied()
        .filter(|s| *s == 1 || visits & (1 << s) != 0)
        .collect();
    let mut rng = OsRng;
    let scene = *allowed.choose(&mut rng).ok_or(12)?;
    let &(group, point) = fields[&scene].choose(&mut rng).ok_or(12)?;
    Ok(ItemDetail {
        extra_quality: quality,
        main_item: Some(ItemInfo {
            item_id: id,
            item_tag: 53,
            item: Some(Item::Treasure(TreasureInstance {
                item_id: id,
                instance_id: key,
                scene_id: scene,
                gather_point_index: group,
                life_gather_point_index: point,
            })),
            ..Default::default()
        }),
        ..Default::default()
    })
}
