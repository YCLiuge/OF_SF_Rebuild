use super::*;
use crate::{network::Peer, proto as pb};
use rand::{rngs::OsRng, Rng};
use std::sync::atomic::{AtomicU64, Ordering};
mod actions;
pub(crate) use actions::sandbag_request;
mod restore;
#[cfg(test)]
mod tests;
pub(super) use restore::{import, import_totals};
#[cfg(test)]
pub(in crate::economy) use tests::native_sandbag;

struct Pick {
    id: u32,
    low: u32,
    high: u32,
    level: u32,
    cap: u32,
}
struct Slot {
    index: u32,
    pool: u32,
    limit: u32,
    daily: bool,
    options: Vec<Pick>,
}
struct Tier {
    count: i64,
    gains: Vec<(u32, i64)>,
}
struct Board {
    npc: u32,
    slots: Vec<Slot>,
    tiers: Map<u32, Tier>,
}
struct Festival {
    id: u32,
    board: u32,
    begin: i64,
    end: i64,
}
struct Rules {
    rows: Vec<Festival>,
    boards: Map<u32, Board>,
    related: Map<u32, i64>,
    first: i64,
    length: i64,
}
static RULES: OnceLock<Rules> = OnceLock::new();
fn rules() -> Result<&'static Rules, sqlx::Error> {
    RULES.get().ok_or_else(|| invalid("sandbag rules missing"))
}
pub(super) fn load(dir: &Path) -> Result<(), sqlx::Error> {
    let sheet = |f: &str| -> Result<Value, sqlx::Error> {
        serde_json::from_slice(&std::fs::read(dir.join("data").join(format!("{f}.json")))?)
            .map_err(|_| invalid("invalid sandbag resource"))
    };
    let a = sheet("Activity")?;
    let i = sheet("InteractionActivity")?;
    let rewards = sheet("Reward")?;
    let look = |v: &Value, section: &str| {
        list(&v[section], "datas")
            .iter()
            .filter(|r| n(r, "i_d", 0) > 0)
            .map(|r| (n(r, "i_d", 0), r.clone()))
            .collect::<Table>()
    };
    let groups = look(&rewards, "reward_pool");
    let prizes = look(&rewards, "reward_item_pool");
    let full = look(&i, "full_server_activity");
    let mut rows = Vec::new();
    let mut related = Map::new();
    let mut boards = Map::new();
    let mut first = i64::MAX;
    let mut last = i64::MIN;
    for row in list(&a["activity"], "datas")
        .iter()
        .filter(|r| matches!(n(r, "new_activity_type", 0), 10..=12))
    {
        let time = |k: &str| {
            row[k]
                .as_str()
                .and_then(calendar::parse)
                .ok_or_else(|| invalid("sandbag date missing"))
        };
        let begin = time("opening_time")?;
        let end = time("closing_time")?;
        first = first.min(begin);
        last = last.max(end);
        let id = n(row, "i_d", 0);
        related.insert(id, begin);
        if n(row, "new_activity_type", 0) == 12 {
            rows.push(Festival {
                id,
                board: n(row, "activity_i_d", id),
                begin,
                end,
            });
        }
    }
    for (id, raw) in look(&i, "activity_interaction") {
        let mut slots = Vec::new();
        let mut tiers = Map::new();
        for r in list(&raw, "activity_interaction_item") {
            let pool = n(r, "reward_pool_group_i_d", 0);
            let parts = groups
                .get(&pool)
                .map(|g| list(g, "reward_pool_group"))
                .ok_or_else(|| invalid("missing sandbag reward group"))?;
            if parts.len() != 1 {
                return Err(invalid("invalid sandbag reward grouping"));
            }
            let picks = prizes
                .get(&n(&parts[0], "reward_pool_group_i_d", 0))
                .ok_or_else(|| invalid("missing sandbag rewards"))?;
            let mut options = Vec::new();
            for p in list(picks, "reward_item_pool_group") {
                options.push(Pick {
                    id: n(p, "item_i_d", 0),
                    low: n(p, "item_min_count", 0),
                    high: n(p, "item_max_count", 0),
                    level: n(p, "min_level_limit", 0),
                    cap: n(p, "max_level_limit", u32::MAX),
                });
            }
            if options.is_empty()
                || options
                    .iter()
                    .any(|p| p.id == 0 || p.low > p.high || p.low == 0)
            {
                return Err(invalid("invalid sandbag drop"));
            }
            slots.push(Slot {
                index: n(r, "index", 0),
                pool,
                limit: n(r, "output_ceiling", 0),
                daily: n(r, "reset_type", 0) == 1,
                options,
            });
        }
        let full = full
            .get(&id)
            .ok_or_else(|| invalid("sandbag milestones missing"))?;
        for t in list(full, "full_server_activity_item") {
            tiers.insert(
                n(t, "index", 0),
                Tier {
                    count: i64::from(n(t, "completion_count", 0)),
                    gains: list(t, "full_server_activity_reward_item")
                        .iter()
                        .map(|g| (n(g, "item_i_d", 0), i64::from(n(g, "item_num", 0))))
                        .collect(),
                },
            );
        }
        boards.insert(
            id,
            Board {
                npc: n(&raw, "object_i_d", 0),
                slots,
                tiers,
            },
        );
    }
    RULES
        .set(Rules {
            rows,
            boards,
            related,
            first,
            length: last - first + 1,
        })
        .map_err(|_| invalid("duplicate sandbag catalog"))
}
#[derive(Clone, Copy)]
struct Open {
    id: u32,
    key: i64,
    begin: i64,
    end: i64,
}
impl Rules {
    fn open(&self, id: u32, stamp: i64, cfg: &Value, steam: bool) -> Option<Open> {
        let begin = *self.related.get(&id)?;
        let p = self.rows.iter().find(|r| r.begin == begin)?;
        let now = stamp + 28800;
        let cycles = |t: i64| (t - self.first).div_euclid(self.length).max(0);
        let at = |r: &Value, k: &str| r[k].as_str().and_then(calendar::parse);
        let plaza = &cfg["plaza"];
        let lottery = list(plaza, "activities");
        let in_plaza = at(plaza, "opens_at")
            .zip(at(plaza, "closes_at"))
            .is_some_and(|(a, z)| a <= now && now <= z);
        let selected = in_plaza && lottery.iter().any(|v| v.as_u64() == Some(u64::from(id)));
        let manual = list(cfg, "events").iter().find(|r| n(r, "id", 0) == id);
        let mb = if selected {
            at(plaza, "opens_at")
        } else {
            manual.and_then(|r| at(r, "opens_at"))
        };
        let me = if selected {
            at(plaza, "closes_at")
        } else {
            manual.and_then(|r| at(r, "closes_at"))
        };
        let mut generation = 0;
        let (begin, end) = if cfg["mode"] == "permanent" && !steam {
            let preferred: Set<_> = lottery
                .iter()
                .filter(|_| in_plaza)
                .filter_map(|v| v.as_u64().map(|id| id as u32))
                .chain(
                    list(cfg, "events")
                        .iter()
                        .filter(|r| {
                            r["enabled"] == true
                                && at(r, "opens_at").is_none_or(|s| s <= now)
                                && at(r, "closes_at").is_none_or(|e| e >= now)
                        })
                        .map(|r| n(r, "id", 0)),
                )
                .filter_map(|id| self.related.get(&id))
                .collect();
            let day = now.div_euclid(86400);
            let shift = cycles(day * 86400) * self.length;
            let chosen = self
                .rows
                .iter()
                .find(|r| preferred.contains(&r.begin))
                .or_else(|| {
                    self.rows
                        .iter()
                        .filter(|r| (r.begin + shift).div_euclid(86400) <= day)
                        .max_by_key(|r| r.begin)
                })
                .or_else(|| self.rows.iter().min_by_key(|r| r.begin))?;
            if chosen.begin != p.begin {
                return None;
            }
            if mb.is_none() && me.is_none() {
                generation = at(cfg, "permanent_since").map(cycles).unwrap_or(0);
            }
            (
                calendar::parse("2020-01-01")?,
                calendar::parse("2099-12-31 23:59:59")?,
            )
        } else {
            if !selected && manual.is_some_and(|r| r["enabled"] != true) {
                return None;
            }
            let (a, z) = if mb.is_some() || me.is_some() {
                (mb.unwrap_or(p.begin), me.unwrap_or(p.end))
            } else {
                generation = cycles(now);
                (
                    p.begin + generation * self.length,
                    p.end + generation * self.length,
                )
            };
            if a > now || now > z {
                return None;
            }
            (a, z)
        };
        Some(Open {
            id,
            key: (generation << 32) | i64::from(id),
            begin,
            end,
        })
    }
}
pub(super) fn festival(id: u32, stamp: i64, cfg: &Value, steam: bool) -> Option<(i64, i64, i64)> {
    rules()
        .ok()?
        .open(id, stamp, cfg, steam)
        .map(|r| (r.key, r.begin, r.end))
}
pub(super) fn ids(stamp: i64, cfg: &Value, steam: bool) -> Result<Vec<u32>, sqlx::Error> {
    let r = rules()?;
    Ok(r.rows
        .iter()
        .filter_map(|p| r.open(p.id, stamp, cfg, steam).map(|w| w.id))
        .collect())
}
pub(super) fn known(id: u32) -> bool {
    RULES
        .get()
        .is_some_and(|r| r.rows.iter().any(|p| p.id == id))
}
fn day(stamp: i64) -> i64 {
    (stamp + 28800 - 18000).div_euclid(86400) + 719163
}
static REV: AtomicU64 = AtomicU64::new(1);
#[derive(Default)]
pub(crate) struct SandbagView {
    version: u64,
    panels: Vec<(i64, pb::PlayerActivitySandbag)>,
}
struct Meter {
    version: u64,
    read: std::time::Instant,
    hits: i64,
}
type CachedTotals = Map<i64, Meter>;
static TOTALS: OnceLock<tokio::sync::Mutex<CachedTotals>> = OnceLock::new();
async fn totals(tx: &mut Tx<'_>, keys: &[i64]) -> Result<Map<i64, i64>, sqlx::Error> {
    Ok(sqlx::query_as("SELECT event,sum(hits)::bigint FROM of_native_sandbag_totals WHERE event=ANY($1) GROUP BY event").bind(keys).fetch_all(&mut **tx).await?.into_iter().collect())
}
type BoxRow = (i64, i64, i64, i64, i64, bool);
fn wire((seq, id, qty, at, pool, used): BoxRow) -> pb::PlayerActivityDailyBox {
    pb::PlayerActivityDailyBox {
        seq: seq as u32,
        item_id: id as u32,
        num: qty,
        create_time: at,
        pool_id: pool as u32,
        use_status: used,
    }
}
async fn snapshot(
    tx: &mut Tx<'_>,
    uid: i64,
    w: Open,
    stamp: i64,
    total: i64,
) -> Result<pb::PlayerActivitySandbag, sqlx::Error> {
    let boxes:Vec<BoxRow>=sqlx::query_as("SELECT seq,item,qty,created,pool,used FROM of_native_sandbag_boxes WHERE uid=$1 AND event=$2 AND (NOT used OR day=$3) ORDER BY seq").bind(uid).bind(w.key).bind(day(stamp)).fetch_all(&mut **tx).await?;
    let claimed: Vec<i64> = sqlx::query_scalar(
        "SELECT tier FROM of_native_sandbag_milestones WHERE uid=$1 AND event=$2 ORDER BY tier",
    )
    .bind(uid)
    .bind(w.key)
    .fetch_all(&mut **tx)
    .await?;
    Ok(pb::PlayerActivitySandbag {
        activity_id: w.id,
        box_list: boxes.into_iter().map(wire).collect(),
        server_reward: claimed.into_iter().map(|i| i as u32).collect(),
        server_progress: total,
    })
}
fn notice(panels: Vec<pb::PlayerActivitySandbag>) -> (u32, u32, Vec<u8>) {
    (
        4500,
        0,
        pb::ActivitySandbagNotice {
            status: OK,
            info: panels,
        }
        .encode_to_vec(),
    )
}
pub(super) async fn login(
    tx: &mut Tx<'_>,
    uid: i64,
    stamp: i64,
    cfg: &Value,
    steam: bool,
) -> Result<(Frames, SandbagView), sqlx::Error> {
    let version = REV.load(Ordering::Acquire);
    let r = rules()?;
    let open: Vec<_> = r
        .rows
        .iter()
        .filter_map(|p| r.open(p.id, stamp, cfg, steam))
        .collect();
    let mut view = SandbagView {
        version,
        panels: Vec::new(),
    };
    if open.is_empty() {
        return Ok((vec![], view));
    }
    let progress = totals(tx, &open.iter().map(|w| w.key).collect::<Vec<_>>()).await?;
    for w in open {
        view.panels.push((
            w.key,
            snapshot(tx, uid, w, stamp, *progress.get(&w.key).unwrap_or(&0)).await?,
        ));
    }
    Ok((
        vec![notice(view.panels.iter().map(|(_, v)| v.clone()).collect())],
        view,
    ))
}
pub(super) async fn heartbeat(pool: &PgPool, peer: &Peer) -> std::io::Result<()> {
    let version = REV.load(Ordering::Acquire);
    let keys = {
        let view = peer.sandbag.lock().unwrap_or_else(|e| e.into_inner());
        if view.version == version || view.panels.is_empty() {
            return Ok(());
        }
        view.panels.iter().map(|(key, _)| *key).collect::<Vec<_>>()
    };
    // Coalesce updates to the spectator meter. The threshold and both mutations
    // always use PostgreSQL's committed total; only spectator refresh is delayed.
    let mut cache = TOTALS.get_or_init(Default::default).lock().await;
    let due = keys
        .iter()
        .copied()
        .filter(|key| {
            cache.get(key).is_none_or(|m| {
                m.version < version && m.read.elapsed() >= std::time::Duration::from_millis(100)
            })
        })
        .collect::<Vec<_>>();
    if !due.is_empty() {
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT event,sum(hits)::bigint FROM of_native_sandbag_totals WHERE event=ANY($1) GROUP BY event",
        )
        .bind(&due)
        .fetch_all(pool)
        .await
        .map_err(std::io::Error::other)?;
        let mut totals: Map<_, _> = rows.into_iter().collect();
        let read = std::time::Instant::now();
        for key in due {
            cache.insert(
                key,
                Meter {
                    version,
                    read,
                    hits: totals.remove(&key).unwrap_or(0),
                },
            );
        }
    }
    let mut view = peer.sandbag.lock().unwrap_or_else(|e| e.into_inner());
    let mut changed = vec![];
    for (key, p) in &mut view.panels {
        let v = cache.get(key).map_or(0, |m| m.hits);
        if v > p.server_progress {
            p.server_progress = v;
            changed.push(p.clone());
        }
    }
    view.version = keys
        .iter()
        .filter_map(|key| cache.get(key).map(|m| m.version))
        .min()
        .unwrap_or(version);
    drop(view);
    drop(cache);
    if !changed.is_empty() {
        let (id, no, raw) = notice(changed);
        peer.send(id, no, raw.into())?;
    }
    Ok(())
}
