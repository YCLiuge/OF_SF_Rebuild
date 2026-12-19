use super::{calendar::parse, *};
use crate::{
    network::Peer,
    proto::{
        ActivityChangeNotice, ActivitySignInDataNotice, ActivitySignInReq, ActivitySignInRsp,
        PlayerActivitySignIn,
    },
};
use std::sync::atomic::{AtomicU64, Ordering};

const OFFSET: i64 = 8 * 3600;
static VERSION: AtomicU64 = AtomicU64::new(1);
pub(super) fn version() -> u64 {
    VERSION.load(Ordering::Acquire)
}
pub(super) fn changed() {
    VERSION.fetch_add(1, Ordering::AcqRel);
}
type Days = Map<u32, Vec<(u32, i64)>>;
struct Entry {
    id: u32,
    template: u32,
    start: Option<i64>,
    end: Option<i64>,
}
struct Rules {
    rows: Vec<Entry>,
    days: Map<u32, Days>,
    origin: i64,
    length: i64,
}
static RULES: OnceLock<Rules> = OnceLock::new();
fn ruleset() -> Result<&'static Rules, sqlx::Error> {
    RULES.get().ok_or_else(|| invalid("sign calendar missing"))
}
pub(super) fn load(root: &Path) -> Result<(), sqlx::Error> {
    let read = |name: &str| -> Result<Value, sqlx::Error> {
        serde_json::from_slice(&std::fs::read(
            root.join("data").join(format!("{name}.json")),
        )?)
        .map_err(|_| invalid("invalid sign calendar"))
    };
    let mut days = Map::new();
    for v in list(&read("ActivitySign")?["activity_sign"], "datas") {
        let mut steps = Map::new();
        for g in list(v, "activity_sign_item") {
            let mut goods = Vec::<(u32, i64)>::new();
            for r in list(g, "activity_sign_reward_item") {
                let id = n(r, "item_i_d", 0);
                let qty = i64::from(n(r, "item_num", 0));
                if let Some(x) = goods.iter_mut().find(|x| x.0 == id) {
                    x.1 += qty
                } else {
                    goods.push((id, qty))
                }
            }
            steps.insert(n(g, "days", 0), goods);
        }
        days.insert(n(v, "i_d", 0), steps);
    }
    let mut rows = Vec::new();
    for v in list(&read("Activity")?["activity"], "datas")
        .iter()
        .filter(|v| n(v, "new_activity_type", 0) == 1)
    {
        let id = n(v, "i_d", 0);
        rows.push(Entry {
            id,
            template: n(v, "activity_i_d", id),
            start: v["opening_time"].as_str().and_then(parse),
            end: v["closing_time"].as_str().and_then(parse),
        });
    }
    let origin = rows
        .iter()
        .filter_map(|v| v.start)
        .min()
        .ok_or_else(|| invalid("no dated sign calendars"))?;
    let length = rows.iter().filter_map(|v| v.end).max().unwrap() - origin + 1;
    RULES
        .set(Rules {
            rows,
            days,
            origin,
            length,
        })
        .map_err(|_| invalid("duplicate sign calendar"))
}
fn shared_on_steam(id: u32) -> bool {
    matches!(
        id,
        2001 | 2002 | 2003 | 2013 | 2015 | 2016 | 2017 | 2018 | 260212100..=260212104
    )
}
#[derive(Clone)]
struct Window {
    scope: String,
    start: Option<i64>,
    end: Option<i64>,
}
fn window(row: &Entry, instant: i64, policy: &Value, steam: bool) -> (Option<Window>, i64) {
    let rules = RULES.get().unwrap();
    let cycle = |t: i64| (t - rules.origin).div_euclid(rules.length).max(0);
    let manual = list(policy, "events")
        .iter()
        .find(|v| n(v, "id", 0) == row.id);
    let plaza = &policy["plaza"];
    let at = |r: &Value, k: &str| r[k].as_str().and_then(parse);
    let pa = at(plaza, "opens_at");
    let pz = at(plaza, "closes_at");
    let nominated = list(plaza, "activities")
        .iter()
        .any(|v| v.as_u64() == Some(u64::from(row.id)));
    let mut next = i64::MAX;
    let mut boundary = |a: Option<i64>, z: Option<i64>| {
        for t in [a, z.map(|v| v + 1)].into_iter().flatten() {
            if t > instant {
                next = next.min(t)
            }
        }
    };
    boundary(pa, pz);
    let override_plaza = pa
        .zip(pz)
        .is_some_and(|(a, z)| a <= instant && instant <= z)
        && (nominated || matches!(row.id, 260212103 | 260212104));
    let a = if override_plaza {
        pa
    } else {
        manual.and_then(|v| at(v, "opens_at"))
    };
    let z = if override_plaza {
        pz
    } else {
        manual.and_then(|v| at(v, "closes_at"))
    };
    let permanent = policy["mode"] == "permanent" && (!steam || shared_on_steam(row.id));
    let (start, end, rotation) = if permanent {
        let rotation = if a.is_none() && z.is_none() && row.start.is_some() {
            at(policy, "permanent_since").map(cycle).unwrap_or(0)
        } else {
            0
        };
        (parse("2020-01-01"), parse("2099-12-31 23:59:59"), rotation)
    } else if override_plaza && !nominated
        || !override_plaza && manual.is_some_and(|r| r["enabled"] != true)
    {
        return (None, next);
    } else if a.is_some() || z.is_some() {
        (a.or(row.start), z.or(row.end), 0)
    } else if row.start.is_some() && row.end.is_some() {
        let generation = cycle(instant);
        boundary(Some(rules.origin + (generation + 1) * rules.length), None);
        (
            row.start.map(|v| v + generation * rules.length),
            row.end.map(|v| v + generation * rules.length),
            generation,
        )
    } else {
        (row.start, row.end, 0)
    };
    boundary(start, end);
    if start.is_some_and(|t| t > instant) || end.is_some_and(|t| t < instant) {
        return (None, next);
    }
    let scope = if rotation == 0 {
        row.id.to_string()
    } else {
        format!("{}@{rotation}", row.id)
    };
    (Some(Window { scope, start, end }), next)
}

