use super::{catalog, invalid};
use crate::proto::{
    item_info::Item, ArmorInstance, EPropertyType, ItemDetail, ItemInfo, RandomProperty,
    WeaponInstance,
};
use rand::{rngs::OsRng, Rng};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path, sync::OnceLock};
type Table = BTreeMap<u32, Value>;
struct Equipment {
    rows: Table,
    groups: Table,
    strengthen: Table,
    disassemble: Table,
    affixes: Table,
    values: Table,
    kind: &'static str,
}
struct InscriptionRule {
    cap: u32,
    install: BTreeMap<u32, i64>,
}
pub(super) struct Catalog {
    actor_weapons: BTreeMap<u32, (u32, u32)>,
    posters:std::collections::BTreeSet<u32>,
    pub quarantined:std::collections::BTreeSet<u32>,
    pub poster_stars:BTreeMap<u32,std::collections::BTreeSet<u32>>,
    pub illustrations:BTreeMap<u32,Vec<u32>>,
    pub illustration_order: Vec<u32>,
    inscriptions: BTreeMap<u32, InscriptionRule>,
    weapon: Equipment,
    armor: Equipment,
    pub families: BTreeMap<u32, String>,
    pub wish: [u32; 2],
}
static RULES: OnceLock<Catalog> = OnceLock::new();
/// Combat disciplines can borrow one another's gear. Native tools and minigame
/// weapons use separate slots; retain exact matches for custom resource systems.
pub(crate) fn wearable_system(actor: u32, gear: u32) -> bool {
    actor == gear || (matches!(actor, 1..=4) && matches!(gear, 1..=4))
}
pub(super) fn get() -> Result<&'static Catalog, sqlx::Error> {
    RULES
        .get()
        .ok_or_else(|| invalid("equipment catalog not loaded"))
}
fn n(v: &Value) -> u32 {
    v.as_u64()
        .map(|x| x as u32)
        .or_else(|| v.as_f64().map(|n| n as u32))
        .unwrap_or(0)
}
fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}
pub(super) fn load(resources: &Path) -> Result<(), sqlx::Error> {
    let data = |name: &str| -> Result<Value, sqlx::Error> {
        serde_json::from_slice(&std::fs::read(
            resources.join("data").join(format!("{name}.json")),
        )?)
        .map_err(|_| invalid("invalid equipment file"))
    };
    let make = |name: &str, kind: &'static str| -> Result<Equipment, sqlx::Error> {
        let raw = data(name)?;
        let table = |suffix: &str| -> Result<Table, sqlx::Error> {
            let rows = raw[format!("{kind}{suffix}")]["datas"]
                .as_array()
                .ok_or_else(|| invalid("missing equipment data"))?;
            Ok(rows.iter().map(|r| (n(&r["i_d"]), r.clone())).collect())
        };
        Ok(Equipment {
            rows: table("")?,
            groups: table("_property")?,
            strengthen: table("_strengthen")?,
            disassemble: table("_disassemble")?,
            affixes: table("_random_property")?,
            values: table("_random_value")?,
            kind,
        })
    };
    let weapon = make("Weapon", "weapon")?;
    let families = weapon
        .rows
        .iter()
        .filter_map(|(k, r)| r["asset_full_name"].as_str().map(|s| (*k, s.to_owned())))
        .collect();
    let conf = data("GlobalConfig")?;
    let rates = list(&conf["config"]["datas"])
        .iter()
        .find(|r| r["key"] == "Gacha_OptionalUp_Param")
        .map(|r| &r["values"])
        .ok_or_else(|| invalid("missing fashion boost"))?;
    let rate = |i: usize| {
        rates[i]
            .as_str()
            .and_then(|s| s.parse::<u32>().ok())
            .or_else(|| rates[i].as_u64().map(|v| v as u32))
            .ok_or_else(|| invalid("invalid fashion boost"))
    };
    let poster=data("Poster")?;
    let quarantined=super::poster_compat::quarantine(&poster);
    let tiers:BTreeMap<_,std::collections::BTreeSet<_>>=list(&poster["poster_property"]["datas"]).iter()
        .map(|r|(n(&r["i_d"]),list(&r["poster_property_group_info"]).iter().map(|t|n(&t["star"])).collect())).collect();
    let illustration_order: Vec<_> = list(&poster["poster_illustration"]["datas"])
        .iter()
        .filter(|r| r["is_show"].as_bool() == Some(true))
        .map(|r| n(&r["i_d"]))
        .collect();
    let mut illustrations: BTreeMap<u32, Vec<u32>> = illustration_order
        .iter()
        .map(|&id| (id, Vec::new()))
        .collect();
    let mut poster_stars=BTreeMap::new();
    for row in list(&poster["poster"]["datas"]){
        let id=n(&row["item_i_d"]);
        if quarantined.contains(&id){continue;}
        if let Some(v)=illustrations.get_mut(&n(&row["illustration_i_d"])){v.push(id);}
        if let Some(stars)=tiers.get(&n(&row["property_i_d"])){poster_stars.insert(n(&row["i_d"]),stars.clone());}
    }
    RULES
        .set(Catalog {
            actor_weapons: list(&super::explorer::characters(data("Character")?)?["character"]["datas"])
                .iter()
                .map(|r| (n(&r["i_d"]), (n(&r["new_weapon_system_type"]), n(&r["new_weapon_type"]))))
                .collect(),
            posters:list(&poster["poster"]["datas"]).iter().map(|r|n(&r["i_d"])).collect(),
            quarantined,
            poster_stars,illustrations,illustration_order,
            inscriptions:list(&data("Inscription")?["inscription"]["datas"]).iter().filter_map(|r|{
                let tiers = list(&r["inscription_group_info"]);
                let cap = tiers.iter().map(|g| n(&g["level"])).max()?;
                let first = tiers.iter().find(|g| n(&g["level"]) == 1)?;
                let mut costs=BTreeMap::new();
                if let Some(coins)=first["need_gold_count"].as_i64().filter(|v|*v>0){costs.insert(101,coins);}
                for part in list(&first["inscription_need_item"]){
                    *costs.entry(n(&part["need_item_i_d"])).or_default()+=i64::from(n(&part["item_count"]));
                }
                Some((n(&r["i_d"]), InscriptionRule {cap, install: costs}))
            }).collect(),
            weapon,
            armor: make("Armor", "armor")?,
            families,
            wish: [rate(0)?, rate(1)?],
        })
        .map_err(|_| invalid("duplicate equipment catalog"))
}
pub(super) fn next_id(high: &mut i64) -> Result<u32, i32> {
    *high += 1;
    if matches!(
        *high,
        1001001 | 1002001 | 1003001 | 1004001 | 1005001 | 1006001
    ) {
        *high += 1;
    }
    u32::try_from(*high).map_err(|_| 1350)
}
impl Catalog {
    pub(super) fn level_in_band(&self,id:u32,low:u32,high:u32)->Option<u32>{
        let def=self.armor.rows.get(&id)?;
        let property=self.armor.groups.get(&n(&def["armor_property_i_d"]))?;
        let groups=list(&property["armor_property_group_info"]);
        let levels:Vec<_>=(low..=high).filter(|v|groups.iter().any(|g|(n(&g["min_level"])..=n(&g["max_level"])).contains(v))).collect();
        if levels.is_empty(){None}else{Some(levels[OsRng.gen_range(0..levels.len())])}
    }
    pub(super) fn weapon_kind(&self, id: u32) -> Option<u32> {
        self.weapon.rows.get(&id).map(|r| n(&r["new_weapon_type"]))
    }
    pub(super) fn playable_weapon(&self, id: u32) -> bool {
        let Some(row) = self.weapon.rows.get(&id) else {
            return false;
        };
        let Some(properties) = self.weapon.groups.get(&n(&row["weapon_property_i_d"])) else {
            return false;
        };
        let levels = list(&properties["weapon_property_group_info"]);
        n(&row["item_i_d"]) == id
            && matches!(n(&row["new_weapon_system_type"]), 1..=4)
            && n(&row["normal_spell_i_d"]) != 0
            && n(&row["roll_spell_group_i_d"]) != 0
            && self.families.get(&id).is_some_and(|name| !name.is_empty() && !name.ends_with('/'))
            && !levels.is_empty()
            && levels.iter().all(|g| (1..=n(&g["max_level"])).contains(&n(&g["min_level"])))
    }
    pub(super) fn instance_matches(&self, kind: i32, item: u32, template: u32) -> bool {
        item == template
            || (kind == 2
                && self.weapon.rows.get(&template).is_some_and(|row| n(&row["item_i_d"]) == item))
    }
    pub(super) fn compatible(&self,actor:u32,kind:i32,id:u32,slot:i32)->bool{
        let Some((system,_))=self.actor_weapons.get(&actor) else{return false};
        if kind==5{return self.posters.contains(&id) && !self.quarantined.contains(&id)}
        let base=if kind==2{&self.weapon}else{&self.armor};
        base.rows.get(&id).is_some_and(|r|wearable_system(*system,n(&r["new_weapon_system_type"])) && (kind!=3||n(&r["new_equip_type"]) as i32==slot))
    }
    pub(super) fn preferred_weapon_type(&self, actor: u32) -> Option<u32> {
        let &(system, weapon) = self.actor_weapons.get(&actor)?;
        // Weapon type 0 is an axe, while 15 is the all-weapon preference.
        (matches!(system, 1..=4) && weapon != 15).then_some(weapon)
    }
    pub(super) fn inscription_cost(&self, id: u32) -> Option<&BTreeMap<u32, i64>> {
        self.inscriptions.get(&id).map(|rule| &rule.install)
    }
    pub(super) fn inscription_cap(&self, id: u32) -> Option<u32> {
        self.inscriptions.get(&id).map(|rule| rule.cap)
    }
    pub(super) fn inscription_ids(&self) -> impl Iterator<Item = i64> + '_ {
        self.inscriptions.keys().copied().map(i64::from)
    }
    fn property_group(&self, weapon:bool, template:u32, level:u32, index:u32) -> Result<(&Equipment,&Value),i32> {
        let equip = if weapon { &self.weapon } else { &self.armor };
        let k = equip.kind;
        let template = equip.rows.get(&template).ok_or(12)?;
        let rule = equip
            .groups
            .get(&n(&template[format!("{k}_property_i_d")]))
            .ok_or(12)?;
        let groups = list(&rule[format!("{k}_property_group_info")]);
        let matches = |v: &&Value| (n(&v["min_level"])..=n(&v["max_level"])).contains(&level);
        let group = index
            .checked_sub(1)
            .and_then(|i| groups.get(i as usize))
            .filter(matches)
            .or_else(|| groups.iter().find(matches))
            .ok_or(12)?;
        Ok((equip,group))
    }
    pub(super) fn salvage(&self,weapon:bool,template:u32,level:u32,index:u32,rewards:&mut BTreeMap<u32,i64>)->Result<(),i32>{
        let (equip,group)=self.property_group(weapon,template,level,index)?;
        let rule=equip.disassemble.get(&n(&group["disassemble_i_d"])).ok_or(12)?;
        let mut rng=rand::thread_rng();
        for drop in list(&rule[format!("{}_disassemble_item",equip.kind)]) {
            let id=n(&drop["item_i_d"]);
            let low=drop["item_min_count"].as_i64().unwrap_or(1);
            let high=drop["item_max_count"].as_i64().unwrap_or(1);
            if id==0 || low<0 || high<low{return Err(12)}
            if rng.gen::<f64>() < drop["item_rate"].as_f64().unwrap_or(1.0) {
                let n=rng.gen_range(low..=high);
                if n>0{*rewards.entry(id).or_default()+=n;}
            }
        }
        Ok(())
    }
    pub(super) fn strength(&self,weapon:bool,template:u32,level:u32,index:u32,rank:u32)->Result<BTreeMap<u32,i64>,i32>{
        let (equip,group)=self.property_group(weapon,template,level,index)?;
        let k = equip.kind;
        let levels = equip
            .strengthen
            .get(&n(&group["strengthen_i_d"]))
            .ok_or(12)?;
        let next = list(&levels[format!("{k}_strengthen_group_info")])
            .iter()
            .find(|step| rank.checked_add(1) == Some(n(&step["level"])))
            .ok_or(if weapon { 1480 } else { 1481 })?;
        let mut costs = BTreeMap::new();
        for item in list(&next[format!("{k}_strength_need_item")]) {
            *costs.entry(n(&item["need_item_i_d"])).or_default() +=
                i64::from(n(&item["need_item_count"]));
        }
        Ok(costs)
    }
    pub fn roll(&self, id: u32, instance: u32, requested: Option<u32>) -> Result<ItemDetail, i32> {
        let item = catalog::get().map_err(|_| 12)?.items.get(&id).ok_or(12)?;
        let weapon = item.tag == 2;
        let e = if weapon {
            &self.weapon
        } else if item.tag == 3 {
            &self.armor
        } else {
            return Err(12);
        };
        let rule = e
            .rows
            .get(&id)
            .filter(|r| n(&r["item_i_d"]) != 0)
            .ok_or(12)?;
        let k = e.kind;
        let property = e.groups.get(&n(&rule[format!("{k}_property_i_d")]));
        let groups = property
            .map(|p| list(&p[format!("{k}_property_group_info")]))
            .unwrap_or(&[]);
        let requested = requested.or_else(|| {
            (weapon && !matches!(n(&rule["new_weapon_system_type"]), 1..=4)).then_some(1)
        });
        let (index, g, level) = if groups.is_empty() {
            (1, &Value::Null, requested.unwrap_or(1).max(1))
        } else if let Some(level) = requested {
            let low = groups.iter().map(|g| n(&g["min_level"])).min().ok_or(12)?;
            let high = groups.iter().map(|g| n(&g["max_level"])).max().ok_or(12)?;
            if low > high {
                return Err(12);
            }
            let level = level.clamp(low, high);
            let (idx, g) = groups
                .iter()
                .enumerate()
                .find(|(_, g)| (n(&g["min_level"])..=n(&g["max_level"])).contains(&level))
                .ok_or(12)?;
            (idx as u32 + 1, g, level)
        } else {
            let i = OsRng.gen_range(0..groups.len());
            let g = &groups[i];
            let (lo, hi) = (n(&g["min_level"]), n(&g["max_level"]));
            if lo > hi {
                return Err(12);
            }
            (i as u32 + 1, g, OsRng.gen_range(lo..=hi))
        };
        let rank = || OsRng.gen_range(0..=100);
        let mut affixes = vec![];
        for i in 1..=4 {
            let Some(pool) = e.affixes.get(&n(&g[format!("random_property{i}_i_d")])) else {
                continue;
            };
            let available: Vec<_> = list(&pool[format!("{k}_random_property_group_info")])
                .iter()
                .filter(|o| {
                    e.values.get(&n(&o["random_value_i_d"])).is_some_and(|v| {
                        list(
                            &v[if weapon {
                                "weapon_random_group_info"
                            } else {
                                "armor_random_value_group_info"
                            }],
                        )
                        .iter()
                        .any(|r| (n(&r["min_level"])..=n(&r["max_level"])).contains(&level))
                    })
                })
                .collect();
            if !available.is_empty() {
                let option = available[OsRng.gen_range(0..available.len())];
                affixes.push(RandomProperty {
                    property_type: n(&option["new_property_type"]) as i32,
                    value: rank(),
                });
            }
        }
        let typed = if weapon {
            Item::Weapon(WeaponInstance {
                weapon_id: id,
                instance_id: instance,
                level,
                property_index: index,
                star: 1,
                durability: n(&rule["durability"]),
                attack: rank(),
                damage_balance: rank(),
                critical_ratio: rank(),
                random_property: affixes,
                ..Default::default()
            })
        } else {
            use EPropertyType::*;
            let main = [
                ExtHp,
                MaxHpPercent,
                ExtAttack,
                AttackPercent,
                ExtDefense,
                DefensePercent,
                CriticalRatio,
                CriticalDamagePercent,
                RecoverPercent,
            ];
            Item::Armor(ArmorInstance {
                armor_id: id,
                instance_id: instance,
                level,
                property_index: index,
                main_property_type: main[OsRng.gen_range(0..main.len())] as i32,
                main_property_val: rank(),
                random_property: affixes,
                ..Default::default()
            })
        };
        Ok(ItemDetail {
            extra_quality: item.quality,
            main_item: Some(ItemInfo {
                item_id: id,
                item_tag: item.tag,
                is_new: weapon && g["min_attack"].as_f64().unwrap_or(0.) == 0.,
                item: Some(typed),
                ..Default::default()
            }),
            ..Default::default()
        })
    }
}
