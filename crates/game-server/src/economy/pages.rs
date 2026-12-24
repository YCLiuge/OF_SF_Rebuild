use super::{catalog, decode, seed, Frames};
use crate::proto::{
    item_info::Item, GetArmorReq, GetArmorRsp, GetPetReq, GetPetRsp, GetPosterReq, GetPosterRsp,
    GetWeaponReq, GetWeaponRsp, ItemDetail,
};
use prost::Message;
use sqlx::PgPool;

fn render<'a>(
    kind: u32,
    system: i32,
    start: u32,
    end: u32,
    items: impl Iterator<Item = &'a ItemDetail>,
) -> Result<Vec<u8>, sqlx::Error> {
    let cfg = catalog::get()?;
    let mut total = 0;
    let mut selected = Vec::new();
    let status = if end > 0 && start > end { 3 } else { 1 };
    if status == 1 {
        for detail in items {
            if kind == 1405 && !super::poster_compat::deliver(detail) {
                continue;
            }
            let Some(info) = detail.main_item.as_ref() else {
                continue;
            };
            if system != 0 && cfg.equipment_systems.get(&(kind, info.item_id)) != Some(&system) {
                continue;
            }
            let Some(item) = info.item.as_ref() else {
                continue;
            };
            if !matches!(
                (kind, item),
                (1401, Item::Weapon(_))
                    | (1403, Item::Armor(_))
                    | (1405, Item::Poster(_))
                    | (4539, Item::Pet(_))
            ) {
                continue;
            }
            if total >= start && (end == 0 || total < end) {
                selected.push(item);
            }
            total += 1;
        }
    }
    let end_index = start.min(total) + selected.len() as u32;
    Ok(match kind {
        1401 => GetWeaponRsp {
            status,
            total_num: total,
            end_index,
            weapons: selected
                .into_iter()
                .filter_map(|v| {
                    if let Item::Weapon(s) = v {
                        Some(s.clone())
                    } else {
                        None
                    }
                })
                .collect(),
        }
        .encode_to_vec(),
        1403 => GetArmorRsp {
            status,
            total_num: total,
            end_index,
            armors: selected
                .into_iter()
                .filter_map(|v| {
                    if let Item::Armor(s) = v {
                        Some(s.clone())
                    } else {
                        None
                    }
                })
                .collect(),
        }
        .encode_to_vec(),
        1405 => GetPosterRsp {
            status,
            total_num: total,
            end_index,
            posters: selected
                .into_iter()
                .filter_map(|v| {
                    if let Item::Poster(s) = v {
                        Some(s.clone())
                    } else {
                        None
                    }
                })
                .collect(),
        }
        .encode_to_vec(),
        _ => GetPetRsp {
            status,
            total_num: total,
            end_index,
            pets: selected
                .into_iter()
                .filter_map(|v| {
                    if let Item::Pet(s) = v {
                        Some(s.clone())
                    } else {
                        None
                    }
                })
                .collect(),
            ..Default::default()
        }
        .encode_to_vec(),
    })
}

pub(super) async fn read(
    pool: &PgPool,
    uid: i64,
    kind: u32,
    packet: u32,
    raw: &[u8],
) -> Result<Frames, sqlx::Error> {
    let (system, start, end) = match kind {
        1401 => {
            let q: GetWeaponReq = decode(raw)?;
            (q.weapon_system_type, q.start_index, q.end_index)
        }
        1403 => {
            let q: GetArmorReq = decode(raw)?;
            (q.weapon_system_type, q.start_index, q.end_index)
        }
        1405 => {
            let q: GetPosterReq = decode(raw)?;
            (0, q.start_index, q.end_index)
        }
        _ => {
            let q: GetPetReq = decode(raw)?;
            (0, q.start_index, q.end_index)
        }
    };
    let unchanged: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM of_native_econ_roots r WHERE uid=$1 AND version=$2
        AND NOT EXISTS(SELECT FROM of_native_econ_items x WHERE x.uid=r.uid AND x.instance)
        AND NOT EXISTS(SELECT FROM of_native_econ_removed d WHERE d.uid=r.uid AND d.instance))",
    )
    .bind(uid)
    .bind(seed::starter_version()?)
    .fetch_one(pool)
    .await?;
    let bytes = if unchanged {
        render(
            kind,
            system,
            start,
            end,
            seed::starter_instances().into_iter().flatten(),
        )?
    } else {
        let rows:Vec<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND instance ORDER BY item_key")
            .bind(uid).fetch_all(pool).await?;
        let parsed = rows
            .iter()
            .map(|r| decode::<ItemDetail>(r))
            .collect::<Result<Vec<_>, _>>()?;
        render(kind, system, start, end, parsed.iter())?
    };
    Ok(vec![(kind + 1, packet, bytes)])
}
