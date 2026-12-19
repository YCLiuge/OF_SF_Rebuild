use super::{
    catalog::{num, rows},
    *,
};
use pb::item_info::Item;
use rand::{seq::SliceRandom, Rng};
use std::sync::OnceLock;
use std::collections::BTreeSet;
mod affinity;
pub(crate) use affinity::WeaponAffinity;

struct Gear {
    id: u32,
    tag: i32,
    weapon_type: Option<u32>,
    combat_weapon: bool,
    quality: u32,
    levels: Vec<u32>,
}
struct ChestRefreshEffect {
    reduction: f64,
    scenes: Vec<u32>,
}
#[derive(Clone, Copy)]
struct Candidate<'a> {
    gear: &'a Gear,
    levels: &'a [u32],
}
impl Gear {
    fn in_band(&self, (low, high): (u32, u32)) -> Option<Candidate<'_>> {
        let start = self.levels.partition_point(|&level| level < low);
        let end = self.levels.partition_point(|&level| level <= high);
        (end > start).then(|| Candidate { gear: self, levels: &self.levels[start..end] })
    }
}
pub(crate) struct Rules {
    gear: Vec<Gear>,
    material:Vec<u32>,
    rarity:HashMap<i32,(usize,usize)>,
    world: BTreeMap<u32, u32>,
    items: HashMap<u32, (i32, i32, i64)>,
    pub bag: HashSet<i32>,
    pub base: u32,
    pub abilities: HashMap<i64, i64>,
    pub natures: HashMap<u32, (bool, i64)>,
    pub integrity: HashMap<u32, (i64, i64)>,
    pub refresh: HashMap<u32, i64>,
    refresh_effects: BTreeMap<i64, ChestRefreshEffect>,
}
static RULES: OnceLock<Rules> = OnceLock::new();
pub(crate) fn get() -> Result<&'static Rules> {
    RULES.get().context("exploration resources unavailable")
}
fn capacity_bonus(row: &serde_json::Value) -> Option<(i64, i64)> {
    let id = num(row, "i_d");
    let slots = match (id, num(row, "new_unlock_ability_type")) {
        (_, 103) => row["para"].as_f64()? as i64,
        // Ability 1040 tiers 2 and 3 each promise one slot (texts 1042/1043).
        // Only these legacy rows have unrelated types and parameters 300/100.
        (110_001_042, 202) | (110_001_043, 203) => 1,
        _ => return None,
    };
    Some((i64::from(id), slots))
}
pub(super) fn init(root: &Path) -> Result<()> {
    if RULES.get().is_some() {
        return Ok(());
    }
    let items: HashMap<_, _> = rows(root, "Item", "item")?
        .into_iter()
        .map(|v| {
            (
                num(&v, "i_d"),
                (
                    num(&v, "new_bag_item_tag") as i32,
                    num(&v, "quality") as i32,
                    i64::from(num(&v, "stack_count").max(1)),
                ),
            )
        })
        .collect();
    let released: HashSet<u32> = rows(root, "ReleasedEquipment", "equipment_ids")?
        .into_iter()
        .filter_map(|v| v.as_u64().map(|n| n as u32))
        .collect();
    let mut gear = Vec::new();
    for (file, kind) in [("Weapon", "weapon"), ("Armor", "armor")] {
        let groups = format!("{kind}_property_group_info");
        let prop = format!("{kind}_property_i_d");
        let levels: HashMap<u32, Vec<u32>> = rows(root, file, &format!("{kind}_property"))?
            .into_iter()
            .map(|r| {
                let mut all: Vec<_> = r[&groups]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .flat_map(|g| num(g, "min_level")..=num(g, "max_level"))
                    .collect();
                all.sort_unstable();
                all.dedup();
                (num(&r, "i_d"), all)
            })
            .collect();
        for r in rows(root, file, kind)? {
            let id = num(&r, "item_i_d");
            // An alias can describe a legacy weapon instance, but drops roll
            // the canonical definition keyed by the inventory template.
            if num(&r, "i_d") != id {
                continue;
            }
            let Some(&(tag, quality, _)) = items.get(&id) else {
                continue;
            };
            if released.contains(&id) {
                if let Some(ls) = levels.get(&num(&r, &prop)) {
                    gear.push(Gear {
                        id,
                        tag,
                        weapon_type: (tag == 2).then(|| num(&r, "new_weapon_type")),
                        combat_weapon: tag == 2 && matches!(num(&r, "new_weapon_system_type"), 1..=4),
                        quality: quality as u32,
                        levels: ls.clone(),
                    })
                }
            }
        }
    }
    gear.sort_unstable_by_key(|entry| entry.id);
    let base = rows(root, "GlobalConfig", "config")?
        .into_iter()
        .find(|v| v["key"] == "Player_BattleBag_Max_Count")
        .and_then(|v| v["values"][0].as_str()?.parse().ok())
        .context("missing exploration capacity")?;
    let player_abilities = rows(root, "PlayerAbility", "player_ability")?;
    let abilities = player_abilities.iter().filter_map(capacity_bonus).collect();
    let refresh_effects = player_abilities
        .iter()
        .filter_map(|v| {
            // PlayerAbility type 101 is the authored chest refresh reduction.
            if num(v, "new_unlock_ability_type") != 101 {
                return None;
            }
            Some((
                i64::from(num(v, "i_d")),
                ChestRefreshEffect {
                    reduction: v["para"].as_f64()?,
                    scenes: v["scene_i_ds"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|id| u32::try_from(id.as_u64()?).ok())
                        .collect(),
                },
            ))
        })
        .collect();
    let bag = rows(root, "Item", "item_tag")?
        .into_iter()
        .filter(|v| v["in_battle_bag"] == true)
        .map(|v| num(&v, "new_tag") as i32)
        .collect();
    let natures = rows(root, "Pet", "nature")?
        .into_iter()
        .filter_map(|r| {
            let gain = num(&r, "new_skilled_buff_type") == 5;
            if !gain && num(&r, "new_lack_buff_type") != 5 {
                return None;
            }
            Some((
                num(&r, "i_d"),
                (
                    gain,
                    r[if gain {
                        "skilled_buff_value"
                    } else {
                        "lack_buff_value"
                    }][0]
                        .as_i64()?,
                ),
            ))
        })
        .collect();
    let integrity = rows(root, "Pet", "completeness")?
        .into_iter()
        .map(|r| {
            (
                num(&r, "i_d"),
                (
                    i64::from(num(&r, "positive_effect")),
                    i64::from(num(&r, "reverse_effect")),
                ),
            )
        })
        .collect();
    let times: HashMap<_, _> = rows(root, "TreasureBox", "collection_treasure_box")?
        .into_iter()
        .map(|r| (num(&r, "i_d"), r["refresh_time"][0].as_i64().unwrap_or(0)))
        .collect();
    let refresh = rows(root, "TreasureBox", "treasure_box")?
        .into_iter()
        .filter_map(|r| Some((num(&r, "i_d"), *times.get(&num(&r, "relate_i_d"))?)))
        .collect();
    let world = rows(root, "Level", "world_level")?
        .into_iter()
        .map(|v| (num(&v, "level"), num(&v, "monster_level")))
        .collect();
    let material=rows(root,"Spin","spin_item")?.iter()
        .filter(|r|num(r,"new_spin_type")==1&&num(r,"spin_level")==1)
        .map(|r|num(r,"get_item_i_d")).filter(|id|items.get(id).is_some_and(|x|x.0==8))
        .collect::<BTreeSet<_>>().into_iter().collect();
    let mut rarity=HashMap::new();
    for id in released{if let Some(&(tag,quality,_))=items.get(&id){let counts=rarity.entry(tag).or_insert((0,0));counts.0+=1;counts.1+=usize::from(quality>=4);}}
    let _ = RULES.set(Rules {
        gear,
        material,rarity,
        world,
        items,
        bag,
        base,
        abilities,
        natures,
        integrity,
        refresh,
        refresh_effects,
    });
    Ok(())
}
impl Rules {
    pub(super) async fn refresh_duration(
        &self,
        tx: &mut Tx<'_>,
        uid: i64,
        scene: u32,
        duration: i64,
    ) -> Result<i64> {
        if duration <= 0 {
            return Ok(duration);
        }
        let keys: Vec<_> = self.refresh_effects.iter()
            .filter(|(_, effect)| effect.scenes.is_empty() || effect.scenes.contains(&scene))
            .map(|(&id, _)| id)
            .collect();
        if keys.is_empty() {
            return Ok(duration);
        }
        let rows: Vec<(i64, Vec<u8>)> = sqlx::query_as(
            "SELECT item_key,payload FROM of_native_econ_inventory
             WHERE uid=$1 AND NOT instance AND item_key=ANY($2) ORDER BY item_key",
        )
        .bind(uid)
        .bind(keys)
        .fetch_all(&mut **tx)
        .await?;
        let mut reduction = 0.0;
        for (id, raw) in rows {
            let detail = pb::ItemDetail::decode(raw.as_slice())?;
            if matches!(detail.main_item.and_then(|item| item.item), Some(Item::BaseItem(base)) if base.num > 0) {
                reduction += self.refresh_effects[&id].reduction;
            }
        }
        Ok((duration as f64 * (1.0 - reduction.clamp(0.0, 1.0))).round().max(1.0) as i64)
    }

