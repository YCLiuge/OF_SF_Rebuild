use super::{Inventory, Map, Recruitment};
use crate::economy::{decode, equipment, invalid, seed, Tx};
use crate::proto::{
    item_info::Item, Character, ItemDetail, ItemInfo, Outfit, OutfitDyeScheme, WeaponInstance,
};
use prost::Message;
use std::collections::BTreeSet;

// The original client stores these template numbers as UUIDs on old saves.
// Each tuple is (starter weapon template, accepted native weapon type).
const TOOLS: [(u32, u32); 6] = [
    (1004001, 7),
    (1002001, 5),
    (1005001, 8),
    (1003001, 6),
    (1001001, 4),
    (1006001, 18),
];

fn weapon(d: &ItemDetail) -> Option<&WeaponInstance> {
    match d.main_item.as_ref()?.item.as_ref()? {
        Item::Weapon(w) => Some(w),
        _ => None,
    }
}
fn weapon_mut(d: &mut ItemDetail) -> Result<&mut WeaponInstance, i32> {
    match d.main_item.as_mut().and_then(|m| m.item.as_mut()) {
        Some(Item::Weapon(w)) => Ok(w),
        _ => Err(12),
    }
}

struct Issued {
    actor: Character,
    weapon: ItemDetail,
    tools: Vec<ItemDetail>,
    outfits: Vec<ItemDetail>,
}

fn issue(
    mut actor: Character,
    gear: &equipment::Catalog,
    high: &mut i64,
    occupied: &Map<Option<u32>>,
    first: &Map<u32>,
    missing: &[u32],
    wear: u32,
) -> Result<Issued, i32> {
    let preset = actor.equipment_presets.first_mut().ok_or(12)?;
    let template = seed::starter_instances()
        .ok_or(12)?
        .filter_map(weapon)
        .find(|w| w.instance_id == preset.weapon && w.wearer_id == actor.character_id)
        .ok_or(12)?
        .weapon_id;
    preset.weapon = equipment::next_id(high)?;
    let mut equipped = gear.roll(template, preset.weapon, Some(1))?;
    weapon_mut(&mut equipped)?.wearer_id = actor.character_id;
    let before_tools = *high;
    let mut tools = Vec::new();
    let mut slots = [0u32; 6];
    for (i, (template, kind)) in TOOLS.iter().copied().enumerate() {
        slots[i] = if occupied
            .get(&template)
            .copied()
            .flatten()
            .and_then(|w| gear.weapon_kind(w))
            == Some(kind)
        {
            template
        } else if let Some(existing) = first.get(&template) {
            *existing
        } else {
            // Native make_item consumes the regular allocator even when the
            // old-save reserved UUID can subsequently be used.
            let ordinary = equipment::next_id(high)?;
            let key = if !occupied.contains_key(&template) && before_tools < i64::from(template) {
                template
            } else {
                ordinary
            };
            let mut tool = gear.roll(template, key, None)?;
            if template == 1006001 {
                let rod = weapon_mut(&mut tool)?;
                rod.durability = rod.durability.saturating_sub(wear);
            }
            tools.push(tool);
            key
        };
    }
    let look = actor.character_appearance.as_mut().ok_or(12)?;
    [
        look.insect_net_instance_id,
        look.logging_axe_instance_id,
        look.water_bottle_instance_id,
        look.mining_hammer_instance_id,
        look.collection_gloves_instance_id,
        look.fishing_rod_instance_id,
    ] = slots;
    let outfits = missing
        .iter()
        .copied()
        .map(|id| ItemDetail {
            main_item: Some(ItemInfo {
                item_id: id,
                item_tag: 21,
                item: Some(Item::Outfit(Outfit {
                    outfit_id: id,
                    dye_schemes: vec![OutfitDyeScheme {
                        is_un_lock: true,
                        ..Default::default()
                    }],
                })),
                ..Default::default()
            }),
            ..Default::default()
        })
        .collect();
    Ok(Issued {
        actor,
        weapon: equipped,
        tools,
        outfits,
    })
}

