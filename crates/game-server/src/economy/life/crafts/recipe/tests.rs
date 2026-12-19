use super::*;
use rand::{rngs::StdRng, SeedableRng};
use serde_json::json;

fn effect(id: u32, v: f64, n: u32) -> Value {
    json!({"new_life_spell_effect_type":id,"spell_param1":v,"spell_param2":n})
}

#[test]
fn skill_sets_distinguish_materials_from_finished_products() {
    use Activity::*;
    let learned = [
        effect(0, 0.13, 0),
        effect(6, 0.06, 0),
        effect(7, 0.07, 0),
        effect(8, 0.20, 0),
        effect(9, 0.2, 5),
        effect(10, 10., 0),
        effect(17, 0.17, 0),
        effect(18, 0.18, 0),
        effect(21, 0.21, 0),
        effect(22, 0.12, 0),
        effect(23, 8., 0),
        effect(24, 0.19, 3),
        effect(25, 0.14, 0),
        effect(26, 6., 0),
    ];
    for (activity, chance, cost, qty, recovery, event) in [
        (Cook, 0.13, 100, 0, 0, 22),
        (Weave, 0.07, 80, 5, 10, 48),
        (ProcessTextile, 0.06, 100, 5, 10, 51),
        (Handicraft, 0.17, 88, 3, 8, 46),
        (ProcessHandicraft, 0.21, 100, 0, 8, 49),
        (Furniture, 0.18, 86, 0, 6, 47),
    ] {
        let b = Bonus::from_skills(activity, learned.iter());
        assert_eq!(
            (
                b.success,
                b.cost(100),
                b.lucky_quantity,
                b.recovery,
                activity.event()
            ),
            (chance, cost, qty, recovery, event),
            "{activity:?}"
        );
    }
}

#[test]
fn authored_type_beats_inventory_tag_and_recipe_id() {
    let finished = Recipe::compile(
        4,
        "handicraft",
        &json!({"i_d":5052001,"get_item_i_d":5052001}),
    )
    .unwrap();
    let material = Recipe::compile(
        4,
        "handicraft",
        &json!({"i_d":2001000010,"get_item_i_d":200100001,"new_handicraft_type":1}),
    )
    .unwrap();
    assert_eq!(finished.activity, Activity::Handicraft);
    assert_eq!(material.activity, Activity::ProcessHandicraft);
    assert_eq!(material.keys, [200100001]);
    let spin = Recipe::compile(
        5,
        "spin",
        &json!({"new_spin_type":1,"get_item_i_d":5032020}),
    )
    .unwrap();
    assert_eq!(spin.activity, Activity::ProcessTextile);
    assert!(!spin.keys.contains(&i64::from(TICKET)));
}

#[test]
fn savings_are_calculated_once_per_stock_item() {
    let row = json!({"need_formula_item_i_d":4,"get_item_i_d":4,"need_item_i_d":11,"need_item_count":30,
        "spin_items":[{"item_i_d":51,"item_count":2},{"item_i_d":52,"item_count":1},{"item_i_d":51,"item_count":3}]});
    let plan = Recipe::compile(5, "spin", &row).unwrap();
    let b = Bonus::from_skills(plan.activity, [effect(8, 0.2, 0)].iter());
    assert_eq!(plan.costs(&b), [(11, 30), (51, 4), (52, 1)]);
    assert_eq!(plan.keys, [4, 11, 51, 52, 107]);
    assert_eq!((b.cost(1), b.cost(4), b.cost(5), b.cost(10)), (1, 4, 4, 8));
}

#[test]
fn lucky_returns_are_bounded_by_actual_debits_even_for_one_energy() {
    let row = json!({"need_item_i_d":11,"need_item_count":1,"spin_items":[
        {"item_i_d":51,"item_count":5},{"item_i_d":52,"item_count":1},{"item_i_d":53,"item_count":1}]});
    let plan = Recipe::compile(5, "spin", &row).unwrap();
    let mut rng = StdRng::seed_from_u64(1218);
    for (chance, qty, expected) in [(0., 5, 0), (1., 5, 5), (1., 8, 6)] {
        let b = Bonus::from_skills(
            plan.activity,
            [
                effect(8, 0.2, 0),
                effect(9, chance, qty),
                effect(10, 10., 0),
            ]
            .iter(),
        );
        assert_eq!(plan.refunds(&b, false, &mut rng), (vec![], false));
        let costs: Map<_, _> = plan.costs(&b).into_iter().collect();
        for _ in 0..256 {
            let (refund, lucky) = plan.refunds(&b, true, &mut rng);
            assert_eq!(lucky, expected > 0);
            let rows = refund.len();
            let returns: Map<_, _> = refund.into_iter().collect();
            assert_eq!(returns.len(), rows);
            assert_eq!(returns[&11], 1);
            assert!(returns.iter().all(|(id, n)| *n > 0 && *n <= costs[id]));
            assert_eq!(returns.values().sum::<i64>(), expected + 1);
        }
    }
}

#[test]
fn failed_dish_keeps_its_own_refund_rule() {
    let dish = Recipe::compile(
        1,
        "cook",
        &json!({"need_item_i_d":11,"need_item_count":2,
        "cook_food_items":[{"food_item_i_d":1,"food_item_count":2}]}),
    )
    .unwrap();
    let b = Bonus::default();
    assert_eq!(dish.costs(&b), [(1, 2), (11, 2)]);
    assert_eq!(
        dish.refunds(&b, false, &mut StdRng::seed_from_u64(3)),
        (vec![(1, 2)], false)
    );
}
