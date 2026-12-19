//! Compile the resource tables once. Recipe type, not an inventory tag, defines
//! which skill, daily task and event a successful operation should advance.
use super::*;

pub(super) const TICKET: u32 = 107;
pub(super) const TICKETS_PER_OUTFIT: i64 = 10;
pub(super) const FAILED_DISH: u32 = 5013000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::economy::life) enum Activity {
    Cook,
    Furniture,
    Handicraft,
    ProcessHandicraft,
    Weave,
    ProcessTextile,
}

impl Activity {
    pub(super) fn event(self) -> u32 {
        match self {
            Self::Cook => 22,
            Self::Furniture => 47,
            Self::Handicraft => 46,
            Self::ProcessHandicraft => 49,
            Self::Weave => 48,
            Self::ProcessTextile => 51,
        }
    }

    pub(in crate::economy::life) fn processing(self) -> bool {
        matches!(self, Self::ProcessHandicraft | Self::ProcessTextile)
    }
}

#[derive(Debug)]
pub(in crate::economy::life) struct Recipe {
    pub(in crate::economy::life) activity: Activity,
    pub(in crate::economy::life) output: u32,
    pub(super) formula: u32,
    pub(super) level: u32,
    pub(super) energy: (u32, i64),
    materials: Vec<(u32, i64)>,
    pub(super) keys: Vec<i64>,
    pub(super) probability: f64,
}

impl Recipe {
    pub(in crate::economy::life) fn compile(kind: i32, prefix: &str, row: &Value) -> Option<Self> {
        let activity = match kind {
            1 => Activity::Cook,
            3 => Activity::Furniture,
            4 if num(row, "new_handicraft_type", 0) == 1 => Activity::ProcessHandicraft,
            4 => Activity::Handicraft,
            5 if num(row, "new_spin_type", 0) == 1 => Activity::ProcessTextile,
            5 => Activity::Weave,
            _ => return None,
        };
        let level = num(row, &format!("{prefix}_level"), 1);
        let output = num(row, "get_item_i_d", 0);
        let formula = num(row, "need_formula_item_i_d", 0);
        let energy = (
            num(row, "need_item_i_d", 0),
            i64::from(num(row, "need_item_count", 0)),
        );
        let (field, item, count) = if activity == Activity::Cook {
            (
                String::from("cook_food_items"),
                "food_item_i_d",
                "food_item_count",
            )
        } else {
            (format!("{prefix}_items"), "item_i_d", "item_count")
        };
        let mut materials = Vec::new();
        for v in list(row, &field) {
            add(&mut materials, num(v, item, 0), i64::from(num(v, count, 0)));
        }
        let mut keys: Vec<_> = materials.iter().map(|&(k, _)| i64::from(k)).collect();
        keys.extend(
            [energy.0, formula, output]
                .into_iter()
                .filter(|&k| k != 0)
                .map(i64::from),
        );
        if activity == Activity::Cook {
            keys.push(i64::from(FAILED_DISH));
        }
        if activity == Activity::Weave {
            keys.push(i64::from(TICKET));
        }
        keys.sort_unstable();
        keys.dedup();
        Some(Self {
            activity,
            level,
            output,
            formula,
            energy,
            materials,
            keys,
            probability: row["successful_probability"].as_f64().unwrap_or_default(),
        })
    }

    pub(super) fn costs(&self, bonus: &Bonus) -> Vec<(u32, i64)> {
        let mut costs = Vec::with_capacity(self.materials.len() + 1);
        if self.activity != Activity::Cook {
            costs.push(self.energy);
        }
        for &(id, quantity) in &self.materials {
            add(&mut costs, id, bonus.cost(quantity));
        }
        if self.activity == Activity::Cook {
            add(&mut costs, self.energy.0, self.energy.1);
        }
        costs
    }

    pub(super) fn refunds(
        &self,
        bonus: &Bonus,
        success: bool,
        rng: &mut impl Rng,
    ) -> (Vec<(u32, i64)>, bool) {
        if !success {
            return if self.activity == Activity::Cook {
                (self.materials.clone(), false)
            } else {
                (vec![], false)
            };
        }
        let mut refunds = Vec::new();
        if bonus.lucky_quantity > 0 && rng.gen_bool(bonus.lucky_chance.clamp(0., 1.)) {
            // Sample units without replacement, from the discounted bill only.
            let mut pool: Vec<_> = self
                .materials
                .iter()
                .map(|&(id, n)| (id, bonus.cost(n)))
                .collect();
            let mut remaining: i64 = pool.iter().map(|&(_, n)| n).sum();
            for _ in 0..bonus.lucky_quantity.min(remaining) {
                let mut pick = rng.gen_range(0..remaining);
                for (id, left) in &mut pool {
                    if pick < *left {
                        *left -= 1;
                        remaining -= 1;
                        add(&mut refunds, *id, 1);
                        break;
                    }
                    pick -= *left;
                }
            }
        }
        let lucky = !refunds.is_empty();
        let recovery = bonus.recovery.min(self.energy.1);
        if recovery > 0 && self.energy.0 == 11 {
            add(&mut refunds, self.energy.0, recovery);
        }
        (refunds, lucky)
    }
}

#[derive(Debug, Default)]
pub(super) struct Bonus {
    pub(super) success: f64,
    discount_bps: i64,
    lucky_chance: f64,
    lucky_quantity: i64,
    recovery: i64,
}

impl Bonus {
    pub(super) fn from_skills<'a>(
        activity: Activity,
        learned: impl Iterator<Item = &'a Value>,
    ) -> Self {
        use Activity::*;
        let mut bonus = Self::default();
        for row in learned {
            let value = row["spell_param1"].as_f64().unwrap_or_default();
            match (activity, num(row, "new_life_spell_effect_type", 0)) {
                (Cook, 0)
                | (Furniture, 18)
                | (Handicraft, 17)
                | (ProcessHandicraft, 21)
                | (Weave, 7)
                | (ProcessTextile, 6) => bonus.success += value,
                (Weave, 8) | (Handicraft, 22) | (Furniture, 25) => {
                    bonus.discount_bps += (value * 10_000.).round() as i64
                }
                (Weave | ProcessTextile, 9) | (Handicraft, 24) => {
                    bonus.lucky_chance = value;
                    bonus.lucky_quantity = row["spell_param2"].as_f64().unwrap_or_default() as i64;
                }
                (Weave | ProcessTextile, 10)
                | (Handicraft | ProcessHandicraft, 23)
                | (Furniture, 26) => bonus.recovery = value as i64,
                _ => {}
            }
        }
        bonus
    }

    // Only whole material units are saved. The original 1-unit requirements stay payable.
    fn cost(&self, n: i64) -> i64 {
        n - n * self.discount_bps.clamp(0, 9_999) / 10_000
    }
}

#[cfg(test)]
mod tests;
