use super::*;
use crate::{network::Peer, proto as pb};
use std::sync::atomic::{AtomicI64, Ordering};
mod actions;
mod restore;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(in crate::economy) use tests::native_referrals;
pub(crate) use actions::referral_request;
pub(super) use restore::import;
const CN: i64 = 28800;
struct Task {
    goal: u32,
    previous: u32,
    condition: u32,
    target: i64,
    items: Vec<(u32, i64)>,
}
struct Entry {
    id: u32,
    kind: u32,
    begin: i64,
    end: i64,
    peer: u32,
    sand: u32,
    items: Vec<(u32, i64)>,
    tasks: Vec<Task>,
}
struct Rules {
    entries: Vec<Entry>,
    absence: i64,
    duration: i64,
    reset: i64,
}
static RULES: OnceLock<Rules> = OnceLock::new();
fn rules() -> Result<&'static Rules, sqlx::Error> {
    RULES
        .get()
        .ok_or_else(|| invalid("missing referral catalog"))
}
pub(super) fn load(dir: &Path) -> Result<(), sqlx::Error> {
    let sheet = |f: &str| -> Result<Value, sqlx::Error> {
        serde_json::from_slice(&std::fs::read(dir.join("data").join(format!("{f}.json")))?)
            .map_err(|_| invalid("invalid referral resource"))
    };
    let table = |v: &Value, section: &str| {
        list(&v[section], "datas")
            .iter()
            .filter(|r| n(r, "i_d", 0) > 0)
            .map(|r| (n(r, "i_d", 0), r.clone()))
            .collect::<Table>()
    };
    let acts = sheet("Activity")?;
    let invites = sheet("ActivityInvite")?;
    let interactions = sheet("InteractionActivity")?;
    let goals = table(&sheet("Achieve")?, "achieve");
    let invite = table(&invites, "activity_invite");
    let invite_tasks = table(&invites, "activity_invite_quest");
    let recall = table(&interactions, "recall_activity");
    let home = table(&interactions, "homecoming_reward");
    let a = list(&acts["activity"], "datas");
    let mut entries = Vec::new();
    let goods = |v: &Value, k: &str| {
        list(v, k)
            .iter()
            .map(|r| (n(r, "item_i_d", 0), i64::from(n(r, "item_num", 0))))
            .collect::<Vec<_>>()
    };
    for r in a
        .iter()
        .filter(|r| matches!(n(r, "new_activity_type", 0), 8 | 10 | 11))
    {
        let id = n(r, "i_d", 0);
        let kind = n(r, "new_activity_type", 0);
        let tid = n(r, "activity_i_d", id);
        let date = |k: &str| {
            r[k].as_str()
                .and_then(calendar::parse)
                .ok_or_else(|| invalid("invalid referral dates"))
        };
        let related = |k: u32| {
            a.iter()
                .find(|v| {
                    n(v, "new_activity_type", 0) == k
                        && v["opening_time"] == r["opening_time"]
                        && v["closing_time"] == r["closing_time"]
                })
                .map_or(0, |v| n(v, "i_d", 0))
        };
        let mut items = Vec::new();
        let lst = if kind == 8 {
            let cfg = invite
                .get(&tid)
                .ok_or_else(|| invalid("unknown invitation template"))?;
            items = goods(cfg, "activity_invite_item");
            list(
                invite_tasks
                    .get(&n(cfg, "invitor_quest_group", 0))
                    .ok_or_else(|| invalid("unknown invite task group"))?,
                "activity_invite_quest_pool_item",
            )
        } else {
            if kind == 11 {
                let cfg = home
                    .get(&tid)
                    .ok_or_else(|| invalid("invalid homecoming group"))?;
                items = goods(cfg, "homecoming_reward_item");
            }
            list(
                recall
                    .get(&tid)
                    .ok_or_else(|| invalid("unknown returning task group"))?,
                "recall_activity_item",
            )
        };
        let mut tasks = Vec::new();
        for t in lst {
            let goal = if kind == 8 {
                n(t, "achieve_i_d", 0)
            } else {
                n(t, "achieve_condition_i_d", 0)
            };
            let cfg = goals
                .get(&goal)
                .ok_or_else(|| invalid("unknown referral goal"))?;
            tasks.push(Task {
                goal,
                previous: n(t, "complete_i_d", 0),
                condition: n(cfg, "new_achieve_condition", 0),
                target: i64::from(n(cfg, "count_param", 1)),
                items: goods(
                    t,
                    if kind == 8 {
                        "activity_invite_pool_reward_item"
                    } else {
                        "recall_activity_reward_item"
                    },
                ),
            });
        }
        entries.push(Entry {
            id,
            kind,
            begin: date("opening_time")?,
            end: date("closing_time")?,
            peer: related(if kind == 10 { 11 } else { 10 }),
            sand: related(12),
            items,
            tasks,
        });
    }
    let config = sheet("GlobalConfig")?;
    let number = |k: &str| {
        list(&config["config"], "datas")
            .iter()
            .find(|v| v["key"] == k)
            .and_then(|v| v["values"][0].as_str()?.parse::<i64>().ok())
            .ok_or_else(|| invalid("missing returning configuration"))
    };
    RULES
        .set(Rules {
            entries,
            absence: number("ReturningUserJudgement")? * 86400,
            duration: number("ReturningDurationTime")? * 86400,
            reset: number("SystemRefreshTime")? * 3600,
        })
        .map_err(|_| invalid("duplicate referral rules"))
}
#[derive(Clone, Copy)]
struct Open<'a> {
    row: &'a Entry,
    key: i64,
    begin: i64,
    end: i64,
}
impl Entry {
    fn open(&self, stamp: i64, cfg: &Value, steam: bool) -> Option<Open<'_>> {
        let (key, begin, end) = if self.kind != 8 {
            sandbag::festival(self.id, stamp, cfg, steam)?
        } else {
            let manual = list(cfg, "events")
                .iter()
                .find(|r| n(r, "id", 0) == self.id);
            let plaza = &cfg["plaza"];
            let at = |v: &Value, k: &str| v[k].as_str().and_then(calendar::parse);
            let now = stamp + CN;
            let in_plaza = at(plaza, "opens_at")
                .zip(at(plaza, "closes_at"))
                .is_some_and(|(a, z)| a <= now && now <= z)
                && list(plaza, "activities")
                    .iter()
                    .any(|v| v.as_u64() == Some(u64::from(self.id)));
            let (a, z) = if cfg["mode"] == "permanent" && !steam {
                (
                    calendar::parse("2020-01-01")?,
                    calendar::parse("2099-12-31 23:59:59")?,
                )
            } else if in_plaza {
                (at(plaza, "opens_at")?, at(plaza, "closes_at")?)
            } else {
                if manual.is_some_and(|v| v["enabled"] != true) {
                    return None;
                }
                (
                    manual.and_then(|r| at(r, "opens_at")).unwrap_or(self.begin),
                    manual.and_then(|r| at(r, "closes_at")).unwrap_or(self.end),
                )
            };
            if a > now || now > z {
                return None;
            }
            (i64::from(self.id), a, z)
        };
        Some(Open {
            row: self,
            key,
            begin,
            end,
        })
    }
}
fn related(key: i64, id: u32) -> i64 {
    (key & !i64::from(u32::MAX)) | i64::from(id)
}
pub(super) fn known(id: u32) -> bool {
    RULES
        .get()
        .is_some_and(|r| r.entries.iter().any(|e| e.id == id))
}
pub(super) async fn presence(
    tx: &mut Tx<'_>,
    uid: i64,
    stamp: i64,
    login: bool,
) -> Result<i64, sqlx::Error> {
    let r = rules()?;
    sqlx::query_scalar("INSERT INTO of_native_referral_presence AS old(uid,last_seen,until) VALUES($1,$2,0) ON CONFLICT(uid) DO UPDATE SET until=CASE WHEN $3 AND excluded.last_seen-old.last_seen>=$4 THEN excluded.last_seen+$5 ELSE old.until END,last_seen=greatest(old.last_seen,excluded.last_seen) RETURNING until").bind(uid).bind(stamp).bind(login).bind(r.absence).bind(r.duration).fetch_one(&mut **tx).await
}
pub(super) fn ids(
    stamp: i64,
    cfg: &Value,
    steam: bool,
    until: i64,
) -> Result<Vec<u32>, sqlx::Error> {
    Ok(rules()?
        .entries
        .iter()
        .filter(|r| r.kind != 11 || until > stamp)
        .filter_map(|r| r.open(stamp, cfg, steam).map(|w| w.row.id))
        .collect())
}