pub(super) async fn grant(
    tx: &mut Tx<'_>,
    uid: i64,
    rules: &Recruitment,
    bag: &mut Inventory<'_>,
    id: u32,
    random: bool,
) -> Result<Result<ItemDetail, i32>, sqlx::Error> {
    let template = if id == crate::profile::roster::EXPLORER {
        crate::profile::roster::EXPLORER_FALLBACK
    } else {
        id
    };
    let blueprint = rules
        .roster
        .get(&template)
        .ok_or_else(|| invalid("missing native actor blueprint"))?;
    let outfit = blueprint
        .outfit_presets
        .first()
        .ok_or_else(|| invalid("missing native outfit preset"))?;
    let outfits = [outfit.hat, outfit.hair, outfit.clothes, outfit.ornament];
    let present:Vec<i64> = sqlx::query_scalar("SELECT item_key FROM of_native_econ_inventory WHERE uid=$1 AND NOT instance AND item_key=ANY($2)")
        .bind(uid).bind(outfits.map(i64::from).as_slice()).fetch_all(&mut **tx).await?;
    let mut seen: BTreeSet<u32> = present.into_iter().map(|k| k as u32).collect();
    let missing: Vec<_> = outfits
        .into_iter()
        .filter(|id| *id != 0 && seen.insert(*id))
        .collect();
    let rows:Vec<(i64,Vec<u8>)> = sqlx::query_as("SELECT item_key,payload FROM of_native_econ_inventory WHERE uid=$1 AND instance ORDER BY item_key")
        .bind(uid).fetch_all(&mut **tx).await?;
    let mut occupied = Map::new();
    let mut first = Map::new();
    for (key, raw) in rows {
        let d = decode::<ItemDetail>(&raw)?;
        let template = weapon(&d).map(|w| w.weapon_id);
        if let Some(template) = template {
            first.entry(template).or_insert(key as u32);
        }
        if TOOLS
            .iter()
            .any(|(reserved, _)| i64::from(*reserved) == key)
        {
            occupied.insert(key as u32, template);
        }
    }
    let wear: Option<i64> =
        sqlx::query_scalar("SELECT legacy_wear FROM of_native_econ_tool_wear WHERE uid=$1")
            .bind(uid)
            .fetch_optional(&mut **tx)
            .await?;
    let mut out = match issue(
        blueprint.clone(),
        equipment::get()?,
        &mut bag.high,
        &occupied,
        &first,
        &missing,
        wear.unwrap_or(0).clamp(0, i64::from(u32::MAX)) as u32,
    ) {
        Ok(out) => out,
        Err(code) => return Ok(Err(code)),
    };
    if id != template {
        // The blueprint supplies defaults only. The allocator already issued
        // a fresh weapon, so Fei's own instances and loadouts stay untouched.
        out.actor.character_id = id;
        weapon_mut(&mut out.weapon).map_err(|_| invalid("invalid explorer weapon"))?.wearer_id = id;
    }
    let quality = bag.cfg.items[&id].quality;
    let mut result = ItemDetail {
        extra_quality: quality,
        main_item: Some(ItemInfo {
            item_id: id,
            item_tag: 7,
            is_new: true,
            item: Some(Item::Character(out.actor.clone())),
            ..Default::default()
        }),
        ..Default::default()
    };
    bag.notices.extend(out.tools.iter().cloned());
    bag.notices.push(result.clone());
    bag.notices.push(out.weapon.clone());
    bag.notices.extend(out.outfits.iter().cloned());
    if random && matches!(quality, 3 | 4) {
        match bag.change(107, if quality == 3 { 500 } else { 1500 }) {
            Ok(extra) => result.extras.push(extra),
            Err(code) => return Ok(Err(code)),
        }
    }
    let mut keys = Vec::new();
    let mut kinds = Vec::new();
    let mut bytes = Vec::new();
    for d in std::iter::once(&out.weapon)
        .chain(out.tools.iter())
        .chain(out.outfits.iter())
    {
        let template = d
            .main_item
            .as_ref()
            .ok_or_else(|| invalid("missing new actor item"))?
            .item_id;
        keys.push(i64::from(weapon(d).map_or(template, |w| w.instance_id)));
        kinds.push(weapon(d).is_some());
        bytes.push(d.encode_to_vec());
        bag.new_owned.insert(template);
    }
    sqlx::query("INSERT INTO of_native_econ_items(uid,item_key,instance,payload) SELECT $1,* FROM unnest($2::bigint[],$3::boolean[],$4::bytea[]) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=EXCLUDED.payload")
        .bind(uid).bind(keys).bind(kinds).bind(bytes).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO of_native_econ_characters(uid,character_id,payload) VALUES($1,$2,$3)")
        .bind(uid)
        .bind(i64::from(id))
        .bind(out.actor.encode_to_vec())
        .execute(&mut **tx)
        .await?;
    bag.new_owned.insert(id);
    bag.roster.insert(id, out.actor);
    Ok(Ok(result))
}
