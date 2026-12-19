//! Stage one complete bill in memory. Only the caller commits the trade.
use super::recipe::{Activity, Bonus, Recipe, FAILED_DISH, TICKET, TICKETS_PER_OUTFIT};
use super::*;

pub(super) struct Settlement {
    pub result: pb::LifeCommonResult,
    pub product: u32,
    pub order: Vec<(u32, i64)>,
}

pub(super) fn settle(
    trade: &mut Trade,
    kind: i32,
    recipe: &Recipe,
    bonus: &Bonus,
    rng: &mut impl Rng,
) -> Result<Settlement, i32> {
    let catalog = items::get().map_err(|_| 12)?;
    let cooking = recipe.activity == Activity::Cook;
    let woven_copy = recipe.activity == Activity::Weave
        && recipe.formula == recipe.output
        && catalog
            .items
            .get(&recipe.output)
            .is_some_and(|item| item.tag == 21);
    if woven_copy {
        // The same outfit unlocks its recipe. It is neither a stack nor a cost.
        if trade.outfit(recipe.output).is_none() {
            return Err(1404);
        }
    } else if recipe.formula != 0 && trade.balance(recipe.formula) < 1 {
        return Err(13);
    }
    let mut order = recipe.costs(bonus);
    pay(trade, &order)?;

    let success = rng.gen_bool((recipe.probability + bonus.success).clamp(0., 1.));
    let product = if cooking && !success {
        FAILED_DISH
    } else {
        recipe.output
    };
    let item = catalog.items.get(&product).ok_or(3)?;
    if matches!(item.tag, 2 | 3 | 5 | 7 | 17 | 53 | 56) || trade.balance(product) >= u32::MAX.into()
    {
        return Err(3);
    }

    let (refunds, lucky) = recipe.refunds(bonus, success, rng);
    let mut result = pb::LifeCommonResult {
        life_type: kind,
        is_success: success,
        is_lucky_return: lucky,
        ..Default::default()
    };
    for (id, n) in refunds {
        trade.change(id, n)?;
        result.skill_return_items.push(pb::BaseItem {
            item_id: id,
            num: n,
            ..Default::default()
        });
    }
    if cooking || success {
        if woven_copy {
            crate::economy::dye::unlock_woven(trade.outfit_mut(product)?)?;
        } else {
            trade.grant(product, None)?;
        }
        // A result contains deltas; the separate 1400 carries final inventory values.
        result
            .result_items
            .push(delta(trade.current(product).ok_or(3)?.clone(), 1));
        add(&mut order, product, 0);
        if woven_copy {
            trade.change(TICKET, TICKETS_PER_OUTFIT)?;
            result.result_items.push(delta(
                trade.current(TICKET).ok_or(3)?.clone(),
                TICKETS_PER_OUTFIT,
            ));
            add(&mut order, TICKET, 0);
        }
    }
    Ok(Settlement {
        result,
        product,
        order,
    })
}