#[derive(Clone, Default, PartialEq)]
pub(super) struct Fingerprint {
    counts: Map<u32, i64>,
    awards: Set<u32>,
    registered: bool,
    totals: Map<u32, u32>,
}
#[derive(Default)]
pub(crate) struct ReferralView {
    seen: Map<i64, Fingerprint>,
    participant: bool,
    next: AtomicI64,
}
async fn user_code(tx: &mut Tx<'_>, uid: i64, key: i64) -> Result<String, sqlx::Error> {
    let old: Option<String> =
        sqlx::query_scalar("SELECT code FROM of_native_referral_codes WHERE owner=$1 AND event=$2")
            .bind(uid)
            .bind(key)
            .fetch_optional(&mut **tx)
            .await?;
    if let Some(code) = old {
        return Ok(code);
    }
    loop {
        let code = hex::encode_upper(rand::random::<[u8; 5]>());
        let new:Option<String>=sqlx::query_scalar("INSERT INTO of_native_referral_codes VALUES($1,$2,$3) ON CONFLICT(code) DO NOTHING RETURNING code").bind(uid).bind(key).bind(code).fetch_optional(&mut **tx).await?;
        if let Some(code) = new {
            return Ok(code);
        }
    }
}
async fn day_seen(tx: &mut Tx<'_>, uid: i64, key: i64, stamp: i64) -> Result<(), sqlx::Error> {
    let day = calendar::format(stamp + CN - rules()?.reset)[..10].to_owned();
    sqlx::query("INSERT INTO of_native_referral_days VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
        .bind(uid)
        .bind(key)
        .bind(day)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
async fn counts(tx: &mut Tx<'_>, uid: i64, w: Open<'_>) -> Result<Map<u32, i64>, sqlx::Error> {
    let values = if w.row.kind == 11 {
        let (hits,days):(i64,i64)=sqlx::query_as("SELECT coalesce(sum(hits),0)::bigint,count(*) FROM of_native_sandbag_days WHERE uid=$1 AND event=$2").bind(uid).bind(related(w.key,w.row.sand)).fetch_one(&mut **tx).await?;
        Map::from([(183, hits), (184, days), (82, 1)])
    } else if w.row.kind == 8 {
        let (guests,leveled,orders):(i64,i64,i64)=sqlx::query_as("SELECT count(*),count(*) FILTER(WHERE p.level>=3),count(*) FILTER(WHERE (SELECT count(*) FROM of_native_econ_gift_receipts g WHERE g.uid=l.guest)>l.prior_orders) FROM of_native_referral_links l JOIN of_native_players p ON p.uid=l.guest WHERE l.owner=$1 AND l.event=$2").bind(uid).bind(w.key).fetch_one(&mut **tx).await?;
        Map::from([(170, guests), (171, leveled), (173, orders)])
    } else {
        let (guests,days):(i64,i64)=sqlx::query_as("SELECT count(*),coalesce(sum((SELECT count(*) FROM of_native_referral_days d WHERE d.guest=l.guest AND d.event=l.event)),0)::bigint FROM of_native_referral_links l WHERE l.owner=$1 AND l.event=$2").bind(uid).bind(w.key).fetch_one(&mut **tx).await?;
        Map::from([(185, guests), (186, days)])
    };
    Ok(values)
}
async fn view(
    tx: &mut Tx<'_>,
    uid: i64,
    w: Open<'_>,
    stamp: i64,
    last: Option<&Fingerprint>,
) -> Result<(Frames, Fingerprint), sqlx::Error> {
    let key = if w.row.kind == 11 {
        related(w.key, w.row.peer)
    } else {
        w.key
    };
    let registered: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM of_native_referral_links WHERE event=$1 AND guest=$2)",
    )
    .bind(key)
    .bind(uid)
    .fetch_one(&mut **tx)
    .await?;
    if registered && w.row.kind == 11 {
        day_seen(tx, uid, key, stamp).await?;
    }
    let counts = counts(tx, uid, w).await?;
    let awards: Set<u32> = sqlx::query_scalar::<_, i64>(
        "SELECT goal FROM of_native_referral_claims WHERE uid=$1 AND event=$2",
    )
    .bind(uid)
    .bind(w.key)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .map(|i| i as u32)
    .collect();
    let totals: Map<u32, u32> = if w.row.kind == 8 {
        let ids = rules()?
            .entries
            .iter()
            .filter(|r| r.kind == 8)
            .map(|r| i64::from(r.id))
            .collect::<Vec<_>>();
        sqlx::query_as::<_,(i64,i64)>("SELECT l.event & 4294967295,count(*) FROM of_native_referral_links l JOIN of_native_referral_codes c ON c.event=l.event AND c.owner=l.owner WHERE l.owner=$1 AND (l.event & 4294967295)=ANY($2) GROUP BY (l.event & 4294967295)").bind(uid).bind(ids).fetch_all(&mut **tx).await?.into_iter().map(|(i,n)|(i as u32,n as u32)).collect()
    } else {
        Map::new()
    };
    let state = Fingerprint {
        counts,
        awards,
        registered,
        totals,
    };
    if last == Some(&state) {
        return Ok((vec![], state));
    }
    let code=if w.row.kind==11{String::new()}else{user_code(tx,uid,w.key).await?};
    Ok((render(w,&state,code),state))
}
fn render(w:Open<'_>,state:&Fingerprint,code:String)->Frames{
    let base = Some(pb::PlayerActivityBase {
        activity_id: w.row.id,
        activity_type: w.row.kind as i32,
        open_time: (w.begin - CN) * 1000,
        close_time: (w.end - CN) * 1000,
    });
    let rewards = state.awards.iter().copied().collect::<Vec<_>>();
    let mut output = Vec::new();
    let data = if w.row.kind == 8 {
        let total = state.totals.values().copied().sum();
        output.push((
            2256,
            0,
            pb::ActivityInviteCountUpdateNotice {
                status: OK,
                invited_total: total,
                invited_count: state.totals.iter().map(|(&id, &n)| (id, n)).collect(),
            }
            .encode_to_vec(),
        ));
        (
            2251,
            0,
            pb::ActivityInviteNotice {
                status: OK,
                info: vec![pb::PlayerActivityInviteData {
                    base,
                    invited: state.counts.get(&170).copied().unwrap_or(0) as u32,
                    rewarded_tasks: rewards,
                    invited_total: total,
                    invite_code: code,
                    been_invited: state.registered,
                }],
            }
            .encode_to_vec(),
        )
    } else {
        (
            4510,
            0,
            pb::ActivityRecallNotice {
                status: OK,
                info: vec![pb::PlayerActivityRecallData {
                    base,
                    rewarded_tasks: rewards,
                    invite_code: code,
                    been_invited: state.registered,
                }],
            }
            .encode_to_vec(),
        )
    };
    let achieves = w
        .row
        .tasks
        .iter()
        .map(|t| pb::Achieve {
            achieve_id: t.goal,
            count: t.target.min(*state.counts.get(&t.condition).unwrap_or(&0)) as u64,
        })
        .collect();
    output.push((
        1720,
        0,
        pb::AchieveNotice {
            status: OK,
            achieves,
        }
        .encode_to_vec(),
    ));
    output.push(data);
    output
}
pub(super) async fn login(
    tx: &mut Tx<'_>,
    uid: i64,
    stamp: i64,
    cfg: &Value,
    steam: bool,
    until: i64,
    prior: &Map<i64, Fingerprint>,
) -> Result<(Frames, ReferralView), sqlx::Error> {
    let mut out = Vec::new();
    let mut state = ReferralView::default();
    let available=rules()?.entries.iter().filter(|r|r.kind!=11||until>stamp).filter_map(|r|r.open(stamp,cfg,steam)).collect::<Vec<_>>();
    if available.is_empty(){return Ok((out,state))}
    let inactive=until<=stamp && sqlx::query_scalar::<_,bool>("SELECT NOT EXISTS (SELECT FROM of_native_referral_links WHERE owner=$1) AND NOT EXISTS (SELECT FROM of_native_referral_links WHERE guest=$1) AND NOT EXISTS (SELECT FROM of_native_referral_claims WHERE uid=$1)").bind(uid).fetch_one(&mut **tx).await?;
    if inactive{
        let keys=available.iter().map(|w|w.key).collect::<Vec<_>>();
        let candidates=keys.iter().map(|_|hex::encode_upper(rand::random::<[u8;5]>())).collect::<Vec<_>>();
        let existing:Vec<(i64,String)>=sqlx::query_as("WITH inserted AS (INSERT INTO of_native_referral_codes(owner,event,code)
            SELECT $1,k,candidate FROM unnest($2::bigint[],$3::text[]) proposed(k,candidate) WHERE NOT EXISTS (
                SELECT FROM of_native_referral_codes c WHERE c.owner=$1 AND c.event=k) ON CONFLICT DO NOTHING RETURNING event,code)
            SELECT event,code FROM inserted UNION ALL SELECT event,code FROM of_native_referral_codes WHERE owner=$1 AND event=ANY($2)").bind(uid).bind(keys).bind(candidates).fetch_all(&mut **tx).await?;
        let mut codes=existing.into_iter().collect::<Map<_,_>>();
        for w in available{
            let empty=Fingerprint::default();if prior.get(&w.key)!=Some(&empty){
                let code=match codes.remove(&w.key){Some(v)=>v,None=>user_code(tx,uid,w.key).await?};
                out.extend(render(w,&empty,code));
            }state.seen.insert(w.key,empty);
        }
    }else{
        for w in available{
            let (delta, s) = view(tx, uid, w, stamp, prior.get(&w.key)).await?;
            state.participant |= w.row.kind == 11
                || s.registered
                || s.counts
                    .get(&170)
                    .or_else(|| s.counts.get(&185))
                    .is_some_and(|v| *v > 0);
            state.seen.insert(w.key, s);
            out.extend(delta);
        }
    }
    state.next.store(stamp + 10, Ordering::Release);
    Ok((out, state))
}
pub(super) async fn heartbeat(db: &PgPool, p: &Peer, now: i64) -> std::io::Result<()> {
    let dirty = p.referral_dirty.swap(false, Ordering::AcqRel);
    let old = {
        let v = p.referrals.lock().unwrap_or_else(|e| e.into_inner());
        if !dirty && (!v.participant || v.next.load(Ordering::Acquire) > now) {
            return Ok(());
        }
        v.seen.clone()
    };
    let run = async {
        let uid = i64::from(p.player.uid);
        let mut tx = db.begin().await?;
        operation_session(&mut tx, uid, p.player.epoch).await?;
        let cfg = staged::policy(&mut tx).await?;
        let until: Option<i64> =
            sqlx::query_scalar("SELECT until FROM of_native_referral_presence WHERE uid=$1")
                .bind(uid)
                .fetch_optional(&mut *tx)
                .await?;
        let (out, state) = login(
            &mut tx,
            uid,
            now,
            &cfg,
            crate::economy::steam(&p.resource_version, &p.client_version),
            until.unwrap_or(0),
            &old,
        )
        .await?;
        tx.commit().await?;
        Ok::<_, sqlx::Error>((out, state))
    }
    .await
    .map_err(std::io::Error::other)?;
    *p.referrals.lock().unwrap_or_else(|e| e.into_inner()) = run.1;
    for (id, no, raw) in run.0 {
        p.send(id, no, raw.into())?;
    }
    Ok(())
}
