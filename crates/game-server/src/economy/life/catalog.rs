use super::crafts::recipe::Recipe;
use super::*;
pub(super) struct Career {
    pub plans: Map<u32, Recipe>,
    pub processing_outputs: Vec<i64>,
    pub levels: Map<u32, Value>,
    pub recipes: Map<u32, Value>,
    pub skills: Map<u32, Vec<Value>>,
    pub skill_order: Vec<u32>,
    pub prizes: Map<u32, u32>,
    pub goals: Set<u32>,
    pub prefix: &'static str,
    pub level_tasks: &'static str,
    pub recipe_tasks: &'static str,
    pub need_level: &'static str,
}
pub(super) struct Rules {
    pub careers: Map<i32, Career>,
    pub goals: Map<u32, Value>,
    pub fast_id: u32,
    pub fast_rate: i64,
    pub angling: fishing::Resources,
}
static RULES: OnceLock<Rules> = OnceLock::new();
pub(super) fn get() -> Result<&'static Rules, sqlx::Error> {
    RULES.get().ok_or_else(|| invalid("life rules missing"))
}
pub(super) fn num(row: &Value, key: &str, default: u32) -> u32 {
    row[key]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(default)
}
pub(super) fn list<'a>(row: &'a Value, key: &str) -> &'a [Value] {
    row[key].as_array().map(Vec::as_slice).unwrap_or_default()
}
pub(super) fn sheet(dir: &Path, file: &str) -> Result<Value, sqlx::Error> {
    serde_json::from_slice(&std::fs::read(
        dir.join("data").join(format!("{file}.json")),
    )?)
    .map_err(|_| invalid("invalid life resource"))
}
pub(super) fn table(v: &Value, name: &str) -> Map<u32, Value> {
    list(&v[name], "datas")
        .iter()
        .filter(|r| num(r, "i_d", 0) > 0)
        .map(|r| (num(r, "i_d", 0), r.clone()))
        .collect()
}
pub(in crate::economy) fn load(dir: &Path) -> Result<(), sqlx::Error> {
    let defs = [
        (
            "Cooking",
            "cook",
            "cook_food",
            "cook_level",
            "cook_level_quest",
            "cook_food_quest_rewards",
            "need_cook_level",
        ),
        (
            "Fishing",
            "fishing",
            "fishing_info",
            "fishing_level",
            "fishing_level_quest",
            "fish_achieve_rewards",
            "need_fish_level",
        ),
        (
            "Make",
            "make",
            "make_item",
            "make_level",
            "make_level_achieve",
            "make_achieve_rewards",
            "need_make_level",
        ),
        (
            "Handicraft",
            "handicraft",
            "handicraft_item",
            "handicraft_level",
            "handicraft_level_achieve",
            "handicraft_achieve_rewards",
            "need_handicraft_level",
        ),
        (
            "Spin",
            "spin",
            "spin_item",
            "spin_level",
            "spin_level_achieve",
            "spin_achieve_rewards",
            "need_spin_level",
        ),
        (
            "LifeGather",
            "life_gather",
            "life_gather_item",
            "life_gather",
            "",
            "life_gather_achieve_rewards",
            "need_gather_level",
        ),
    ];
    let mut careers = Map::new();
    for (k, (file, prefix, items, level, level_tasks, recipe_tasks, need_level)) in
        defs.into_iter().enumerate()
    {
        let v = sheet(dir, file)?;
        let recipes = table(&v, items);
        let kind = (k + 1) as i32;
        let plans: Map<_, _> = recipes
            .iter()
            .filter_map(|(&id, row)| Recipe::compile(kind, prefix, row).map(|plan| (id, plan)))
            .collect();
        let processing_outputs = plans
            .values()
            .filter(|plan| plan.activity.processing())
            .map(|plan| i64::from(plan.output))
            .collect::<Set<_>>()
            .into_iter()
            .collect();
        let levels = table(&v, level);
        let spell = list(&v[format!("{prefix}_spell")], "datas");
        let skill_order = spell
            .iter()
            .map(|r| num(r, "i_d", 0))
            .filter(|i| *i > 0)
            .collect::<Vec<_>>();
        let skills = spell
            .iter()
            .filter(|r| num(r, "i_d", 0) > 0)
            .map(|r| {
                (
                    num(r, "i_d", 0),
                    list(r, &format!("{prefix}_spell_items")).to_vec(),
                )
            })
            .collect::<Map<_, _>>();
        let prizes = recipes
            .values()
            .flat_map(|r| list(r, recipe_tasks))
            .map(|g| (num(g, "achieve_condition_i_d", 0), num(g, "reward_i_d", 0)))
            .collect::<Map<_, _>>();
        let mut goals = prizes.keys().copied().collect::<Set<_>>();
        goals.extend(
            levels
                .values()
                .flat_map(|r| list(r, level_tasks))
                .map(|g| num(g, "achieve_condition_i_d", 0)),
        );
        if levels.is_empty() || skills.is_empty() {
            return Err(invalid("missing profession training data"));
        }
        careers.insert(
            kind,
            Career {
                plans,
                processing_outputs,
                levels,
                recipes,
                skills,
                skill_order,
                prizes,
                goals,
                prefix,
                level_tasks,
                recipe_tasks,
                need_level,
            },
        );
    }
    let config = sheet(dir, "GlobalConfig")?;
    restaurant::load(dir, &config)?;
    field::load(dir)?;
    let (id, rate) = list(&config["config"], "datas")
        .iter()
        .find(|r| r["key"] == "ClearCDByItemConfig")
        .and_then(|r| r["values"][0].as_str()?.split_once(':'))
        .ok_or_else(|| invalid("missing accelerated study price"))?;
    let goals = table(&sheet(dir, "Achieve")?, "achieve");
    let angling = fishing::resources(dir, &goals)?;
    RULES
        .set(Rules {
            careers,
            goals,
            angling,
            fast_id: id.parse().map_err(|_| invalid("invalid study currency"))?,
            fast_rate: rate.parse().map_err(|_| invalid("invalid study rate"))?,
        })
        .map_err(|_| invalid("duplicate life rules"))
}
