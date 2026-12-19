use super::*;
use crate::proto as pb;
use rand::{rngs::OsRng, Rng};
use sqlx::Acquire;

struct Slot {
    index: u32,
    item: u32,
    units: u32,
    limit: u32,
    weight: u32,
    special: bool,
}
struct Board {
    slots: Vec<Slot>,
    cost: u32,
    price: i64,
}
struct Wheels {
    boards: Map<u32, Board>,
    order: Vec<u32>,
    default_notice: OnceLock<Vec<u8>>,
    discount: (u32, i64),
    bounds: (i64, i64),
}
static RULES_W: OnceLock<Wheels> = OnceLock::new();
fn config() -> Result<&'static Wheels, sqlx::Error> {
    RULES_W
        .get()
        .ok_or_else(|| invalid("missing turntable resources"))
}
pub(super) fn load(dir: &Path) -> Result<(), sqlx::Error> {
    let read = |name: &str| -> Result<Value, sqlx::Error> {
        serde_json::from_slice(&std::fs::read(
            dir.join("data").join(format!("{name}.json")),
        )?)
        .map_err(|_| invalid("invalid turntable JSON"))
    };
    let wheel = read("ActivityTurntable")?;
    let b: Map<_, _> = list(&wheel["activity_turntable"], "datas")
        .iter()
        .map(|r| (n(r, "i_d", 0), r))
        .collect();
    let pools: Map<_, _> = list(&wheel["turntable_pool"], "datas")
        .iter()
        .map(|r| (n(r, "i_d", 0), r))
        .collect();
    let mut boards = Map::new();
    let mut order = vec![];
    for a in list(&read("Activity")?["activity"], "datas")
        .iter()
        .filter(|r| n(r, "new_activity_type", 0) == 6)
    {
        let id = n(a, "i_d", 0);
        order.push(id);
        let r = b
            .get(&n(a, "activity_i_d", id))
            .ok_or_else(|| invalid("turntable board missing"))?;
        let table = pools
            .get(&n(r, "turntable_pool_i_d", 0))
            .ok_or_else(|| invalid("turntable pool missing"))?;
        let mut slots = vec![];
        let mut indices = Set::new();
        for s in list(table, "turntable_pool_item") {
            let slot = Slot {
                index: n(s, "index", 0),
                item: n(s, "item_i_d", 0),
                units: n(s, "item_num", 0),
                limit: n(s, "limit_num", 0),
                weight: n(s, "weight", 0),
                special: s["is_special"] == true,
            };
            if slot.units == 0 || slot.limit == 0 || slot.weight == 0 || !indices.insert(slot.index)
            {
                return Err(invalid("invalid turntable slot"));
            }
            slots.push(slot);
        }
        if !slots.iter().any(|s| s.special) {
            return Err(invalid("turntable special rewards missing"));
        }
        boards.insert(
            id,
            Board {
                slots,
                cost: n(r, "cost_item_i_d", 0),
                price: i64::from(n(r, "one_need_item_num", 0)),
            },
        );
    }
    let global = read("GlobalConfig")?;
    let cost = list(&global["config"], "datas")
        .iter()
        .find(|r| r["key"] == "TurntableFirstOneNeed")
        .ok_or_else(|| invalid("missing discounted draw"))?;
    let get = |i: usize| {
        cost["values"][i]
            .as_str()
            .and_then(|s| s.parse::<u32>().ok())
            .ok_or_else(|| invalid("invalid discount"))
    };
    RULES_W
        .set(Wheels {
            boards,
            order,
            default_notice: OnceLock::new(),
            discount: (get(0)?, i64::from(get(1)?)),
            bounds: (
                calendar::parse("2020-01-01").unwrap() - 28800,
                calendar::parse("2099-12-31 23:59:59").unwrap() - 28800,
            ),
        })
        .map_err(|_| invalid("duplicate wheel rules"))
}
impl Wheels {
    fn open(&self, event: u32, stamp: i64, policy: &Value, steam: bool) -> bool {
        if stamp < self.bounds.0 || stamp > self.bounds.1 || !self.boards.contains_key(&event) {
            return false;
        }
        // The original grants every dated wheel the permanent pool window; an
        // explicit disable still applies outside the national permanent projection.
        if policy["mode"] == "permanent" && (!steam || event == 7001) {
            return true;
        }
        let plaza = &policy["plaza"];
        let t = stamp + 28800;
        let when = |k: &str| plaza[k].as_str().and_then(calendar::parse);
        if when("opens_at")
            .zip(when("closes_at"))
            .is_some_and(|(a, b)| a <= t && t <= b)
            && list(plaza, "activities")
                .iter()
                .any(|v| v.as_u64() == Some(u64::from(event)))
        {
            return true;
        }
        list(policy, "events")
            .iter()
            .find(|r| n(r, "id", 0) == event)
            .is_none_or(|r| r["enabled"] == true)
    }
}
type Tally = Map<u32, u32>;
async fn tallies(
    tx: &mut Tx<'_>,
    uid: i64,
    ids: &[i64],
) -> Result<Map<u32, (Tally, bool)>, sqlx::Error> {
    let rows:Vec<(i64,i64,i64,bool)>=sqlx::query_as("SELECT event,slot,draws,discounted FROM of_native_econ_wheel_tallies WHERE uid=$1 AND event=ANY($2)").bind(uid).bind(ids).fetch_all(&mut **tx).await?;
    let mut all = Map::<u32, (Tally, bool)>::new();
    for (event, slot, count, used) in rows {
        let t = all.entry(event as u32).or_default();
        t.0.insert(slot as u32, count as u32);
        t.1 |= used;
    }
    Ok(all)
}
fn left(s: &Slot, counts: &Tally) -> u32 {
    s.limit
        .saturating_sub(counts.get(&s.index).copied().unwrap_or(0))
}
fn done(b: &Board, counts: &Tally) -> bool {
    !b.slots.iter().any(|s| s.special && left(s, counts) > 0)
}
fn panel(
    id: u32,
    b: &Board,
    counts: &Tally,
    used: bool,
    dates: (i64, i64),
) -> pb::PlayerActivityTurntable {
    let finished = done(b, counts);
    pb::PlayerActivityTurntable {
        activity_id: id,
        single_discount: !used,
        open_time: dates.0 * 1000,
        close_time: dates.1 * 1000,
        items: b
            .slots
            .iter()
            .map(|s| {
                (
                    s.index,
                    pb::TurntableItem {
                        index: s.index,
                        item_id: s.item,
                        item_num: s.units,
                        remain_count: if finished { 0 } else { left(s, counts) as i32 },
                        is_special: s.special,
                    },
                )
            })
            .collect(),
    }
}
fn notice(rows: Vec<pb::PlayerActivityTurntable>) -> (u32, u32, Vec<u8>) {
    (
        2634,
        0,
        pb::ActivityTurntableDataNotice {
            status: OK,
            activities: rows,
        }
        .encode_to_vec(),
    )
}
pub(super) fn open_ids(stamp: i64, cfg: &Value, steam: bool) -> Result<Vec<u32>, sqlx::Error> {
    let rules = config()?;
    Ok(rules
        .order
        .iter()
        .copied()
        .filter(|id| rules.open(*id, stamp, cfg, steam))
        .collect())
}
pub(super) fn known(id: u32) -> bool {
    RULES_W.get().is_some_and(|w| w.boards.contains_key(&id))
}
pub(super) async fn login(tx: &mut Tx<'_>, uid: i64, open: &[u32]) -> Result<Frames, sqlx::Error> {
    if open.is_empty() {
        return Ok(vec![]);
    }
    let cfg = config()?;
    let mut counts = tallies(
        tx,
        uid,
        &open.iter().copied().map(i64::from).collect::<Vec<_>>(),
    )
    .await?;
    if counts.is_empty() && open == cfg.order {
        let bytes = cfg.default_notice.get_or_init(|| {
            notice(
                open.iter()
                    .map(|id| panel(*id, &cfg.boards[id], &Tally::new(), false, cfg.bounds))
                    .collect(),
            )
            .2
        });
        return Ok(vec![(2634, 0, bytes.clone())]);
    }
    Ok(vec![notice(
        open.iter()
            .map(|id| {
                let (t, used) = counts.remove(id).unwrap_or_default();
                panel(*id, &cfg.boards[id], &t, used, cfg.bounds)
            })
            .collect(),
    )])
}
pub(super) async fn import(tx: &mut Tx<'_>, uid: i64, seed: &Value) -> Result<(), sqlx::Error> {
    let Some(rows) = seed.get("wheel_draws") else {
        return Ok(());
    };
    let rows = rows
        .as_array()
        .ok_or_else(|| invalid("invalid imported turntable"))?;
    if rows.is_empty() {
        return Ok(());
    }
    let mut seq = vec![];
    let mut event = vec![];
    let mut slot = vec![];
    let mut ids = vec![];
    let mut units = vec![];
    let mut at = vec![];
    let mut discounted = vec![];
    for r in rows {
        let value = |i: usize| {
            r[i].as_i64()
                .or_else(|| r[i].as_str()?.parse::<i64>().ok())
                .ok_or_else(|| invalid("invalid old turntable row"))
        };
        event.push(value(0)?);
        seq.push(value(1)?);
        slot.push(value(2)?);
        ids.push(value(3)?);
        units.push(value(4)?);
        at.push(value(5)?);
        discounted.push(
            r[6].as_bool()
                .map_or_else(|| value(6).map(|v| v != 0), Ok)?,
        );
    }
    sqlx::query("INSERT INTO of_native_econ_wheel_draws SELECT $1,* FROM unnest($2::bigint[],$3::bigint[],$4::bigint[],$5::bigint[],$6::bigint[],$7::bigint[],$8::bool[])").bind(uid).bind(event).bind(seq).bind(slot).bind(ids).bind(units).bind(at).bind(discounted).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO of_native_econ_wheel_tallies SELECT uid,event,slot,count(*),bool_or(discounted) FROM of_native_econ_wheel_draws WHERE uid=$1 GROUP BY uid,event,slot").bind(uid).execute(&mut **tx).await?;
    Ok(())
}
pub(super) async fn request(
    tx: &mut Tx<'_>,
    uid: i64,
    session: i64,
    msg: u32,
    packet: u32,
    body: &[u8],
) -> Result<Frames, sqlx::Error> {
    let cfg = config()?;
    if msg == 2637 {
        let q: pb::ActivityTurntableRecordReq = decode(body)?;
        let mut response = pb::ActivityTurntableRecordRsp {
            status: 12,
            ..Default::default()
        };
        if cfg.boards.contains_key(&q.activity_id) {
            let page = q.page.max(1);
            let n:i64=sqlx::query_scalar("SELECT coalesce(sum(draws),0)::bigint FROM of_native_econ_wheel_tallies WHERE uid=$1 AND event=$2").bind(uid).bind(i64::from(q.activity_id)).fetch_one(&mut **tx).await?;
            let data:Vec<(i64,i64,i64,i64)>=sqlx::query_as("SELECT slot,item,quantity,at FROM of_native_econ_wheel_draws WHERE uid=$1 AND event=$2 ORDER BY seq DESC LIMIT 10 OFFSET $3").bind(uid).bind(i64::from(q.activity_id)).bind(i64::from(page-1)*10).fetch_all(&mut **tx).await?;
            response = pb::ActivityTurntableRecordRsp {
                status: OK,
                activity_id: q.activity_id,
                page,
                total_page: ((n + 9) / 10) as u32,
                records: data
                    .into_iter()
                    .map(|(i, id, q, t)| pb::TurntableDrawRecord {
                        index: i as u32,
                        item_id: id as u32,
                        item_num: q as u32,
                        draw_time: t,
                    })
                    .collect(),
            };
        }
        return Ok(vec![(2638, packet, response.encode_to_vec())]);
    }
    let q: pb::ActivityTurntableDrawReq = decode(body)?;
    let event = q.activity_id;
    let fail = |status| {
        vec![(
            2636,
            packet,
            pb::ActivityTurntableDrawRsp {
                status,
                ..Default::default()
            }
            .encode_to_vec(),
        )]
    };
    let Some(b) = cfg.boards.get(&event) else {
        return Ok(fail(12));
    };
    if !matches!(q.draw_times, 1 | 10) {
        return Ok(fail(3));
    }
    let stamp: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch FROM transaction_timestamp()))::bigint")
            .fetch_one(&mut **tx)
            .await?;
    if !cfg.open(event, stamp, &staged::policy(tx).await?, false) {
        return Ok(fail(310));
    }
    let (mut counts, used) = tallies(tx, uid, &[i64::from(event)])
        .await?
        .remove(&event)
        .unwrap_or_default();
    let key = q.encode_to_vec();
    if packet != 0 {
        let old:Option<Vec<u8>>=sqlx::query_scalar("SELECT reply FROM of_native_econ_cmd_receipts WHERE uid=$1 AND session=$2 AND cmd=2635 AND packet=$3 AND request=$4").bind(uid).bind(session).bind(i64::from(packet)).bind(&key).fetch_optional(&mut **tx).await?;
        if let Some(raw) = old {
            return Ok(vec![
                (2636, packet, raw),
                notice(vec![panel(event, b, &counts, used, cfg.bounds)]),
            ]);
        }
    }
    if done(b, &counts) || b.slots.iter().map(|s| left(s, &counts)).sum::<u32>() < q.draw_times {
        return Ok(fail(1702));
    }
    let discounted = !used && q.draw_times == 1;
    let (currency, price) = if discounted {
        cfg.discount
    } else {
        (b.cost, b.price)
    };
    let mut save = tx.begin().await?;
    let mut keys: Vec<_> = b.slots.iter().map(|s| i64::from(s.item)).collect();
    keys.push(i64::from(currency));
    let mut balance = Trade::load(&mut save, uid, &keys).await?;
    if balance.balance(currency) < price * i64::from(q.draw_times) {
        return Ok(fail(13));
    }
    let start = counts.values().copied().sum::<u32>();
    let mut hits = Vec::new();
    let mut gained = Map::<u32, i64>::new();
    let mut reward_order = Vec::new();
    let mut add = |id: u32, amount: i64| {
        if amount > 0 {
            if !gained.contains_key(&id) {
                reward_order.push(id)
            }
            *gained.entry(id).or_default() += amount;
        }
    };
    for _ in 0..q.draw_times {
        let weight: u32 = b
            .slots
            .iter()
            .filter(|s| left(s, &counts) > 0)
            .map(|s| s.weight)
            .sum();
        if weight == 0 {
            return Ok(fail(12));
        }
        let mut roll = OsRng.gen_range(0..weight);
        let s = b
            .slots
            .iter()
            .filter(|s| left(s, &counts) > 0)
            .find(|s| {
                if roll < s.weight {
                    true
                } else {
                    roll -= s.weight;
                    false
                }
            })
            .unwrap();
        *counts.entry(s.index).or_default() += 1;
        hits.push(s);
        add(s.item, i64::from(s.units));
        if done(b, &counts) {
            for s in &b.slots {
                add(s.item, i64::from(left(s, &counts)) * i64::from(s.units));
            }
            break;
        }
    }
    if let Err(s) = balance.change(currency, -price * hits.len() as i64) {
        return Ok(fail(s));
    }
    let mut rewards = Vec::new();
    for id in reward_order {
        let Some(template) = crate::economy::catalog::get()?.items.get(&id) else {
            return Ok(fail(12));
        };
        // The shipped boards contain native fashion unlocks and stacked goods.
        let grant = match template.tag {
            21 => balance.grant_many(id, gained[&id], None),
            9 | 26 | 31 | 34 | 42 | 43 | 44 | 45 => {
                balance.change(id, gained[&id]).map(|v| vec![v])
            }
            _ => Err(12),
        };
        match grant {
            Ok(v) => rewards.extend(v),
            Err(code) => return Ok(fail(code)),
        }
    }
    let pack = balance.save(&mut save, uid).await?;
    let indexes: Vec<_> = hits.iter().map(|s| i64::from(s.index)).collect();
    let items: Vec<_> = hits.iter().map(|s| i64::from(s.item)).collect();
    let units: Vec<_> = hits.iter().map(|s| i64::from(s.units)).collect();
    sqlx::query("INSERT INTO of_native_econ_wheel_draws SELECT $1,$2,$3+i,k,item,qty,$7,$8 FROM unnest($4::bigint[],$5::bigint[],$6::bigint[]) WITH ORDINALITY AS v(k,item,qty,i)").bind(uid).bind(i64::from(event)).bind(i64::from(start)).bind(&indexes).bind(items).bind(units).bind(stamp).bind(discounted).execute(&mut *save).await?;
    sqlx::query("INSERT INTO of_native_econ_wheel_tallies SELECT $1,$2,k,count(*),$4 FROM unnest($3::bigint[]) k GROUP BY k ON CONFLICT(uid,event,slot) DO UPDATE SET draws=of_native_econ_wheel_tallies.draws+EXCLUDED.draws,discounted=of_native_econ_wheel_tallies.discounted OR EXCLUDED.discounted").bind(uid).bind(i64::from(event)).bind(indexes).bind(discounted).execute(&mut *save).await?;
    let rsp = pb::ActivityTurntableDrawRsp {
        status: OK,
        activity_id: event,
        reward_indexes: hits.iter().map(|s| s.index).collect(),
        rewards,
    }
    .encode_to_vec();
    if packet != 0 {
        sqlx::query("INSERT INTO of_native_econ_cmd_receipts VALUES($1,$2,2635,$3,$4,$5)")
            .bind(uid)
            .bind(session)
            .bind(i64::from(packet))
            .bind(key)
            .bind(&rsp)
            .execute(&mut *save)
            .await?;
    }
    save.commit().await?;
    Ok(vec![
        (1400, 0, pack.encode_to_vec()),
        (2636, packet, rsp),
        notice(vec![panel(
            event,
            b,
            &counts,
            used || discounted,
            cfg.bounds,
        )]),
    ])
}
