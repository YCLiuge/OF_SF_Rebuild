use super::*;
use serde_json::Value;
pub(super) fn num(r: &Value, k: &str) -> u32 {
    r[k].as_u64().unwrap_or(0) as u32
}
pub(super) fn rows(root: &Path, file: &str, key: &str) -> Result<Vec<Value>> {
    let mut raw: Value = serde_json::from_slice(&std::fs::read(
        root.join("data").join(format!("{file}.json")),
    )?)?;
    let v = raw
        .get_mut(key)
        .with_context(|| format!("missing {file}.{key}"))?;
    let a = if v.is_array() {
        v
    } else {
        v.get_mut("datas").context("missing catalog rows")?
    };
    if let Value::Array(rows) = a.take() {
        Ok(rows)
    } else {
        anyhow::bail!("invalid catalog rows")
    }
}
fn by_id(data: Vec<Value>, key: &str) -> HashMap<u32, Value> {
    data.into_iter().map(|r| (num(&r, key), r)).collect()
}
fn array<'a>(v: &'a Value, k: &str) -> impl Iterator<Item = &'a Value> {
    v[k].as_array().into_iter().flatten()
}
pub(super) struct Goal {
    pub id: u32,
    pub event: u32,
    pub params: Vec<u32>,
    pub target: u32,
}
pub(super) struct Stage {
    pub mission: u32,
    pub scene: u32,
    pub revivals:u32,
    pub max_members:u32,
    pub fight_ms:i64,
    pub prior: u32,
    pub level: u32,
    pub reward: u32,
    pub star_limit: u32,
    pub timers:[u32;3],
    pub star_reward: u32,
    pub goals: Vec<Goal>,
    pub spawn: Vec<(pb::Vector3, pb::Vector3)>,
    pub monsters: HashMap<u32, HashSet<u32>>,
    pub coins: HashMap<u32, Option<(f64, f64, f64)>>,
    pub boxes: BTreeMap<u32, (u32, i32, u32)>,
}
impl Stage {
    pub(super) fn place_team(&self, team: &mut pb::SceneTeam) {
        for (index, character) in [&mut team.char1, &mut team.char2, &mut team.char3]
            .into_iter()
            .enumerate()
        {
            if let (Some(actor), Some((position, rotation))) =
                (character, self.spawn.get(index).or(self.spawn.first()))
            {
                actor.pos = Some(*position);
                actor.rot = Some(*rotation);
            }
        }
    }
}
pub struct Catalog {
    pub(super) abyss:super::abyss::Abyss,
    pub(super) sweep_config:super::sweep::Sweep,
    pub(super) boss_config:super::boss::Boss,
    pub(super) challenges:HashMap<u32,super::challenge::Course>,
    pub(super) stages: HashMap<u32, Stage>,
    pub(super) bosses: HashSet<u32>,
    world: HashMap<u32, Value>,
    pools: HashMap<u32, Value>,
    items: HashMap<u32, Value>,
}
impl Catalog {
    pub fn load(root: &Path) -> Result<Self> {
        super::loot::init(root)?;
        super::field::init(root)?;
        super::part_time::init(root)?;
        let mut maps = by_id(rows(root, "ScenesConfigAsset", "Dungeons")?, "ID");
        let charts = by_id(rows(root, "PrivateDungeonMap", "dungeons")?, "id");
        let boxes = by_id(rows(root, "TreasureBox", "treasure_box")?, "i_d");
        let quests = by_id(rows(root, "Dungeon", "dungeon_quest")?, "i_d");
        let achieves = by_id(rows(root, "Achieve", "achieve")?, "i_d");
        let bosses = rows(root, "DungeonMonsterTags", "monster_character_data")?
            .into_iter()
            .filter(|r| num(r, "new_tag") == 3)
            .map(|r| num(&r, "i_d"))
            .collect();
        let mut stages = HashMap::new();
        let vec3 = |v: &Value| {
            let n = |k: &str| (v[k].as_f64().unwrap_or(0.) * 100.).round_ties_even() as i32;
            pb::Vector3 {
                x: n("x"),
                y: n("y"),
                z: n("z"),
                ..Default::default()
            }
        };
        for cfg in rows(root, "Dungeon", "dungeon")? {
            let id = num(&cfg, "i_d");
            let m = maps.remove(&id).unwrap_or_default();
            let mut monster = HashMap::<u32, HashSet<u32>>::new();
            for r in array(&m, "MonsterInfos") {
                monster
                    .entry(num(r, "Index"))
                    .or_default()
                    .insert(num(r, "UnitID"));
            }
            let chart: HashMap<_, _> = charts
                .get(&id)
                .into_iter()
                .flat_map(|v| array(v, "coins"))
                .map(|v| {
                    (
                        num(v, "index"),
                        (
                            v["x"].as_f64().unwrap_or(0.),
                            v["z"].as_f64().unwrap_or(0.),
                            v["radius"].as_f64().unwrap_or(0.),
                        ),
                    )
                })
                .collect();
            let goals = quests
                .get(&num(&cfg, "dengeon_quest_i_d"))
                .into_iter()
                .flat_map(|q| array(q, "dungeon_quest_group_info"))
                .filter_map(|row| {
                    let aid = num(row, "achieve_condition_i_d");
                    let rule = achieves.get(&aid)?;
                    Some(Goal {
                        id: aid,
                        event: num(rule, "new_achieve_condition"),
                        target: num(rule, "count_param"),
                        params: array(rule, "param")
                            .filter_map(Value::as_u64)
                            .map(|i| i as u32)
                            .collect(),
                    })
                })
                .collect();
            stages.insert(
                id,
                Stage {
                    mission: num(&cfg, "new_mission_type"),
                    scene: num(&cfg, "scene_i_d"),
                    revivals:num(&cfg,"respawn_times"),
                    max_members:cfg["use_character_max_number"].as_u64().unwrap_or(3) as u32,
                    fight_ms:i64::from(num(&cfg,"fight_time"))*1000,
                    prior: num(&cfg, "dungeon_i_d"),
                    level: num(&cfg, "need_player_level"),
                    reward: num(&cfg, "reward_i_d"),
                    star_limit: num(&cfg, "star_timer3"),
                    timers:["star_timer1","star_timer2","star_timer3"].map(|k|num(&cfg,k)),
                    star_reward: num(&cfg, "star_reward_i_d"),
                    goals,
                    monsters: monster,
                    coins: array(&m, "CoinInfos")
                        .map(|c| {
                            let idx = num(c, "Index");
                            (idx, chart.get(&idx).copied())
                        })
                        .collect(),
                    boxes: array(&m, "CollectionTreasureInfos")
                        .filter_map(|b| {
                            let idx = num(b, "Index");
                            let id = num(b, "ID");
                            let cfg = boxes.get(&id)?;
                            Some((
                                idx,
                                (
                                    id,
                                    num(cfg, "new_treasure_box_type") as i32,
                                    num(cfg, "new_treasure_box_reward_type"),
                                ),
                            ))
                        })
                        .collect(),
                    spawn: array(&m, "Born")
                        .map(|b| (vec3(&b["Position"]), vec3(&b["Rotation"])))
                        .collect(),
                },
            );
        }
        Ok(Self {
            abyss:super::abyss::Abyss::load(root,&achieves)?,
            boss_config:super::boss::Boss::load(root,&achieves)?,
            sweep_config:super::sweep::Sweep::load(root)?,
            challenges:super::challenge::catalog(root)?,
            stages,
            bosses,
            world: by_id(rows(root, "Reward", "world_level_pool")?, "i_d"),
            pools: by_id(rows(root, "Reward", "reward_pool")?, "i_d"),
            items: by_id(rows(root, "Reward", "reward_item_pool")?, "i_d"),
        })
    }
    pub(super) fn rewards(&self, id: u32, world: u32, level: u32) -> Vec<(u32, i64)> {
        use rand::Rng;
        let mut amounts = BTreeMap::new();
        let mut rng = rand::thread_rng();
        let groups = |w: u32| {
            self.world
                .get(&id)
                .into_iter()
                .flat_map(|g| array(g, "world_level_pool_group"))
                .filter(|g| num(g, "world_level") == w)
                .map(|g| num(g, "pool_i_d"))
                .collect::<Vec<_>>()
        };
        let mut pools = groups(world);
        if pools.is_empty() {
            pools = groups(0)
        }
        if pools.is_empty() {
            pools.push(id)
        }
        for p in pools {
            let mut ids: Vec<_> = self
                .pools
                .get(&p)
                .into_iter()
                .flat_map(|g| array(g, "reward_pool_group"))
                .map(|r| num(r, "reward_pool_group_i_d"))
                .collect();
            if ids.is_empty() {
                ids.push(p)
            }
            for i in ids {
                for r in self
                    .items
                    .get(&i)
                    .into_iter()
                    .flat_map(|g| array(g, "reward_item_pool_group"))
                {
                    let max = num(r, "max_level_limit");
                    if level < num(r, "min_level_limit") || (max != 0 && level > max) {
                        continue;
                    }
                    let lo = r["item_min_count"].as_i64().unwrap_or(1);
                    let hi = r["item_max_count"].as_i64().unwrap_or(lo);
                    if hi >= lo && lo >= 0 {
                        let count = rng.gen_range(lo..=hi);
                        if count > 0 {
                            *amounts.entry(num(r, "item_i_d")).or_insert(0i64) += count;
                        }
                    }
                }
            }
        }
        amounts.into_iter().collect()
    }
}
