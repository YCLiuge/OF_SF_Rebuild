use super::*;
use crate::proto as pb;
mod ledger;
mod ranking;
pub(super) use ledger::import;
pub(crate) use ledger::regular_record;

const DAILY: u32 = 4008;
const WISH: u32 = 260326131;
const CN: i64 = 28800;
type Goods = Vec<(u32, i64)>;
struct Goal {
    id: u32,
    pool: u32,
    kind: u32,
    param: Vec<u32>,
    target: u32,
    items: Goods,
}
struct Panel {
    id: u32,
    template: u32,
    start: Option<i64>,
    end: Option<i64>,
    goals: Vec<Goal>,
}
struct Rules {
    panels: Vec<Panel>,
    families: Map<u32, (i64, i64)>,
}
static RULES: OnceLock<Rules> = OnceLock::new();
pub(crate) async fn dialogue_activity_open(tx:&mut Tx<'_>)->Result<bool,sqlx::Error>{
    let r=rules()?;let cfg=staged::policy(tx).await?;
    let stamp:i64=sqlx::query_scalar("SELECT floor(extract(epoch FROM transaction_timestamp()))::bigint").fetch_one(&mut **tx).await?;
    Ok(r.panels.iter().any(|p|matches!(p.id,5075|260815130) && r.window(p,stamp,&cfg,false,false).is_some()))
}
fn rules() -> Result<&'static Rules, sqlx::Error> {
    RULES
        .get()
        .ok_or_else(|| invalid("regular activity rules missing"))
}
fn family(id: u32) -> u32 {
    match id {
        4001 | 5082 => 4001,
        5075 | 260815130 => 5075,
        WISH => WISH,
        _ => 0,
    }
}
fn shared(id: u32) -> bool {
    matches!(id, 4001 | 4004 | 4008 | 4010 | 4011 | 5071 | 260815020)
}
pub(super) fn load(dir: &Path) -> Result<(), sqlx::Error> {
    let sheet = |name: &str| -> Result<Value, sqlx::Error> {
        serde_json::from_slice(&std::fs::read(
            dir.join("data").join(format!("{name}.json")),
        )?)
        .map_err(|_| invalid("invalid regular event resource"))
    };
    let activities = sheet("Activity")?;
    let regular = sheet("ActivityRegular")?;
    let achieve = sheet("Achieve")?;
    let table = |value: &Value, section: &str| -> Table {
        list(&value[section], "datas")
            .iter()
            .filter(|r| n(r, "i_d", 0) > 0)
            .map(|r| (n(r, "i_d", 0), r.clone()))
            .collect()
    };
    let catalog = table(&regular, "activity_regular");
    let pools = table(&regular, "activity_regular_pool");
    let goals = table(&achieve, "achieve");
    let mut panels = vec![];
    let mut families = Map::<u32, (i64, i64)>::new();
    for row in list(&activities["activity"], "datas")
        .iter()
        .filter(|a| n(a, "new_activity_type", 0) == 4)
    {
        let id = n(row, "i_d", 0);
        if matches!(id, 4002 | 260326023 | 260430022) {
            continue;
        }
        let template = n(row, "activity_i_d", id);
        let a = catalog
            .get(&template)
            .ok_or_else(|| invalid("regular template not found"))?;
        let mut entries = vec![];
        for (index, field) in [
            "daily_pool_i_d",
            "random_pool_i_d",
            "pool_i_d",
            "daily_refresh_pool_i_d",
        ]
        .into_iter()
        .enumerate()
        {
            if a[field].is_null() {
                continue;
            }
            let pool = pools
                .get(&n(a, field, 0))
                .ok_or_else(|| invalid("regular pool not found"))?;
            for g in list(pool, "activity_regular_pool_item") {
                let key = n(g, "achieve_i_d", 0);
                let r = goals
                    .get(&key)
                    .ok_or_else(|| invalid("regular goal missing"))?;
                let kind = n(r, "new_achieve_condition", 0);
                if index == 1
                    && !matches!(
                        kind,
                        22 | 26 | 46 | 51 | 61 | 62 | 63 | 64 | 74 | 75 | 76 | 80 | 86
                    )
                {
                    continue;
                }
                let items = list(g, "activity_regular_pool_reward_item")
                    .iter()
                    .map(|item| (n(item, "item_i_d", 0), i64::from(n(item, "item_num", 0))))
                    .collect();
                entries.push(Goal {
                    id: key,
                    pool: index as u32 + 1,
                    kind,
                    param: list(r, "param")
                        .iter()
                        .filter_map(|v| v.as_u64().map(|i| i as u32))
                        .collect(),
                    target: n(r, "count_param", 0),
                    items,
                });
            }
        }
        let start = row["opening_time"].as_str().and_then(calendar::parse);
        let end = row["closing_time"].as_str().and_then(calendar::parse);
        if let (Some(s), Some(e)) = (start, end) {
            if family(id) != 0 {
                let f = families.entry(family(id)).or_insert((s, e));
                f.0 = f.0.min(s);
                f.1 = f.1.max(e);
            }
        }
        panels.push(Panel {
            id,
            template,
            start,
            end,
            goals: entries,
        });
    }
    RULES
        .set(Rules { panels, families })
        .map_err(|_| invalid("duplicate regular event catalog"))
}
struct Window<'a> {
    panel: &'a Panel,
    scope: String,
    start: Option<i64>,
    end: Option<i64>,
}
impl Rules {
    fn window<'a>(
        &'a self,
        p: &'a Panel,
        stamp: i64,
        cfg: &Value,
        steam: bool,
        login: bool,
    ) -> Option<Window<'a>> {
        let now = stamp + CN;
        let at = |v: &Value, key: &str| v[key].as_str().and_then(calendar::parse);
        let manual = list(cfg, "events").iter().find(|r| n(r, "id", 0) == p.id);
        let plaza = &cfg["plaza"];
        let piazza = at(plaza, "opens_at")
            .zip(at(plaza, "closes_at"))
            .is_some_and(|(a, z)| a <= now && now <= z);
        let nominees: Vec<_> = list(plaza, "activities")
            .iter()
            .filter_map(|v| v.as_u64().map(|n| n as u32))
            .collect();
        let selected = piazza && nominees.contains(&p.id);
        let controlled =
            piazza && (selected || matches!(p.id, 5075 | 260815130 | 260815020 | 4010));
        let permanent = cfg["mode"] == "permanent" && (!steam || shared(p.id));
        if login
            && !permanent
            && !controlled
            && manual.is_none()
            && !matches!(p.id, DAILY | WISH | 4001 | 5082 | 5075 | 260815130)
        {
            return None;
        }
        let begin = if controlled {
            at(plaza, "opens_at")
        } else {
            manual.and_then(|r| at(r, "opens_at"))
        };
        let end = if controlled {
            at(plaza, "closes_at")
        } else {
            manual.and_then(|r| at(r, "closes_at"))
        };
        let family = family(p.id);
        let cycle = |t: i64| {
            self.families
                .get(&family)
                .map_or(0, |(a, z)| (t - a).div_euclid(z - a + 1).max(0))
        };
        let mut generation = 0;
        let (a, z) = if permanent {
            if matches!(family, 4001 | 5075) {
                let options: Vec<_> = self
                    .panels
                    .iter()
                    .filter(|r| family == super::regular::family(r.id))
                    .collect();
                let preferred = nominees
                    .iter()
                    .copied()
                    .filter(|_| piazza)
                    .chain(
                        list(cfg, "events")
                            .iter()
                            .filter(|r| {
                                r["enabled"] == true
                                    && at(r, "opens_at").is_none_or(|x| x <= now)
                                    && at(r, "closes_at").is_none_or(|x| x >= now)
                            })
                            .map(|r| n(r, "id", 0)),
                    )
                    .find(|id| options.iter().any(|r| r.id == *id));
                let (first, last) = self.families[&family];
                let day = now.div_euclid(86400);
                let dt = cycle(day * 86400) * (last - first + 1);
                let chosen = preferred.or_else(|| {
                    options
                        .iter()
                        .filter(|r| (r.start.unwrap() + dt).div_euclid(86400) <= day)
                        .max_by_key(|r| r.start)
                        .or_else(|| options.iter().min_by_key(|r| r.start))
                        .map(|r| r.id)
                });
                if chosen != Some(p.id) {
                    return None;
                }
            }
            if begin.is_none() && end.is_none() {
                generation = at(cfg, "permanent_since").map(cycle).unwrap_or(0);
            }
            (
                calendar::parse("2020-01-01"),
                calendar::parse("2099-12-31 23:59:59"),
            )
        } else if controlled && !selected
            || !controlled && manual.is_some_and(|r| r["enabled"] != true)
        {
            return None;
        } else if begin.is_some() || end.is_some() {
            (begin.or(p.start), end.or(p.end))
        } else {
            generation = cycle(now);
            let shift = self
                .families
                .get(&family)
                .map_or(0, |(a, z)| generation * (z - a + 1));
            (p.start.map(|v| v + shift), p.end.map(|v| v + shift))
        };
        if a.is_some_and(|v| v > now) || z.is_some_and(|v| v < now) {
            return None;
        }
        let scope = if generation == 0 {
            p.id.to_string()
        } else {
            format!("{}@{generation}", p.id)
        };
        Some(Window {
            panel: p,
            scope,
            start: a,
            end: z,
        })
    }
}
fn selected<'a>(p: &'a Panel, uid: i64, day: &str) -> Vec<&'a Goal> {
    let mut out = Vec::new();
    for pool in 1..=4 {
        let mut group: Vec<_> = p.goals.iter().filter(|g| g.pool == pool).collect();
        if matches!(pool, 2 | 4) {
            group.sort_by_cached_key(|g| ranking::rank(uid, p.template, day, g.id));
            group.truncate(if pool == 2 { 3 } else { 1 });
        }
        out.extend(group);
    }
    out
}
pub(super) fn ids(stamp: i64, cfg: &Value, steam: bool) -> Result<Vec<u32>, sqlx::Error> {
    let r = rules()?;
    Ok(r.panels
        .iter()
        .filter(|p| r.window(p, stamp, cfg, steam, true).is_some())
        .map(|p| p.id)
        .collect())
}
pub(super) fn known(id: u32) -> bool {
    RULES
        .get()
        .is_some_and(|r| r.panels.iter().any(|p| p.id == id))
}
pub(super) use ledger::login;
pub(crate) use ledger::regular_request;
