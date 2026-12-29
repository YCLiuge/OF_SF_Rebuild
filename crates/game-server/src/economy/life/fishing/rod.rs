//! Resolve a player's selected physical rod before rolling or spending anything.
use super::*;
use crate::economy::gear;

pub(super) struct Rod {
    pub template: u32,
    pub instance: u32,
    pub remaining: u32,
}

pub(super) async fn weapon(
    tx: &mut Tx<'_>,
    uid: i64,
    key: u32,
) -> Result<Option<pb::ItemDetail>, sqlx::Error> {
    let raw: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND instance AND item_key=$2",
    )
    .bind(uid)
    .bind(i64::from(key))
    .fetch_optional(&mut **tx)
    .await?;
    raw.as_deref().map(decode).transpose()
}
pub(super) fn rod(item: &pb::ItemDetail, config: &Resources) -> Option<Rod> {
    let main = item.main_item.as_ref()?;
    let pb::item_info::Item::Weapon(w) = main.item.as_ref()? else {
        return None;
    };
    if w.instance_id == 0 || main.item_id != w.weapon_id || !is_rod(config, w.weapon_id) {
        return None;
    }
    Some(Rod {
        template: w.weapon_id,
        instance: w.instance_id,
        remaining: w.durability,
    })
}
async fn wear(tx: &mut Tx<'_>, uid: i64, id: u32) -> Result<i64, sqlx::Error> {
    if id == 1006001 {
        sqlx::query_scalar(
            "SELECT coalesce((SELECT legacy_wear FROM of_native_econ_tool_wear WHERE uid=$1),0)",
        )
        .bind(uid)
        .fetch_one(&mut **tx)
        .await
    } else {
        sqlx::query_scalar("SELECT coalesce((SELECT wear FROM of_native_life_rod_wear WHERE uid=$1 AND item=$2),0)").bind(uid).bind(i64::from(id)).fetch_one(&mut **tx).await
    }
}
// Never manufacture a physical item for a historical template-only entitlement.
pub(in crate::economy) async fn owned_instance(
    tx: &mut Tx<'_>,
    uid: i64,
    actor: &pb::Character,
    request: u32,
) -> Result<Option<u32>, sqlx::Error> {
    let cfg = &get()?.angling;
    if !is_rod(cfg, request) {
        return Ok(None);
    }
    Ok(owned(tx, uid, Some(actor), request, cfg)
        .await?
        .map(|w| w.instance))
}

fn is_rod(cfg: &Resources, id: u32) -> bool {
    cfg.weapons
        .get(&id)
        .is_some_and(|r| num(r, "new_weapon_type", 0) == 18)
}

pub(super) async fn equipped(
    tx: &mut Tx<'_>,
    uid: i64,
    request: u32,
    team: &pb::SceneTeam,
    cfg: &Resources,
) -> Result<Option<Rod>, sqlx::Error> {
    if request == 0 {
        return Ok(None);
    }
    let direct = weapon(tx, uid, request).await?;
    if let Some(w) = direct
        .as_ref()
        .and_then(|i| rod(i, cfg))
        .filter(|w| w.instance == request)
    {
        return Ok(Some(w));
    }
    if !is_rod(cfg, request) {
        return Ok(None);
    }
    let actor = match team.char1.as_ref().filter(|lead| lead.char_id != 0) {
        Some(lead) => gear::saved_actor(tx, uid, lead.char_id).await?,
        None => None,
    };
    if let Some(found) = owned(tx, uid, actor.as_ref(), request, cfg).await? {
        return Ok(Some(found));
    }
    // An unrelated instance may share a template number. It must neither hide
    // an owned rod nor qualify as a historical template-only entitlement.
    if direct.is_some() {
        return Ok(None);
    }
    let legacy = [&team.char1, &team.char2, &team.char3]
        .into_iter()
        .flatten()
        .any(|m| {
            m.char_id != 0
                && m.character_appearance
                    .as_ref()
                    .is_some_and(|a| a.fishing_rod_instance_id == request)
        });
    if !legacy {
        return Ok(None);
    }
    Ok(Some(Rod {
        template: request,
        instance: 0,
        remaining: num(&cfg.weapons[&request], "durability", 0)
            .saturating_sub(wear(tx, uid, request).await? as u32),
    }))
}

async fn owned(
    tx: &mut Tx<'_>,
    uid: i64,
    actor: Option<&pb::Character>,
    request: u32,
    cfg: &Resources,
) -> Result<Option<Rod>, sqlx::Error> {
    // An explicitly selected empty rod stays selected. Automatic replacement
    // happens only when a successful catch consumes the last durability.
    let selected = [
        actor.map_or(0, |c| c.gather_weapon),
        actor
            .and_then(|c| c.character_appearance.as_ref())
            .map_or(0, |a| a.fishing_rod_instance_id),
    ];
    let keys = selected
        .into_iter()
        .filter(|&id| id != 0 && id != request)
        .collect();
    let items = gear::items(tx, uid, true, &keys).await?;
    for key in selected {
        if let Some(w) = items
            .get(&key)
            .and_then(|i| rod(i, cfg))
            .filter(|w| w.instance == key && w.template == request)
        {
            return Ok(Some(w));
        }
    }

    // For an unbound template, look up issued starter keys first. Only imported
    // or acquired duplicates require scanning this player's sparse overrides.
    let baseline = starter_rods()?.get(&request);
    let mut empty = None;
    if let Some(keys) = baseline {
        for (key, item) in gear::items(tx, uid, true, keys).await? {
            if let Some(w) = rod(&item, cfg).filter(|w| w.instance == key && w.template == request)
            {
                if w.remaining > 0 {
                    return Ok(Some(w));
                }
                empty = Some(w);
            }
        }
    }
    let rows: Vec<(i64, Vec<u8>)> = sqlx::query_as(
        "SELECT item_key,payload FROM of_native_econ_items
         WHERE uid=$1 AND instance ORDER BY item_key",
    )
    .bind(uid)
    .fetch_all(&mut **tx)
    .await?;
    for (key, raw) in rows {
        if let Some(w) = rod(&decode(&raw)?, cfg)
            .filter(|w| w.template == request && i64::from(w.instance) == key)
        {
            if w.remaining > 0 {
                return Ok(Some(w));
            }
            empty = Some(w);
        }
    }
    Ok(empty)
}

static RODS: OnceLock<Map<u32, Set<u32>>> = OnceLock::new();
pub(super) fn starter_rods() -> Result<&'static Map<u32, Set<u32>>, sqlx::Error> {
    if let Some(v) = RODS.get() {
        return Ok(v);
    }
    let mut groups: Map<u32, Set<u32>> = Map::new();
    for row in crate::economy::seed::starter_instances()
        .ok_or_else(|| invalid("starter tool catalog missing"))?
    {
        if let Some(w) = rod(row, &get()?.angling) {
            groups.entry(w.template).or_default().insert(w.instance);
        }
    }
    Ok(RODS.get_or_init(|| groups))
}
