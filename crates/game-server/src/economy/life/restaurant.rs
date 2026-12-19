use super::*;
use rand::{rngs::OsRng, seq::SliceRandom, Rng};
use serde::{Deserialize, Serialize};
type Table = Map<u32, Value>;
struct Theme {
    quests: Table,
    bags: Table,
    foods: Table,
    pools: Table,
    stages: Table,
    first: u32,
    coin: u32,
}
struct Menu {
    themes: Map<u32, Theme>,
    weight: u32,
    limit: u32,
    step: u32,
}
static MENU: OnceLock<Menu> = OnceLock::new();
fn menu() -> Result<&'static Menu, sqlx::Error> {
    MENU.get()
        .ok_or_else(|| invalid("restaurant catalog missing"))
}
pub(super) fn load(path: &Path, config: &Value) -> Result<(), sqlx::Error> {
    let data = catalog::sheet(path, "RestaurantGame")?;
    let group = |tab: &str, field: &str| -> Map<u32, Table> {
        catalog::table(&data, tab)
            .into_iter()
            .map(|(id, r)| {
                (
                    id,
                    list(&r, &format!("{tab}_group_info"))
                        .iter()
                        .map(|v| (num(v, field, 0), v.clone()))
                        .collect(),
                )
            })
            .collect()
    };
    let mut qs = group("restaurant_game_quest", "game_quest_i_d");
    let mut bag = group("restaurant_desk_bag", "bag_i_d");
    let mut food = group("restaurant_game_food", "food_i_d");
    let stages = catalog::table(&data, "restaurant_dungeon");
    let all_pools = catalog::table(&data, "restaurant_random_pool");
    let mut themes = Map::new();
    for (id, quests) in std::mem::take(&mut qs) {
        let foods = food.remove(&id).unwrap_or_default();
        let bags = bag.remove(&id).unwrap_or_default();
        let wanted = quests
            .values()
            .filter(|q| num(q, "new_restaurant_game_quest_type", 0) == 0)
            .map(|q| num(q, "param", 0))
            .collect::<Set<_>>();
        let stages = stages
            .iter()
            .filter(|(id, _)| wanted.contains(id))
            .map(|(id, r)| (*id, r.clone()))
            .collect::<Table>();
        let roots = stages
            .iter()
            .filter(|(_, r)| num(r, "unlock_dungeon_i_d", 0) == 0 && !flag(r, "is_refresh"))
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        let coins = quests
            .values()
            .map(|r| num(r, "game_coin_i_d", 0))
            .filter(|k| *k != 0)
            .collect::<Set<_>>();
        let pools = all_pools
            .iter()
            .filter(|(_, r)| num(r, "activity_i_d", 0) == id)
            .map(|(id, r)| (*id, r.clone()))
            .collect::<Table>();
        if roots.len() == 1
            && coins.len() == 1
            && wanted.len() == stages.len()
            && !pools.is_empty()
            && !foods.is_empty()
            && !bags.is_empty()
        {
            themes.insert(
                id,
                Theme {
                    quests,
                    bags,
                    foods,
                    pools,
                    stages,
                    first: roots[0],
                    coin: *coins.first().unwrap(),
                },
            );
        }
    }
    let setting = |key| {
        list(&config["config"], "datas")
            .iter()
            .find(|v| v["key"] == key)
            .and_then(|v| v["values"][0].as_str()?.parse().ok())
            .ok_or_else(|| invalid("restaurant chance rule missing"))
    };
    MENU.set(Menu {
        themes,
        weight: setting("RestaurantGameBaseWeight")?,
        limit: setting("RestaurantGameWeightLimit")?,
        step: setting("RestaurantGameWeightNumber")?,
    })
    .map_err(|_| invalid("duplicate restaurant rules"))
}
fn flag(v: &Value, k: &str) -> bool {
    v[k].as_bool().unwrap_or(false) || num(v, k, 0) != 0
}
#[derive(Serialize, Deserialize, Default)]
struct State {
    day: String,
    stage: u32,
    customers: Vec<(u32, u32)>,
    board: Map<u32, u32>,
    completed: Vec<u32>,
    rewards: Vec<u32>,
    daily_rewards: Vec<u32>,
    last_clear: String,
    weight: u32,
}
fn orders(c: &Theme, stage: u32) -> Result<Vec<(u32, u32)>, sqlx::Error> {
    let stage = c
        .stages
        .get(&stage)
        .ok_or_else(|| invalid("invalid restaurant stage"))?;
    list(stage, "restaurant_dungeon_group_info")
        .iter()
        .map(|q| {
            let matching = c
                .foods
                .iter()
                .filter(|(_, f)| {
                    f["food_type"] == q["food_type"] && f["food_level"] == q["food_level"]
                })
                .map(|(id, _)| *id)
                .collect::<Vec<_>>();
            Ok((
                *matching
                    .choose(&mut OsRng)
                    .ok_or_else(|| invalid("empty restaurant menu"))?,
                num(q, "order_quantity", 0),
            ))
        })
        .collect()
}
impl State {
    fn open(&self, c: &Theme, key: u32) -> bool {
        c.bags.get(&key).is_some_and(|r| {
            num(r, "unlock_dungon_i_d", 0) == 0
                || self.completed.contains(&num(r, "unlock_dungon_i_d", 0))
        })
    }
    fn tile(&self, c: &Theme, index: u32) -> pb::RestaurantGameGridInfo {
        pb::RestaurantGameGridInfo {
            index,
            food: self.board.get(&index).copied().unwrap_or_default(),
            is_un_lock: self.open(c, index),
        }
    }
    fn progress(&self, q: &Value) -> i32 {
        let daily = flag(q, "is_refresh");
        if (if daily {
            &self.daily_rewards
        } else {
            &self.rewards
        })
        .contains(&num(q, "game_quest_i_d", 0))
        {
            return 3;
        }
        let achieved = if num(q, "new_restaurant_game_quest_type", 0) == 1 {
            true
        } else if daily {
            self.last_clear == self.day
        } else {
            self.completed.contains(&num(q, "param", 0))
        };
        if achieved {
            2
        } else {
            1
        }
    }
    fn stage_view(&self, c: &Theme) -> pb::RestaurantGameDungeonInfo {
        pb::RestaurantGameDungeonInfo {
            dungeon_id: self.stage,
            customer_list: self
                .customers
                .iter()
                .enumerate()
                .map(|(n, p)| pb::RestaurantGameCustomerInfo {
                    customer_index: n as u32 + 1,
                    food: p.0,
                    status: p.1 == 0,
                })
                .collect(),
            question_info: c
                .quests
                .iter()
                .map(|(id, q)| pb::RestaurantGameQuestInfo {
                    quest_id: *id,
                    status: self.progress(q),
                })
                .collect(),
        }
    }
}
pub(super) async fn import(tx: &mut Tx<'_>, uid: i64, v: &Value) -> Result<(), sqlx::Error> {
    for row in v["restaurant"].as_array().into_iter().flatten() {
        let id = row[0]
            .as_i64()
            .ok_or_else(|| invalid("invalid archived restaurant"))?;
        let state: State = serde_json::from_value(row[1].clone())
            .map_err(|_| invalid("invalid archived restaurant state"))?;
        save(tx, uid, id as u32, &state).await?;
    }
    Ok(())
}
async fn save(tx: &mut Tx<'_>, uid: i64, id: u32, s: &State) -> Result<(), sqlx::Error> {
    let raw = serde_json::to_vec(s).map_err(|_| invalid("invalid restaurant state"))?;
    sqlx::query("INSERT INTO of_native_restaurant VALUES($1,$2,$3) ON CONFLICT(uid,activity) DO UPDATE SET state=excluded.state").bind(uid).bind(i64::from(id)).bind(raw).execute(&mut **tx).await?;
    Ok(())
}
async fn balances(
    tx: &mut Tx<'_>,
    uid: i64,
    amounts: &[(u32, i64)],
    items: &mut Vec<pb::ItemDetail>,
    out: &mut Frames,
) -> Result<i32, sqlx::Error> {
    let mut t = Trade::load(
        tx,
        uid,
        &amounts.iter().map(|r| i64::from(r.0)).collect::<Vec<_>>(),
    )
    .await?;
    for &(id, n) in amounts {
        if n != 0 {
            let d = match t.change_i64(id, n) {
                Ok(d) => d,
                Err(s) => return Ok(if s == 1350 { 3 } else { s }),
            };
            if n > 0 {
                let mut d = d;
                d.extra_quality = crate::economy::catalog::get()?.items[&id].quality;
                items.push(d);
            }
        }
    }
    let mut pack = t.save(tx, uid).await?;
    order(&mut pack, amounts);
    if !pack.items.is_empty() {
        out.push((1400, 0, pack.encode_to_vec()));
    }
    Ok(OK)
}
async fn operate(
    tx: &mut Tx<'_>,
    uid: i64,
    c: &Theme,
    s: &mut State,
    q: pb::RestaurantGameOperateReq,
    r: &mut pb::RestaurantGameOperateRsp,
    out: &mut Frames,
) -> Result<i32, sqlx::Error> {
    let mut changes = vec![];
    match q.r#type {
        1 => {
            let Some(pool) = (if q.buy_pool_id == 0 {
                c.pools.values().next()
            } else {
                c.pools.get(&q.buy_pool_id)
            }) else {
                return Ok(12);
            };
            let Some(&target) = c
                .bags
                .keys()
                .find(|k| s.open(c, **k) && !s.board.contains_key(k))
            else {
                return Ok(1740);
            };
            let choices = list(pool, "restaurant_random_pool_group_info")
                .iter()
                .map(|f| num(f, "food_id", 0))
                .filter(|k| c.foods.contains_key(k))
                .collect::<Vec<_>>();
            let Some(&food) = choices.choose(&mut OsRng) else {
                return Ok(12);
            };
            let cost = OsRng.gen_range(num(pool, "rate_min", 0)..=num(pool, "rate_max", 0));
            let code = balances(
                tx,
                uid,
                &[(c.coin, -i64::from(cost))],
                &mut r.item_details,
                out,
            )
            .await?;
            if code != OK {
                return Ok(code);
            }
            changes.push((target, food));
        }
        2 | 3 => {
            if q.grid.is_empty() || q.grid.iter().collect::<Set<_>>().len() != q.grid.len() {
                return Ok(3);
            }
            if q.grid.iter().any(|i| !s.open(c, *i)) {
                return Ok(1741);
            }
            if q.grid.iter().any(|i| !s.board.contains_key(i)) {
                return Ok(1744);
            }
            changes = q.grid.iter().map(|k| (*k, 0u32)).collect();
            let dishes = q.grid.iter().map(|k| s.board[k]).collect::<Vec<_>>();
            if q.r#type == 2 {
                if dishes.len() < 2 || dishes.iter().any(|id| *id != dishes[0]) {
                    return Ok(1742);
                }
                let food = c
                    .foods
                    .get(&dishes[0])
                    .ok_or_else(|| invalid("unknown archived dish"))?;
                let mut target = num(food, "synthetic_target", 0);
                if target == 0 {
                    return Ok(1743);
                }
                if let special @ 1..=u32::MAX = num(food, "synthesis_special_food_i_d", 0) {
                    if OsRng.gen_range(1..=100) <= s.weight {
                        target = special;
                        s.weight = menu()?.weight;
                    } else {
                        s.weight = s.weight.saturating_add(menu()?.step).min(menu()?.limit);
                    }
                }
                changes.last_mut().unwrap().1 = target;
            } else {
                let mut refund = 0i64;
                for id in dishes {
                    let f = c
                        .foods
                        .get(&id)
                        .ok_or_else(|| invalid("unknown archived dish"))?;
                    refund += i64::from(OsRng.gen_range(
                        num(f, "recycling_price_min", 0)..=num(f, "recycling_price_max", 0),
                    ));
                }
                let code = balances(tx, uid, &[(c.coin, refund)], &mut r.item_details, out).await?;
                if code != OK {
                    return Ok(code);
                }
            }
        }
        _ => return Ok(3),
    }
    for (idx, id) in changes {
        if id == 0 {
            s.board.remove(&idx);
        } else {
            s.board.insert(idx, id);
        }
        r.grid.push(s.tile(c, idx));
    }
    Ok(OK)
}
fn eat(
    c: &Theme,
    s: &mut State,
    q: pb::RestaurantGameEatReq,
    r: &mut pb::RestaurantGameEatRsp,
) -> Result<i32, sqlx::Error> {
    let index = q.customer_index.wrapping_sub(1) as usize;
    let Some(&(id, n)) = s.customers.get(index) else {
        return Ok(3);
    };
    if n == 0 {
        return Ok(1745);
    }
    if !s.open(c, q.grid) || s.board.get(&q.grid) != Some(&id) {
        return Ok(1746);
    }
    s.board.remove(&q.grid);
    s.customers[index].1 -= 1;
    let mut changed = Set::from([q.grid]);
    if s.customers.iter().all(|r| r.1 == 0) {
        if !s.completed.contains(&s.stage) {
            s.completed.push(s.stage);
            changed.extend(
                c.bags
                    .iter()
                    .filter(|(_, r)| num(r, "unlock_dungon_i_d", 0) == s.stage)
                    .map(|(k, _)| *k),
            );
        }
        let stage = c
            .stages
            .get(&s.stage)
            .ok_or_else(|| invalid("unknown archived restaurant stage"))?;
        if flag(stage, "is_refresh") {
            s.last_clear = s.day.clone()
        } else if let Some((&next, _)) = c
            .stages
            .iter()
            .find(|(_, r)| num(r, "unlock_dungeon_i_d", 0) == s.stage)
        {
            s.stage = next;
            s.customers = orders(c, next)?;
        }
    }
    r.grid = changed.iter().map(|i| s.tile(c, *i)).collect();
    r.customer_index = q.customer_index;
    r.dungeon_info = Some(s.stage_view(c));
    Ok(OK)
}
pub(super) async fn handle(db: &PgPool, p: &Peer, q: &Packet) -> Result<Frames, sqlx::Error> {
    let id = match q.msg_id {
        2731 => decode::<pb::RestaurantGameInfoReq>(&q.body)?.activity_id,
        2733 => decode::<pb::RestaurantGameOperateReq>(&q.body)?.activity_id,
        2735 => decode::<pb::RestaurantGameEatReq>(&q.body)?.activity_id,
        2739 => decode::<pb::RestaurantGameQuestRewardReq>(&q.body)?.activity_id,
        _ => return Err(invalid("unknown restaurant request")),
    };
    let uid = i64::from(p.player.uid);
    let mut tx = db.begin().await?;
    let session = operation_session(&mut tx, uid, p.player.epoch).await?;
    let receipt = Receipt::new(uid, session, q);
    let mutation = q.msg_id != 2731;
    if mutation {
        if let Some(raw) = receipt.prior(&mut tx).await? {
            tx.commit().await?;
            return Ok(vec![(q.msg_id + 1, q.packet_id, raw)]);
        }
    }
    let (day,selected):(String,Option<i64>)=sqlx::query_as("WITH p AS (SELECT settings::jsonb->'plaza' AS p FROM of_native_econ_event_policy), clock AS (SELECT transaction_timestamp() AT TIME ZONE 'Asia/Shanghai' AS now) SELECT to_char(now-interval '5 hours','YYYY-MM-DD'),(SELECT (p->>'arcade')::bigint FROM p WHERE to_char(now,'YYYY-MM-DD HH24:MI:SS') BETWEEN p->>'opens_at' AND p->>'closes_at') FROM clock").fetch_one(&mut *tx).await?;
    let mut out = vec![];
    let c = menu()?.themes.get(&id);
    let status = if selected.is_some_and(|x| x != i64::from(id)) {
        310
    } else if c.is_none() {
        12
    } else {
        OK
    };
    let mut state = State::default();
    if let Some(c) = c.filter(|_| status == OK) {
        let old: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT state FROM of_native_restaurant WHERE uid=$1 AND activity=$2",
        )
        .bind(uid)
        .bind(i64::from(id))
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(b) = old {
            state = serde_json::from_slice(&b).map_err(|_| invalid("invalid restaurant state"))?;
            if state.day != day {
                state.day = day.clone();
                state.daily_rewards.clear();
                if c.stages
                    .get(&state.stage)
                    .is_some_and(|r| flag(r, "is_refresh"))
                {
                    state.customers = orders(c, state.stage)?;
                }
                save(&mut tx, uid, id, &state).await?;
                out.push((
                    2738,
                    0,
                    pb::RestaurantGameDayNotice {
                        status: OK,
                        activity_id: id,
                        dungeon_info: Some(state.stage_view(c)),
                    }
                    .encode_to_vec(),
                ));
            }
        } else {
            state = State {
                day,
                stage: c.first,
                customers: orders(c, c.first)?,
                weight: menu()?.weight,
                ..Default::default()
            };
            save(&mut tx, uid, id, &state).await?;
        }
    }
    let mut sp = tx.begin().await?;
    let mut events = vec![];
    let (code, raw) = match q.msg_id {
        2731 => {
            let mut r = pb::RestaurantGameInfoRsp {
                activity_id: id,
                status,
                ..Default::default()
            };
            if let Some(c) = c.filter(|_| status == OK) {
                r.grid_list = c.bags.keys().map(|k| state.tile(c, *k)).collect();
                r.dungeon_info = Some(state.stage_view(c));
            }
            (r.status, r.encode_to_vec())
        }
        2733 => {
            let mut r = pb::RestaurantGameOperateRsp {
                activity_id: id,
                status,
                ..Default::default()
            };
            if let Some(c) = c.filter(|_| status == OK) {
                r.status = operate(
                    &mut sp,
                    uid,
                    c,
                    &mut state,
                    decode(&q.body)?,
                    &mut r,
                    &mut events,
                )
                .await?;
            }
            (r.status, r.encode_to_vec())
        }
        2735 => {
            let mut r = pb::RestaurantGameEatRsp {
                activity_id: id,
                status,
                ..Default::default()
            };
            if let Some(c) = c.filter(|_| status == OK) {
                r.status = eat(c, &mut state, decode(&q.body)?, &mut r)?;
            }
            (r.status, r.encode_to_vec())
        }
        _ => {
            let mut r = pb::RestaurantGameQuestRewardRsp {
                activity_id: id,
                status,
                ..Default::default()
            };
            if let Some(c) = c.filter(|_| status == OK) {
                let key = decode::<pb::RestaurantGameQuestRewardReq>(&q.body)?.quest_id;
                r.status = 'reward: {
                    let Some(goal) = c.quests.get(&key) else {
                        break 'reward 12;
                    };
                    let v = state.progress(goal);
                    r.quest = Some(pb::RestaurantGameQuestInfo {
                        quest_id: key,
                        status: v,
                    });
                    if v == 3 {
                        break 'reward 207;
                    }
                    if v != 2 {
                        break 'reward 2;
                    }
                    let amounts = [
                        (
                            num(goal, "game_coin_i_d", 0),
                            i64::from(num(goal, "game_coin", 0)),
                        ),
                        (
                            num(goal, "game_integral_item", 0),
                            i64::from(num(goal, "game_integral", 0)),
                        ),
                    ];
                    let code =
                        balances(&mut sp, uid, &amounts, &mut r.item_details, &mut events).await?;
                    if code == OK {
                        (if flag(goal, "is_refresh") {
                            &mut state.daily_rewards
                        } else {
                            &mut state.rewards
                        })
                        .push(key);
                        r.quest.as_mut().unwrap().status = 3;
                    }
                    code
                };
            }
            (r.status, r.encode_to_vec())
        }
    };
    if code == OK {
        if mutation {
            save(&mut sp, uid, id, &state).await?;
            receipt.save(&mut sp, &raw).await?;
        }
        sp.commit().await?;
        out.extend(events);
    } else {
        sp.rollback().await?;
    }
    tx.commit().await?;
    out.push((q.msg_id + 1, q.packet_id, raw));
    Ok(out)
}