// Per-player sign state is grouped into one row. During a permanent festival,
// a role can enter all fifty sign panels without fifty inserts or checkpoints.
type State = std::collections::BTreeMap<String, [i64; 4]>; // last ordinal, login days, first ms, claimed mask
async fn state(tx: &mut Tx<'_>, uid: i64) -> Result<State, sqlx::Error> {
    let row: Option<String> =
        sqlx::query_scalar("SELECT state FROM of_native_econ_signs WHERE uid=$1")
            .bind(uid)
            .fetch_optional(&mut **tx)
            .await?;
    row.map(|v| serde_json::from_str(&v).map_err(|_| invalid("invalid sign ledger")))
        .transpose()
        .map(Option::unwrap_or_default)
}
async fn save(tx: &mut Tx<'_>, uid: i64, values: &State) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO of_native_econ_signs VALUES($1,$2) ON CONFLICT(uid) DO UPDATE SET state=EXCLUDED.state")
        .bind(uid).bind(serde_json::to_string(values).map_err(|_|invalid("invalid sign state"))?).execute(&mut **tx).await?;
    Ok(())
}
fn visit(values: &mut State, scope: &str, max: u32, unix: i64) -> bool {
    let today = (unix + OFFSET - 4 * 3600).div_euclid(86400) + 719163;
    use std::collections::btree_map::Entry as Slot;
    match values.entry(scope.to_owned()) {
        Slot::Vacant(e) => {
            e.insert([today, 1, unix * 1000, 0]);
            true
        }
        Slot::Occupied(mut e) => {
            let v = e.get_mut();
            if v[0] >= today {
                return false;
            }
            if v[1] == 0 {
                v[2] = unix * 1000
            }
            v[0] = today;
            v[1] = (v[1] + 1).min(i64::from(max));
            true
        }
    }
}
pub(super) async fn import(tx: &mut Tx<'_>, uid: i64, seed: &Value) -> Result<(), sqlx::Error> {
    let rules = ruleset()?;
    let scope = |s: &str| -> Option<String> {
        let (aid, cycle) = s.split_once('@').map_or((s, None), |(a, c)| (a, Some(c)));
        let id = aid.parse::<u32>().ok()?;
        if !rules.rows.iter().any(|r| r.id == id) {
            return None;
        }
        if cycle.is_some_and(|c| c.parse::<u32>().ok().is_none_or(|n| n == 0)) {
            return None;
        }
        Some(s.to_owned())
    };
    let mut ledger = State::new();
    for r in seed
        .get("login_days")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let raw = r[0]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| r[0].to_string());
        let Some(key) = scope(&raw) else { continue };
        let ints = |i: usize| {
            r[i].as_i64()
                .filter(|v| *v >= 0)
                .ok_or_else(|| invalid("invalid imported sign dates"))
        };
        ledger.insert(key, [ints(1)?, ints(2)?, ints(3)?, 0]);
    }
    for r in seed
        .get("activity_sign_claims")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let (scope_key, day) = r
            .as_str()
            .and_then(|s| s.split_once(':'))
            .ok_or_else(|| invalid("invalid sign receipt"))?;
        let Some(key) = scope(scope_key) else {
            continue;
        };
        let bit = day
            .parse::<u32>()
            .ok()
            .filter(|n| (1..32).contains(n))
            .ok_or_else(|| invalid("invalid sign reward day"))?;
        ledger.entry(key).or_default()[3] |= 1 << bit;
    }
    if !ledger.is_empty() {
        save(tx, uid, &ledger).await?;
    }
    Ok(())
}
pub(super) struct Schedule {
    pub(super) newcomer:Vec<u64>,
    newcomer_check:i64,
    pub(super) referral_frames: Frames,
    referral: super::referrals::ReferralView,
    sandbag: super::sandbag::SandbagView,
    ids: Vec<u32>,
    next: i64,
    revision: u64,
}
impl Schedule {
    pub(super) fn arm(self, p: &Peer) {
        *p.newcomer_counts.lock().unwrap()=self.newcomer;
        p.newcomer_next.store(self.newcomer_check, Ordering::Release);
        *p.referrals.lock().unwrap_or_else(|e| e.into_inner()) = self.referral;
        *p.sandbag.lock().unwrap_or_else(|e| e.into_inner()) = self.sandbag;
        *p.sign_activity_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = self.ids;
        p.activity_refresh_at.store(self.next, Ordering::Release);
        p.activity_policy_version
            .store(self.revision, Ordering::Release);
    }
}
fn activity(open: bool, mut ids: Vec<u32>) -> (u32, u32, Vec<u8>) {
    ids.sort_unstable();
    ids.dedup();
    (
        1982,
        0,
        ActivityChangeNotice {
            status: OK,
            is_open: open,
            activity_id: ids,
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
    old: &[u32],
    revision: u64,
    first_login: bool,
) -> Result<(Frames, Schedule), sqlx::Error> {
    let instant = stamp + OFFSET;
    let mut due = ((instant - 4 * 3600).div_euclid(86400) + 1) * 86400 + 4 * 3600;
    due = due.min((instant.div_euclid(86400) + 1) * 86400);
    let mut info = vec![];
    let mut open = vec![];
    let mut close = Vec::new();
    let (newcomer,boundary)=super::newcomer::window(stamp,cfg)?;
    due=due.min(boundary);
    if newcomer.is_some(){open.push(super::newcomer::ID)}else if old.contains(&super::newcomer::ID) || list(cfg,"events").iter().any(|r|n(r,"id",0)==super::newcomer::ID){close.push(super::newcomer::ID);}
    let rules = ruleset()?;
    let mut ledger = state(tx, uid).await?;
    let mut dirty = false;
    for row in &rules.rows {
        let (effective, next) = window(row, instant, cfg, steam);
        due = due.min(next);
        let Some(w) = effective else {
            if old.contains(&row.id) || list(cfg, "events").iter().any(|r| n(r, "id", 0) == row.id)
            {
                close.push(row.id);
            }
            continue;
        };
        open.push(row.id);
        let Some(steps) = rules.days.get(&row.template) else {
            continue;
        };
        let Some(max) = steps.keys().max() else {
            continue;
        };
        dirty |= visit(&mut ledger, &w.scope, *max, stamp);
        let [_, days, first, mask] = ledger[&w.scope];
        let ms = |s: Option<i64>| s.map_or(0, |x| (x - OFFSET) * 1000);
        info.push(PlayerActivitySignIn {
            activity_id: row.id,
            open_time: ms(w.start),
            close_time: ms(w.end),
            login_day: days as u32,
            reward_id: mask as u32,
            init_time: first / 1000,
        });
    }
    if dirty {
        save(tx, uid, &ledger).await?;
    }
    let wheels = super::wheels::open_ids(stamp, cfg, steam)?;
    open.extend(wheels.iter().copied());
    open.extend(super::regular::ids(stamp, cfg, steam)?);
    open.extend(super::sandbag::ids(stamp, cfg, steam)?);
    let until = super::referrals::presence(tx, uid, stamp, first_login).await?;
    if until > stamp {
        due = due.min(until + OFFSET);
    }
    open.extend(super::referrals::ids(stamp, cfg, steam, until)?);
    let reset = (instant - 18000).div_euclid(86400) * 86400 + 86400 + 18000;
    due = due.min(reset);
    for id in old
        .iter()
        .copied()
        .chain(list(cfg, "events").iter().map(|r| n(r, "id", 0)))
    {
        if (super::wheels::known(id)
            || super::regular::known(id)
            || super::sandbag::known(id)
            || super::referrals::known(id))
            && !open.contains(&id)
        {
            close.push(id);
        }
    }
    let mut out = Vec::new();
    if !close.is_empty() {
        out.push(activity(false, close))
    }
    if !open.is_empty() {
        out.push(activity(true, open.clone()))
    }
    out.push((
        1984,
        0,
        ActivitySignInDataNotice { status: OK, info }.encode_to_vec(),
    ));
    out.extend(super::wheels::login(tx, uid, &wheels).await?);
    let (bag, sandbag) = super::sandbag::login(tx, uid, stamp, cfg, steam).await?;
    out.extend(bag);
    let (referral_frames, referral) =
        super::referrals::login(tx, uid, stamp, cfg, steam, until, &Map::new()).await?;
    Ok((
        out,
        Schedule {
            newcomer:Vec::new(),newcomer_check:stamp+15,
            referral,
            referral_frames,
            sandbag,
            ids: open,
            next: due - OFFSET,
            revision,
        },
    ))
}
pub(crate) async fn sign_heartbeat(pool: &PgPool, p: &Peer) -> std::io::Result<()> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let rev = version();
    let due = p.activity_refresh_at.load(Ordering::Acquire);
    if due == 0 || (now < due && rev == p.activity_policy_version.load(Ordering::Acquire)) {
        super::sandbag::heartbeat(pool, p).await?;
        super::newcomer::heartbeat(pool,p,now).await?;
        return super::referrals::heartbeat(pool, p, now).await;
    }
    let run = async {
        let uid = i64::from(p.player.uid);
        let mut tx = pool.begin().await?;
        operation_session(&mut tx, uid, p.player.epoch).await?;
        let stamp: i64 =
            sqlx::query_scalar("SELECT floor(extract(epoch FROM transaction_timestamp()))::bigint")
                .fetch_one(&mut *tx)
                .await?;
        let old = p
            .sign_activity_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let cfg = super::staged::policy(&mut tx).await?;
        let steam =
            crate::economy::banners::Edition::source(&p.resource_version, &p.client_version)
                .steam();
        let (mut out, mut schedule) = login(
            &mut tx,
            uid,
            stamp,
            &cfg,
            crate::economy::banners::Edition::source(&p.resource_version, &p.client_version)
                .steam(),
            &old,
            rev,
            false,
        )
        .await?;
        let n = super::calendar::format(stamp + OFFSET);
        out.extend(super::staged::login(&mut tx, uid, &n, &cfg, steam).await?);
        out.extend(super::koi::login(&mut tx, uid, &n, stamp, &cfg, steam).await?);
        out.append(&mut schedule.referral_frames);
        out.extend(super::regular::login(&mut tx, uid, stamp, &cfg, steam).await?);
        out.extend(super::season::login(&mut tx, uid, stamp + OFFSET, &cfg, steam).await?);
        let (panel,counts)=super::newcomer::login(&mut tx,uid,stamp,&cfg).await?;
        out.extend(panel);schedule.newcomer=counts;
        tx.commit().await?;
        Ok::<_, sqlx::Error>((out, schedule))
    }
    .await
    .map_err(std::io::Error::other)?;
    for (id, no, body) in run.0 {
        p.send(id, no, body.into())?;
    }
    run.1.arm(p);
    Ok(())
}
pub(super) async fn claim(
    tx: &mut Tx<'_>,
    uid: i64,
    body: &[u8],
    packet: u32,
) -> Result<Frames, sqlx::Error> {
    let q: ActivitySignInReq = decode(body)?;
    let rules = ruleset()?;
    let rsp = |status, day, reward_id, rewards| {
        (
            1986,
            packet,
            ActivitySignInRsp {
                status,
                day,
                reward_id,
                rewards,
            }
            .encode_to_vec(),
        )
    };
    let Some(row) = rules.rows.iter().find(|e| e.id == q.activity_id) else {
        return Ok(vec![rsp(12, 0, 0, vec![])]);
    };
    let stamp: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch FROM transaction_timestamp()))::bigint")
            .fetch_one(&mut **tx)
            .await?;
    let policy = super::staged::policy(tx).await?;
    let Some(w) = window(row, stamp + OFFSET, &policy, false).0 else {
        return Ok(vec![rsp(310, 0, 0, vec![])]);
    };
    let Some(steps) = rules.days.get(&row.template) else {
        return Ok(vec![rsp(12, 0, 0, vec![])]);
    };
    let Some(amounts) = steps.get(&q.day).filter(|_| (1..32).contains(&q.day)) else {
        return Ok(vec![rsp(12, 0, 0, vec![])]);
    };
    let mut ledger = state(tx, uid).await?;
    let touched = visit(&mut ledger, &w.scope, *steps.keys().max().unwrap(), stamp);
    let entry = ledger.get_mut(&w.scope).unwrap();
    let mask = entry[3] as u32;
    let bit = 1u32 << q.day;
    let mut out = vec![];
    let result = if q.day as i64 > entry[1] {
        rsp(2, 0, 0, vec![])
    } else if mask & bit != 0 {
        rsp(207, q.day, mask, vec![])
    } else {
        match crate::economy::grants::activity_rewards(tx, uid, amounts).await? {
            Ok((earned, frames)) => {
                entry[3] = i64::from(mask | bit);
                out.extend(frames);
                rsp(OK, q.day, mask | bit, earned)
            }
            Err(code) => rsp(code, q.day, mask, vec![]),
        }
    };
    let claimed = ledger[&w.scope][3] != i64::from(mask);
    if touched || claimed {
        save(tx, uid, &ledger).await?;
    }
    out.push(result);
    Ok(out)
}
