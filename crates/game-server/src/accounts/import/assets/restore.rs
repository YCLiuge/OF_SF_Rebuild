use super::*;
type Bag = Map<(bool, u32), pb::ItemDetail>;
type Key = (bool, u32);
fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map(Vec::as_slice).unwrap_or_default()
}
fn id(v: &Value) -> u32 {
    v.as_u64().unwrap_or_default() as u32
}
fn data(v: &mut pb::ItemDetail) -> &mut pb::ItemInfo {
    v.main_item.get_or_insert_with(Default::default)
}
fn entry<'a>(bag: &'a mut Bag, dirty: &mut Set<Key>, key: Key) -> &'a mut pb::ItemDetail {
    dirty.insert(key);
    bag.entry(key).or_default()
}
fn wearable(c: &Catalog, id: u32, cid: u32, slot: usize, cross: bool) -> bool {
    let Some(r) = c.row("Fashion", "fashion_info", id) else {
        return false;
    };
    let sex = c
        .row("Character", "character", cid)
        .map_or(0, |r| u(r, "new_sex_type"));
    let other = u(r, "new_sex_type") != 0 && u(r, "new_sex_type") != sex;
    let only = u(r, "only_character_i_d");
    let category = u(r, "new_fashion_type");
    r["asset_full_name"].as_str().is_some_and(|s| !s.is_empty())
        && (!other || cross)
        && (only == 0 || only == cid || (other && cross && slot == 1))
        && if slot == 3 {
            category >= 3
        } else {
            category == slot as u32
        }
}
fn parts(p: &mut pb::OutfitPreset) -> [(&mut u32, &mut u32); 13] {
    macro_rules! fields{($(($a:ident,$d:ident)),*)=>{[$((&mut p.$a,&mut p.$d)),*]}}
    fields!(
        (hat, hat_dye_scheme_index),
        (hair, hair_dye_scheme_index),
        (clothes, clothes_dye_scheme_index),
        (ornament, ornament_dye_scheme_index),
        (pend_top, pend_top_dye_scheme_index),
        (pend_chest, pend_chest_dye_scheme_index),
        (pend_pelvis, pend_pelvis_dye_scheme_index),
        (pend_up_face, pend_up_face_dye_scheme_index),
        (pend_down_face, pend_down_face_dye_scheme_index),
        (pend_left_hand, pend_left_hand_dye_scheme_index),
        (pend_right_hand, pend_right_hand_dye_scheme_index),
        (pend_left_foot, pend_left_foot_dye_scheme_index),
        (pend_right_foot, pend_right_foot_dye_scheme_index)
    )
}
fn stack(bag: &Bag, id: u32, tag: i32) -> bool {
    bag.get(&(false, id))
        .and_then(|d| d.main_item.as_ref())
        .is_some_and(|m| m.item_tag == tag && matches!(&m.item,Some(Item::BaseItem(x)) if x.num>0))
}
fn wearer(bag: &mut Bag, dirty: &mut Set<Key>, i: u32, value: u32) {
    if let Some(m) = bag
        .get_mut(&(true, i))
        .and_then(|d| d.main_item.as_mut())
        .and_then(|m| m.item.as_mut())
    {
        let dest = match m {
            Item::Weapon(x) => &mut x.wearer_id,
            Item::Armor(x) => &mut x.wearer_id,
            Item::Poster(x) => &mut x.wearer_id,
            _ => return,
        };
        if *dest != value {
            *dest = value;
            dirty.insert((true, i));
        }
    }
}
fn tools<'a>(a: &'a mut pb::CharacterAppearance, k: &str) -> Option<&'a mut u32> {
    Some(match k {
        "insect_net_instance_id" => &mut a.insect_net_instance_id,
        "logging_axe_instance_id" => &mut a.logging_axe_instance_id,
        "water_bottle_instance_id" => &mut a.water_bottle_instance_id,
        "mining_hammer_instance_id" => &mut a.mining_hammer_instance_id,
        "collection_gloves_instance_id" => &mut a.collection_gloves_instance_id,
        "fishing_rod_instance_id" => &mut a.fishing_rod_instance_id,
        "vehicle_instance_id" => &mut a.vehicle_instance_id,
        "shovel_instance_id" => &mut a.shovel_instance_id,
        _ => return None,
    })
}
fn equip_slots(p: &pb::EquipmentPreset) -> impl Iterator<Item = u32> + '_ {
    std::iter::once(p.weapon)
        .chain(p.armors.iter().map(|a| a.armor_id))
        .chain(p.posters.iter().map(|p| p.poster_id))
        .filter(|k| *k != 0)
}
pub(in crate::accounts::import) async fn apply(
    tx: &mut Tx<'_>,
    uid: i64,
    plan: &Value,
) -> Result<()> {
    let c = super::super::CATALOG.get().ok_or_else(bad)?;
    let records: Vec<(bool, i64, Vec<u8>)> = sqlx::query_as(
        "SELECT instance,item_key,payload FROM of_native_econ_inventory WHERE uid=$1",
    )
    .bind(uid)
    .fetch_all(&mut **tx)
    .await?;
    let mut bag = Bag::new();
    for (kind, key, raw) in records {
        bag.insert(
            (kind, key as u32),
            pb::ItemDetail::decode(raw.as_slice()).map_err(|_| bad())?,
        );
    }
    let mut dirty = Set::new();
    let mut characters: Map<_, _> = economy::characters(&mut **tx, uid)
        .await?
        .into_iter()
        .map(|c| (c.character_id, c))
        .collect();
    let mut touched = Set::new();
    for r in list(plan, "stacks") {
        let (key, qty, tag) = (id(&r[0]), i64::from(id(&r[1])), id(&r[2]) as i32);
        if bag.get(&(false, key)).is_some_and(|d| {
            !matches!(
                d.main_item.as_ref().and_then(|m| m.item.as_ref()),
                Some(Item::BaseItem(_))
            )
        }) {
            continue;
        }
        let m = data(entry(&mut bag, &mut dirty, (false, key)));
        m.item_id = key;
        m.item_tag = tag;
        let n = if let Some(Item::BaseItem(b)) = &m.item {
            b.num.max(qty)
        } else {
            qty
        };
        m.item = Some(Item::BaseItem(pb::BaseItem {
            item_id: key,
            num: n,
        }));
    }
    for r in list(plan, "outfits") {
        let key = id(&r[0]);
        let m = data(entry(&mut bag, &mut dirty, (false, key)));
        m.item_id = key;
        m.item_tag = 21;
        if !matches!(m.item, Some(Item::Outfit(_))) {
            m.item = Some(Item::Outfit(pb::Outfit {
                outfit_id: key,
                ..Default::default()
            }));
        }
        let Some(Item::Outfit(o)) = m.item.as_mut() else {
            unreachable!()
        };
        if o.dye_schemes.is_empty() {
            o.dye_schemes.push(pb::OutfitDyeScheme {
                is_un_lock: true,
                ..Default::default()
            });
        }
        for s in r[1].as_array().ok_or_else(bad)? {
            let ix = id(&s[0]) as usize;
            while o.dye_schemes.len() <= ix {
                o.dye_schemes.push(pb::OutfitDyeScheme {
                    scheme_index: o.dye_schemes.len() as u32,
                    ..Default::default()
                });
            }
            let t = &mut o.dye_schemes[ix];
            t.is_un_lock = true;
            t.colors = s[1]
                .as_array()
                .ok_or_else(bad)?
                .iter()
                .map(|v| pb::PosColor {
                    pos: id(&v[0]),
                    red: id(&v[1]),
                    green: id(&v[2]),
                    blue: id(&v[3]),
                })
                .collect();
        }
    }
    let effects:Vec<i64>=sqlx::query_scalar("SELECT effect FROM of_native_consumable_effects WHERE uid=$1 AND system=1 AND ends>extract(epoch from now())").bind(uid).fetch_all(&mut **tx).await?;
    for r in list(plan, "heroes") {
        let actor = id(&r[0]);
        let ch = characters.get_mut(&actor).ok_or_else(bad)?;
        let sex = c
            .row("Character", "character", actor)
            .map_or(0, |r| u(r, "new_sex_type"));
        let cross = matches!(sex, 1 | 2) && effects.contains(&(if sex == 1 { 481 } else { 491 }));
        for look in r[6].as_array().ok_or_else(bad)? {
            let Some(p) = ch
                .outfit_presets
                .iter_mut()
                .find(|p| p.preset_index == id(&look[0]))
            else {
                continue;
            };
            for (slot, (field, dye)) in parts(p).into_iter().enumerate() {
                let key = id(&look[1][slot]);
                let selected = id(&look[2][slot]);
                if key == 0 {
                    *field = 0;
                    *dye = 0;
                    continue;
                }
                if !wearable(c, key, actor, slot, cross) {
                    continue;
                }
                if let Some(Item::Outfit(o)) = bag
                    .get(&(false, key))
                    .and_then(|d| d.main_item.as_ref())
                    .and_then(|m| m.item.as_ref())
                {
                    if key != o.outfit_id {
                        continue;
                    }
                    let index = if o
                        .dye_schemes
                        .get(selected as usize)
                        .is_some_and(|s| s.is_un_lock)
                    {
                        selected
                    } else if o.dye_schemes.first().is_some_and(|s| s.is_un_lock) {
                        0
                    } else {
                        continue;
                    };
                    *field = key;
                    *dye = index;
                }
            }
            p.outfit_hide_info = Some(pb::OutfitHideInfo {
                hide_orn: id(&look[3]) != 0,
                hide_braid: id(&look[4]) != 0,
            });
        }
        let active = id(&r[7]);
        if (active as usize) < ch.outfit_presets.len() {
            ch.in_use_outfit_preset_index = active
        }
        touched.insert(actor);
    }
    let prior: Option<i64> =
        sqlx::query_scalar("SELECT high FROM of_native_econ_instance_watermark WHERE uid=$1")
            .bind(uid)
            .fetch_optional(&mut **tx)
            .await?;
    let mut high = prior.unwrap_or(0).max(
        bag.keys()
            .filter(|k| k.0)
            .map(|k| i64::from(k.1))
            .max()
            .unwrap_or(0),
    );
    let mut allocate = || -> Result<u32> {
        high += 1;
        u32::try_from(high).map_err(|_| bad())
    };
    let mut instances = vec![0u32];
    for r in list(plan, "gear") {
        let kind = id(&r[0]);
        let key = id(&r[1]);
        let level = id(&r[2]);
        let ix = allocate()?;
        let mut d = economy::imported_equipment(key, ix, (kind != 3).then_some(level))
            .map_err(|_| bad())?;
        match data(&mut d).item.as_mut() {
            Some(Item::Weapon(w)) => {
                w.level = level;
                w.star = id(&r[3]);
            }
            Some(Item::Armor(w)) => {
                w.level = level;
                w.strength_level = id(&r[3]);
            }
            Some(Item::Poster(p)) => p.star = level,
            _ => return Err(bad()),
        }
        *entry(&mut bag, &mut dirty, (true, ix)) = d;
        instances.push(ix);
    }
    for r in list(plan, "fishing_rods") {
        let actor = id(&r[0]);
        let key = instances[id(&r[1]) as usize];
        let Some(Item::Weapon(w)) = bag
            .get_mut(&(true, key))
            .and_then(|d| data(d).item.as_mut())
        else {
            return Err(bad());
        };
        w.durability = id(&r[2]);
        if actor != 0 {
            let ch = characters.get_mut(&actor).ok_or_else(bad)?;
            ch.character_appearance
                .get_or_insert_with(Default::default)
                .fishing_rod_instance_id = key;
            touched.insert(actor);
        }
    }
    let mut worn_profile = [None; 4];
    for (i, (k, tag)) in [
        ("avatar_frame", 44),
        ("pendant", 43),
        ("phone_background", 39),
        ("phone_case", 42),
    ]
    .into_iter()
    .enumerate()
    {
        if let Some(r) = plan["appearance"]["profile"].get(k) {
            let key = id(r);
            if key == 0 || stack(&bag, key, tag) {
                worn_profile[i] = Some(i64::from(key));
            }
        }
    }
    let mut available = Map::new();
    for (&(inst, idx), d) in &bag {
        if inst {
            if let Some(Item::Weapon(w)) = d.main_item.as_ref().and_then(|m| m.item.as_ref()) {
                available.entry(w.weapon_id).or_insert(idx);
            }
        }
    }
    let leader = plan["team"].get(0).map(id).unwrap_or(101001);
    for v in list(&plan["appearance"], "actors") {
        let actor = id(&v[0]);
        let ch = characters.get_mut(&actor).ok_or_else(bad)?;
        let a = ch.character_appearance.get_or_insert_with(Default::default);
        for (k, tag, field) in [
            ("badge", 33, &mut a.badge),
            ("umbrella_id", 31, &mut a.umbrella_id),
        ] {
            if let Some(r) = v[1].get(k) {
                let key = id(r);
                if key == 0 || (k == "badge" && key == 5000) || stack(&bag, key, tag) {
                    *field = key;
                }
            }
        }
        for (k, r) in v[2].as_object().ok_or_else(bad)? {
            let idx = id(&r[1]);
            let template = id(&r[0]);
            let iid = if idx == 0 {
                *available.get(&template).unwrap_or(&0)
            } else {
                instances[idx as usize]
            };
            if iid != 0 || template == 0 {
                *tools(a, k).ok_or_else(bad)? = iid;
            }
        }
        if actor == leader && v[1].get("badge").is_some() {
            sqlx::query("UPDATE of_native_players SET team_leader_badge=$2 WHERE uid=$1")
                .bind(uid)
                .bind(i64::from(a.badge))
                .execute(&mut **tx)
                .await?;
        }
        touched.insert(actor);
    }
    for v in list(plan, "loadouts") {
        let actor = id(&v[0]);
        let ch = characters.get_mut(&actor).ok_or_else(bad)?;
        if let Some(p) = ch
            .equipment_presets
            .iter()
            .find(|r| r.preset_index == ch.in_use_equipment_preset_index)
        {
            for i in equip_slots(p) {
                wearer(&mut bag, &mut dirty, i, 0);
            }
        }
        for p in v[2].as_array().ok_or_else(bad)? {
            let index = id(&p[0]);
            let slots = p[1]
                .as_array()
                .ok_or_else(bad)?
                .iter()
                .map(|r| instances[id(r) as usize])
                .collect::<Vec<_>>();
            let preset = pb::EquipmentPreset {
                preset_index: index,
                weapon: slots[0],
                armors: (0..4)
                    .map(|i| pb::ArmorInfo {
                        equip_type: i as i32,
                        armor_id: slots[1 + i],
                    })
                    .collect(),
                posters: (0..3)
                    .map(|i| pb::PosterInfo {
                        poster_index: i as i32,
                        poster_id: slots[5 + i],
                    })
                    .collect(),
            };
            if let Some(old) = ch
                .equipment_presets
                .iter_mut()
                .find(|v| v.preset_index == index)
            {
                *old = preset
            } else {
                ch.equipment_presets.push(preset)
            }
        }
        ch.equipment_presets.sort_by_key(|v| v.preset_index);
        ch.in_use_equipment_preset_index = id(&v[1]);
        if let Some(p) = ch
            .equipment_presets
            .iter()
            .find(|r| r.preset_index == ch.in_use_equipment_preset_index)
        {
            for i in equip_slots(p) {
                wearer(&mut bag, &mut dirty, i, actor);
            }
        }
        touched.insert(actor);
    }
    let mut companion = None;
    if let Some(v) = plan.get("pets") {
        let entries = list(v, "entries");
        for r in entries {
            let id = allocate()?;
            let template = u(r, "item_id");
            let pet = pb::PetInstance {
                instance_id: id,
                item_id: template,
                name: r["name"].as_str().unwrap_or_default().into(),
                level: u(r, "level"),
                nature_id: u(r, "nature_id"),
                integrity_id: u(r, "integrity_id"),
                special_color: r["special_color"] == true,
                star: u(r, "star"),
                catch_scene_id: u(r, "catch_scene_id"),
                catch_area_id: u(r, "catch_area_id"),
                catch_time: i64::from(u(r, "catch_time")),
                size: u(r, "size"),
                weight: u(r, "weight"),
                integrity: list(r, "integrity")
                    .iter()
                    .map(|a| pb::PetIntegrityData {
                        attr: a[0].as_i64().unwrap_or_default() as i32,
                        value: a[1].as_u64().unwrap_or_default() as u32,
                    })
                    .collect(),
                ..Default::default()
            };
            *entry(&mut bag, &mut dirty, (true, id)) = pb::ItemDetail {
                main_item: Some(pb::ItemInfo {
                    item_id: template,
                    item_tag: 56,
                    item: Some(Item::Pet(pet)),
                    ..Default::default()
                }),
                ..Default::default()
            };
            if r["active"] == true {
                companion = Some(i64::from(id));
            }
        }
        let capacity = (entries.len() as u32).max(u(v, "capacity"));
        if capacity > 100 {
            sqlx::query("INSERT INTO of_native_econ_pet_limits VALUES($1,$2) ON CONFLICT(uid) DO UPDATE SET capacity=greatest(excluded.capacity,of_native_econ_pet_limits.capacity)").bind(uid).bind(i64::from(capacity)).execute(&mut **tx).await?;
        }
    }
    if companion.is_some() || worn_profile.iter().any(Option::is_some) {
        sqlx::query("UPDATE of_native_players SET exploration_pet=coalesce($2,exploration_pet),avatar_frame=coalesce($3,avatar_frame),pendant=coalesce($4,pendant),wallpaper=coalesce($5,wallpaper),phone_case=coalesce($6,phone_case) WHERE uid=$1").bind(uid).bind(companion).bind(worn_profile[0]).bind(worn_profile[1]).bind(worn_profile[2]).bind(worn_profile[3]).execute(&mut **tx).await?;
    }
    if instances.len() > 1 || !list(&plan["pets"], "entries").is_empty() {
        sqlx::query("INSERT INTO of_native_econ_instance_watermark VALUES($1,$2) ON CONFLICT(uid) DO UPDATE SET high=greatest(excluded.high,of_native_econ_instance_watermark.high)").bind(uid).bind(high).execute(&mut **tx).await?;
    }
    let mut kinds = vec![];
    let mut keys = vec![];
    let mut bytes = vec![];
    crate::economy::record_import(tx, uid, dirty.iter().map(|k| &bag[k])).await?;
    for key in dirty {
        kinds.push(key.0);
        keys.push(i64::from(key.1));
        bytes.push(bag[&key].encode_to_vec());
    }
    sqlx::query("INSERT INTO of_native_econ_items(uid,instance,item_key,payload) SELECT $1,* FROM unnest($2::boolean[],$3::bigint[],$4::bytea[]) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload").bind(uid).bind(kinds).bind(keys).bind(bytes).execute(&mut **tx).await?;
    let keys = touched.iter().copied().map(i64::from).collect::<Vec<_>>();
    let bytes = touched
        .iter()
        .map(|id| characters[id].encode_to_vec())
        .collect::<Vec<_>>();
    sqlx::query("INSERT INTO of_native_econ_characters SELECT $1,* FROM unnest($2::bigint[],$3::bytea[]) ON CONFLICT(uid,character_id) DO UPDATE SET payload=excluded.payload").bind(uid).bind(keys).bind(bytes).execute(&mut **tx).await?;
    Ok(())
}