    /// An equipment-only box guarantees its advertised category and quality.
    /// Use the same released templates, level bands and party preference as
    /// field gear, without rolling a different category or rarity first.
    pub(crate) fn equipment_box(
        &self,
        (tag, quality): (i32, u32),
        level: u32,
        selected: u32,
        count: usize,
        affinity: WeaponAffinity,
    ) -> Option<Vec<(u32, u32)>> {
        let (&tier, &cap) = self.world.range(..=selected).next_back()?;
        let band = if tier == 0 {
            (level.max(1), level.max(1))
        } else {
            (cap.saturating_sub(10).max(1), cap)
        };
        let choices: Vec<_> = self
            .gear
            .iter()
            .filter(|g| g.tag == tag && g.quality == quality && (tag != 2 || g.combat_weapon))
            .filter_map(|g| g.in_band(band))
            .collect();
        let mut rng = rand::thread_rng();
        (0..count)
            .map(|_| {
                let initial = *choices.choose(&mut rng)?;
                let picked = affinity.choose(initial, choices.iter().copied(), &mut rng);
                Some((picked.gear.id, *picked.levels.choose(&mut rng)?))
            })
            .collect()
    }

    fn candidates(&self,tag:i32,grade:Option<u32>,band:(u32,u32))->Vec<Candidate<'_>>{
        self.gear.iter().filter_map(|g|{
            if g.tag!=tag || grade.is_some_and(|cap|g.quality>cap){return None}
            g.in_band(band)
        }).collect()
    }
    pub(crate) fn field_pick(&self,tag:i32,tier:u32,band:(u32,u32), affinity: WeaponAffinity)->Option<(u32,u32)>{
        let available=self.candidates(tag,None,band);
        self.field_pick_candidates(tag, tier, &available, affinity, &mut rand::thread_rng())
    }
    fn field_pick_candidates(
        &self,
        tag: i32,
        tier: u32,
        available: &[Candidate<'_>],
        affinity: WeaponAffinity,
        rng: &mut impl Rng,
    ) -> Option<(u32, u32)> {
        let &(total, rare_count) = self.rarity.get(&tag)?;
        let rare = available.iter().filter(|v| v.gear.quality >= 4).count();
        let common = available.len().saturating_sub(rare);
        let boost = [0, 19, 36, 52, 67, 80][tier.min(5) as usize];
        let prefer_rare = common == 0 || (rare > 0 && rng.gen_range(0..total * 100) < rare_count * (100 + boost));
        let count = if prefer_rare { rare } else { common };
        if count == 0 { return None; }
        let &initial = available.iter().filter(|v| (v.gear.quality >= 4) == prefer_rare)
            .nth(rng.gen_range(0..count))?;
        let picked = affinity.choose(initial, available.iter().copied(), rng);
        Some((picked.gear.id, *picked.levels.choose(rng)?))
    }
    pub(crate) async fn ground(&self,tx:&mut Tx<'_>,uid:i64,level:u32,selected:u32,encounter:bool,affinity:WeaponAffinity)->Result<Vec<pb::ItemDetail>>{
        let (&tier,&cap)=self.world.range(..=selected).next_back().or_else(||self.world.first_key_value()).context("empty world levels")?;
        let max=if tier==0&&!encounter{level.max(1).min(cap)}else{cap};let band=((if tier==0{level.min(max)}else{max}).saturating_sub(10).max(1),max);
        let grade=(!encounter).then_some(tier+1);let weapon=self.candidates(2,grade,band);let armor=self.candidates(3,grade,band);
        let mut categories=vec![];if !weapon.is_empty(){categories.push(2)}if !armor.is_empty(){categories.extend([3;4])}if !self.material.is_empty(){categories.extend([8;2])}
        let rolls={let mut rng=rand::thread_rng();(0..rng.gen_range(1..=2)).filter_map(|_|{
            let tag=*categories.choose(&mut rng)?;if tag==8{Some((*self.material.choose(&mut rng)?,None,rng.gen_range(1..=3)))}else{
                let candidates = if tag == 2 { &weapon } else { &armor };
                let (id, lvl) = if encounter {
                    self.field_pick_candidates(tag, tier, candidates, affinity, &mut rng)?
                } else {
                    let initial = *candidates.choose(&mut rng)?;
                    let picked = affinity.choose(initial, candidates.iter().copied(), &mut rng);
                    (picked.gear.id, *picked.levels.choose(&mut rng)?)
                };
                Some((id,Some(lvl),1))}
        }).collect::<Vec<_>>()};
        let gear=rolls.iter().filter_map(|&(id,lv,_)|lv.map(|n|(id,Some(n)))).collect::<Vec<_>>();
        let mut reserved=crate::economy::reserve_gear(tx,uid,&gear).await?.map_err(|s|anyhow::anyhow!("gear allocation returned {s}"))?.into_iter();
        rolls.into_iter().map(|(id,lv,n)|{let mut d=if lv.is_some(){reserved.next().context("reserved gear missing")?}else{self.preview(id,n)?};d.pack_type=2;Ok(d)}).collect()
    }
    pub(super) fn sweep_gear(&self, pool:&[u32], level:u32, selected:u32, count:usize, affinity:WeaponAffinity)->Option<Vec<(u32,u32)>> {
        let (&tier,&cap)=self.world.range(..=selected).next_back().or_else(||self.world.first_key_value())?;
        let lo=cap.saturating_sub(10).max(1);
        let mut choices=Vec::new();
        for &id in pool {
            let Some(g) = self.gear.binary_search_by_key(&id, |g| g.id).ok().map(|i| &self.gear[i]) else { continue };
            if tier == 0 {
                choices.push(Candidate { gear: g, levels: &[] });
            } else if let Some(pick) = g.in_band((lo, cap)) {
                choices.push(pick);
            }
        }
        let mut rng=rand::thread_rng();
        (0..count).map(|_| {
            let initial = *choices.choose(&mut rng)?;
            let picked = affinity.choose(initial, choices.iter().copied(), &mut rng);
            Some((picked.gear.id, picked.levels.choose(&mut rng).copied().unwrap_or(level)))
        }).collect()
    }
    pub fn stack(&self, id: u32) -> i64 {
        self.items.get(&id).map_or(1, |x| x.2)
    }
    pub(super) fn preview(&self, id: u32, qty: i64) -> Result<pb::ItemDetail> {
        let &(tag, quality, _) = self.items.get(&id).context("unknown chest item")?;
        let item = if tag == 21 {
            Item::Outfit(pb::Outfit {
                outfit_id: id,
                dye_schemes: vec![pb::OutfitDyeScheme {
                    is_un_lock: true,
                    ..Default::default()
                }],
            })
        } else {
            anyhow::ensure!(
                !matches!(tag, 2 | 3 | 5 | 7 | 17 | 53 | 56),
                "fixed chest item needs instance data"
            );
            Item::BaseItem(pb::BaseItem {
                item_id: id,
                num: qty,
            })
        };
        Ok(pb::ItemDetail {
            extra_quality: quality as u32,
            pack_type: 2,
            main_item: Some(pb::ItemInfo {
                item_id: id,
                item_tag: tag,
                item: Some(item),
                ..Default::default()
            }),
            ..Default::default()
        })
    }
    fn choose(&self, level: u32, selected: u32, affinity: WeaponAffinity) -> Vec<(u32, Option<u32>)> {
        let mut rng = rand::thread_rng();
        let (&tier, &cap) = self
            .world
            .range(..=selected)
            .next_back()
            .or_else(|| self.world.first_key_value())
            .expect("world levels");
        let (lo, hi) = if tier == 0 {
            (1, level.max(1).min(cap))
        } else {
            (cap.saturating_sub(10).max(1), cap)
        };
        let mut eligible: Vec<_> = self
            .gear
            .iter()
            .filter_map(|g| {
                ((1..=tier + 1).contains(&g.quality)).then(|| g.in_band((lo, hi))).flatten()
            })
            .collect();
        let count = rng.gen_range(1..=2).min(eligible.len());
        let mut picks = Vec::with_capacity(count);
        for _ in 0..count {
            let initial = eligible[rng.gen_range(0..eligible.len())];
            let picked = affinity.choose(initial, eligible.iter().copied(), &mut rng);
            picks.push((picked.gear.id, picked.levels.choose(&mut rng).copied()));
            eligible.retain(|entry| entry.gear.id != picked.gear.id);
        }
        picks
    }
    pub async fn roll(
        &self,
        tx: &mut Tx<'_>,
        uid: i64,
        template: u32,
        level: u32,
        selected: u32,
    ) -> Result<Vec<pb::ItemDetail>> {
        let fixed = match template {
            30001 => Some((101, 10)),
            30002 => Some((102, 10)),
            101005 => Some((1102, 1)),
            101007 => Some((1101, 1)),
            101008 => Some((5041907, 1)),
            101103 => Some((4200203, 1)),
            _ => None,
        };
        if let Some((id, q)) = fixed {
            return Ok(vec![self.preview(id, q)?]);
        }
        let mut out = vec![self.preview(101, 10)?];
        let picks = self.choose(level, selected, WeaponAffinity::load(tx, uid).await?);
        for mut d in crate::economy::reserve_gear(tx, uid, &picks)
            .await?
            .map_err(|code| anyhow::anyhow!("gear roll returned {code}"))?
        {
            d.pack_type = 2;
            out.push(d)
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backpack_tiers_keep_other_ability_types_out_of_capacity() {
        let bonus = |id: u32, kind: u32, para: u32| {
            capacity_bonus(&serde_json::json!({
                "i_d": id, "new_unlock_ability_type": kind, "para": para
            }))
        };
        assert_eq!(bonus(110_010_702, 103, 2), Some((110_010_702, 2)));
        assert_eq!(bonus(110_001_041, 103, 1), Some((110_001_041, 1)));
        assert_eq!(bonus(110_001_042, 202, 300), Some((110_001_042, 1)));
        assert_eq!(bonus(110_001_043, 203, 100), Some((110_001_043, 1)));
        assert_eq!(bonus(110_001_042, 103, 2), Some((110_001_042, 2)));
        assert_eq!(bonus(110_010_301, 202, 4), None);
        assert_eq!(bonus(110_010_401, 203, 4), None);
    }

    #[test]
    #[ignore = "uses the original world and equipment resource tables"]
    fn original_field_and_sweep_keep_released_common_gear() -> Result<()> {
        let resources = std::env::var("OFSF_RESOURCES")?;
        init(Path::new(&resources))?;
        let rules = get()?;
        let quality_zero: Vec<_> = rules.gear.iter().filter(|gear| gear.quality == 0).collect();
        assert_eq!(quality_zero.iter().filter(|gear| gear.tag == 2).count(), 97);
        assert_eq!(quality_zero.iter().filter(|gear| gear.tag == 3).count(), 84);
        let authored = rules.gear.iter().find(|gear| gear.id == 1103105).unwrap();
        let band = (90, 100);
        assert_eq!(rules.world.get(&5), Some(&100));
        assert!(authored.levels.contains(&94));
        assert!(rules.candidates(2, Some(1), band).iter().any(|pick| pick.gear.id == authored.id));
        let sweep = rules.sweep_gear(&[authored.id], 25, 5, 32, WeaponAffinity::default()).unwrap();
        assert!(sweep.into_iter().all(|(id, level)| id == authored.id && (90..=100).contains(&level)));
        for _ in 0..32 {
            assert!(rules.choose(37, 5, WeaponAffinity::default()).iter().all(|(id, lv)| {
                rules.items[id].1 > 0 && lv.is_some_and(|lv| (90..=100).contains(&lv))
            }));
        }
        Ok(())
    }
}
