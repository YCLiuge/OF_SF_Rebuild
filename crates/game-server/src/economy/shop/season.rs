use super::calendar::{format as stamp, parse as time};
use super::*;
use crate::proto as pb;
use pb::{ActivityBattlePassBuyNotice, ActivityBattlePassInfoNotice, PlayerActivityBattlePass};
mod rewards;
pub(super) async fn login(
    tx: &mut Tx<'_>,
    uid: i64,
    now: i64,
    cfg: &Value,
    steam: bool,
) -> Result<Frames, sqlx::Error> {
    let active = active(cfg, now, steam)?;
    rewards::login(tx, uid, now, &active).await
}
pub(super) use rewards::handle;
struct Edition {
    id: u32,
    template: u32,
    shop: u32,
    start: i64,
    end: i64,
}
struct Rules {
    editions: Vec<Edition>,
    templates: Table,
    quests: Table,
    achieves: Table,
    origin: i64,
    length: i64,
    price: (u32, i64, u32),
}
static PASS: OnceLock<Rules> = OnceLock::new();
fn ruleset() -> Result<&'static Rules, sqlx::Error> {
    PASS.get().ok_or_else(|| invalid("missing season catalog"))
}
pub(super) fn load(data: &Path) -> Result<(), sqlx::Error> {
    let file = |name: &str| -> Result<Value, sqlx::Error> {
        serde_json::from_slice(&std::fs::read(data.join(format!("{name}.json")))?)
            .map_err(|_| invalid("invalid season resource"))
    };
    let table = |file: &Value, key: &str| -> Result<Table, sqlx::Error> {
        Ok(file[key]["datas"]
            .as_array()
            .ok_or_else(|| invalid("missing season table"))?
            .iter()
            .map(|v| (n(v, "i_d", 0), v.clone()))
            .collect())
    };
    let passes = file("BattlePass")?;
    let templates = table(&passes, "battle_pass")?;
    let quests = table(&passes, "battle_pass_queset")?;
    let mut editions = vec![];
    for a in list(&file("Activity")?["activity"], "datas")
        .iter()
        .filter(|r| n(r, "new_activity_type", 0) == 3)
    {
        let id = n(a, "i_d", 0);
        let template = n(a, "activity_i_d", id);
        let row = templates
            .get(&template)
            .ok_or_else(|| invalid("unknown dated battle pass"))?;
        let date = |k: &str| {
            a[k].as_str()
                .and_then(time)
                .ok_or_else(|| invalid("invalid battle pass dates"))
        };
        editions.push(Edition {
            id,
            template,
            shop: n(row, "shop_i_d", 0),
            start: date("opening_time")?,
            end: date("closing_time")?,
        });
    }
    let origin = editions
        .iter()
        .map(|r| r.start)
        .min()
        .ok_or_else(|| invalid("no battle passes"))?;
    let length = 1 + editions.iter().map(|r| r.end).max().unwrap() - origin;
    let global = file("GlobalConfig")?;
    let price = list(&global["config"], "datas")
        .iter()
        .find(|v| v["key"] == "BattlePass_BuyExp_Currency")
        .and_then(|v| v["values"][0].as_str())
        .and_then(|v| {
            v.split(':')
                .map(str::parse::<u32>)
                .collect::<Result<Vec<_>, _>>()
                .ok()
        })
        .ok_or_else(|| invalid("missing pass XP price"))?;
    let [item, cost, exp] = price.as_slice() else {
        return Err(invalid("invalid season XP price"));
    };
    PASS.set(Rules {
        editions,
        templates,
        quests,
        achieves: table(&file("Achieve")?, "achieve")?,
        origin,
        length,
        price: (*item, i64::from(*cost), *exp),
    })
    .map_err(|_| invalid("duplicate pass catalog"))
}
#[derive(Clone)]
pub(super) struct Season {
    pub id: u32,
    pub template: u32,
    pub shop: u32,
    pub rotation: String,
    pub start: i64,
    pub end: i64,
    original: i64,
    original_end: i64,
}
impl Season {
    fn id_key(&self, id: u32) -> String {
        if self.rotation.is_empty() {
            id.to_string()
        } else {
            format!("{id}@{}", self.rotation)
        }
    }
    pub(super) fn counter(&self, key: String) -> String {
        if self.rotation.is_empty() {
            key
        } else {
            format!("{key}@{}", self.rotation)
        }
    }
    pub(super) fn store_date(&self, now: &str) -> String {
        stamp(
            self.original_end
                .min(self.original + time(now).expect("database timestamp") - self.start),
        )
    }
}
pub(super) fn is_shop(shop: u32) -> bool {
    PASS.get()
        .is_some_and(|r| r.editions.iter().any(|v| v.shop == shop))
}
pub(super) fn active(cfg: &Value, now: i64, steam: bool) -> Result<Vec<Season>, sqlx::Error> {
    let rules = ruleset()?;
    let cycle = |t: i64| (t - rules.origin).div_euclid(rules.length).max(0);
    let date = |v: &Value| v.as_str().and_then(time);
    let events = list(cfg, "events");
    let p = &cfg["plaza"];
    let in_plaza = date(&p["opens_at"])
        .zip(date(&p["closes_at"]))
        .is_some_and(|(a, z)| a <= now && now <= z);
    let selected: Vec<_> = list(p, "activities")
        .iter()
        .filter_map(|v| v.as_u64().map(|x| x as u32))
        .filter(|id| in_plaza && rules.editions.iter().any(|r| r.id == *id))
        .collect();
    let permanent = cfg["mode"] == "permanent" && !steam; // Original Steam permanent projection contains no pass IDs.
    let pref = selected
        .iter()
        .copied()
        .chain(
            events
                .iter()
                .filter(|v| {
                    v["enabled"] == true
                        && date(&v["opens_at"]).is_none_or(|t| t <= now)
                        && date(&v["closes_at"]).is_none_or(|t| now <= t)
                })
                .map(|v| n(v, "id", 0)),
        )
        .find(|id| rules.editions.iter().any(|r| r.id == *id));
    let dawn = now.div_euclid(86400) * 86400;
    let dshift = cycle(dawn) * rules.length;
    let enabled = pref.or_else(|| {
        rules
            .editions
            .iter()
            .filter(|e| (e.start + dshift).div_euclid(86400) <= dawn / 86400)
            .max_by_key(|r| r.start)
            .or_else(|| rules.editions.iter().min_by_key(|r| r.start))
            .map(|e| e.id)
    });
    let mut out = vec![];
    for e in &rules.editions {
        let manual = events.iter().find(|r| n(r, "id", 0) == e.id);
        let plaza = !selected.is_empty();
        let enabled_manual = if plaza {
            selected.contains(&e.id)
        } else {
            manual.is_none_or(|v| v["enabled"] == true)
        };
        let bound = |k: &str| {
            if plaza {
                date(&p[k])
            } else {
                manual.and_then(|v| date(&v[k]))
            }
        };
        let (a, z) = (bound("opens_at"), bound("closes_at"));
        let (start, end, rotation) = if permanent {
            if enabled != Some(e.id) {
                continue;
            }
            let generation = if a.is_none() && z.is_none() {
                date(&cfg["permanent_since"]).map(cycle).unwrap_or(0)
            } else {
                0
            };
            (
                time("2020-01-01").unwrap(),
                time("2099-12-31 23:59:59").unwrap(),
                generation,
            )
        } else if !enabled_manual {
            continue;
        } else if a.is_some() || z.is_some() {
            (a.unwrap_or(e.start), z.unwrap_or(e.end), 0)
        } else {
            let generation = cycle(now);
            (
                e.start + generation * rules.length,
                e.end + generation * rules.length,
                generation,
            )
        };
        if now < start || now > end {
            continue;
        }
        let rotation = if rotation > 0 {
            stamp(e.start + rotation * rules.length)
                .chars()
                .filter(char::is_ascii_digit)
                .collect()
        } else {
            String::new()
        };
        out.push(Season {
            id: e.id,
            template: e.template,
            shop: e.shop,
            rotation,
            start,
            end,
            original: e.start,
            original_end: e.end,
        });
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) fn verify_stock_calendar() -> Result<(), sqlx::Error> {
    let now = time("2026-12-07 10:00:00").unwrap();
    let stock = active(&Value::Null, now, false)?;
    let season = stock
        .iter()
        .find(|s| s.template == 10000)
        .expect("original first replayed stock edition");
    assert_eq!(
        (
            stamp(season.start),
            stamp(season.end),
            season.rotation.clone()
        ),
        (
            "2026-12-01 00:00:00".into(),
            "2027-01-30 18:59:59".into(),
            "20261201000000".into()
        )
    );
    let fixed = serde_json::json!({"mode":"permanent","events":[{"id":10000,"enabled":true}]});
    let forced = active(&fixed, now, false)?;
    assert_eq!(forced.len(), 1);
    assert_eq!(
        (stamp(forced[0].start), forced[0].rotation.as_str()),
        ("2020-01-01 00:00:00".into(), "")
    );
    let steam = active(&fixed, now, true)?;
    assert!(steam
        .iter()
        .any(|s| s.template == 10000 && s.rotation == "20261201000000"));
    Ok(())
}
pub(super) async fn seasons(
    tx: &mut Tx<'_>,
    now: &str,
    steam: bool,
) -> Result<Vec<Season>, sqlx::Error> {
    active(
        &super::staged::policy(tx).await?,
        time(now).ok_or_else(|| invalid("invalid season clock"))?,
        steam,
    )
}
pub(super) async fn for_shop(
    tx: &mut Tx<'_>,
    shop: u32,
    now: &str,
) -> Result<Option<Season>, sqlx::Error> {
    let mut matching = seasons(tx, now, false)
        .await?
        .into_iter()
        .filter(|v| v.shop == shop);
    let first = matching.next();
    Ok(first.filter(|_| matching.next().is_none()))
}
async fn number(tx: &mut Tx<'_>, uid: i64, series: &str, key: &str) -> Result<i64, sqlx::Error> {
    Ok(sqlx::query_scalar(
        "SELECT value FROM of_native_econ_pass_data WHERE uid=$1 AND series=$2 AND key=$3",
    )
    .bind(uid)
    .bind(series)
    .bind(key)
    .fetch_optional(&mut **tx)
    .await?
    .unwrap_or(0))
}
async fn write(
    tx: &mut Tx<'_>,
    uid: i64,
    series: &str,
    key: &str,
    value: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO of_native_econ_pass_data VALUES($1,$2,$3,$4) ON CONFLICT(uid,series,key) DO UPDATE SET value=EXCLUDED.value").bind(uid).bind(series).bind(key).bind(value).execute(&mut **tx).await?;
    Ok(())
}
fn level(template: &Value, total: i64) -> (u32, u32) {
    let mut level = 0;
    let mut left = total;
    for tier in list(template, "battle_pass_level_ups") {
        let cost = i64::from(n(tier, "exp", 0));
        if left < cost {
            break;
        }
        left -= cost;
        level = n(tier, "level", 0)
    }
    (level, left as u32)
}
pub(super) async fn purchase(
    tx: &mut Tx<'_>,
    uid: i64,
    s: &Season,
) -> Result<Result<(u32, u32, Vec<u8>), i32>, sqlx::Error> {
    enable(tx, uid, s, false).await
}
pub(super) async fn enable(
    tx: &mut Tx<'_>,
    uid: i64,
    s: &Season,
    card: bool,
) -> Result<Result<(u32, u32, Vec<u8>), i32>, sqlx::Error> {
    let key = s.id_key(s.id);
    let paid = s.id_key(s.template);
    if ownership(tx, uid, s).await? {
        return Ok(Err(1505));
    }
    let total = number(tx, uid, "pass_xp", &key).await?;
    let (lv, xp) = level(&ruleset()?.templates[&s.template], total);
    if card {
        write(tx, uid, "pass_card", &key, 1).await?
    } else {
        write(tx, uid, "private_pass", &paid, 2).await?
    }
    Ok(Ok((
        2130,
        0,
        ActivityBattlePassBuyNotice {
            status: OK,
            activity_battle_pass_id: s.template,
            battle_pass_lv: lv,
            total_exp: total as u32,
            current_exp: xp,
        }
        .encode_to_vec(),
    )))
}
pub(super) async fn ownership(tx: &mut Tx<'_>, uid: i64, s: &Season) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_econ_pass_data WHERE uid=$1 AND value>0 AND ((series='private_pass' AND key=$2) OR (series='pass_card' AND key=$3)))").bind(uid).bind(s.id_key(s.template)).bind(s.id_key(s.id)).fetch_one(&mut **tx).await
}
pub(super) async fn single_notice(
    tx: &mut Tx<'_>,
    uid: i64,
    s: &Season,
    now: &str,
) -> Result<Frames, sqlx::Error> {
    rewards::login(
        tx,
        uid,
        time(now).ok_or_else(|| invalid("invalid pass clock"))?,
        std::slice::from_ref(s),
    )
    .await
}
