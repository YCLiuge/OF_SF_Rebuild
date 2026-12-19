use super::*;
use crate::economy::banners::Edition;

pub(in crate::economy::shop) async fn import(
    tx: &mut Tx<'_>,
    uid: i64,
    s: &Value,
) -> Result<(), sqlx::Error> {
    let entries = |k: &str| s.get(k).and_then(Value::as_array).into_iter().flatten();
    if let Some(v) = s.get("regular_finished") {
        let ids = v
            .as_array()
            .ok_or_else(|| invalid("invalid regular quest completion list"))?
            .iter()
            .map(|i| {
                i.as_i64()
                    .filter(|n| (1..=i64::from(u32::MAX)).contains(n))
                    .ok_or_else(|| invalid("invalid completed quest ID"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        register_quests(tx, uid, &ids).await?;
    }
    let text = |v: &Value| {
        v.as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| v.to_string())
    };
    for r in entries("regular_counts") {
        let int = |i: usize| {
            r[i].as_i64()
                .ok_or_else(|| invalid("invalid regular event counter"))
        };
        sqlx::query("INSERT INTO of_native_regular_counts VALUES($1,$2,$3,$4,$5,$6)")
            .bind(uid)
            .bind(text(&r[0]))
            .bind(text(&r[1]))
            .bind(int(2)?)
            .bind(int(3)?)
            .bind(int(4)?)
            .execute(&mut **tx)
            .await?;
    }
    for (field, domain) in [
        ("regular_claims", "regular"),
        ("wish_claims", "wish"),
        ("dessert_claims", "dessert"),
    ] {
        let keys = entries(field).map(&text).collect::<Vec<_>>();
        if !keys.is_empty() {
            sqlx::query("INSERT INTO of_native_regular_claims SELECT $1,$2,unnest($3::text[])")
                .bind(uid)
                .bind(domain)
                .bind(keys)
                .execute(&mut **tx)
                .await?;
        }
    }
    for r in entries("login_days") {
        let scope = text(&r[0]);
        if scope.split('@').next() != Some("260326131") {
            continue;
        }
        let vals = |index: usize| {
            r[index]
                .as_i64()
                .ok_or_else(|| invalid("invalid wish login day"))
        };
        sqlx::query(
            "INSERT INTO of_native_regular_wish(uid,edition,last_day,days) VALUES($1,$2,$3,$4)",
        )
        .bind(uid)
        .bind(scope)
        .bind(vals(1)?)
        .bind(vals(2)?)
        .execute(&mut **tx)
        .await?;
    }
    for r in entries("wish_text") {
        sqlx::query("INSERT INTO of_native_regular_wish(uid,edition,txt) VALUES($1,$2,$3) ON CONFLICT(uid,edition) DO UPDATE SET txt=excluded.txt").bind(uid).bind(text(&r[0])).bind(text(&r[1])).execute(&mut **tx).await?;
    }
    Ok(())
}
async fn register_quests(tx: &mut Tx<'_>, uid: i64, ids: &[i64]) -> Result<(), sqlx::Error> {
    if !ids.is_empty() {
        sqlx::query("INSERT INTO of_native_regular_finished SELECT $1,unnest($2::bigint[]) ON CONFLICT DO NOTHING").bind(uid).bind(ids).execute(&mut **tx).await?;
    }
    sqlx::query("UPDATE of_native_econ_roots SET regular_quests_imported=true WHERE uid=$1 AND NOT regular_quests_imported").bind(uid).execute(&mut **tx).await?;
    Ok(())
}
fn day(stamp: i64) -> String {
    calendar::format(stamp + CN - 18000)[..10].to_owned()
}
fn period(g: &Goal, day: &str) -> String {
    if g.pool == 3 {
        String::new()
    } else {
        day.to_owned()
    }
}
fn receipt(w: &Window<'_>, g: &Goal, day: &str) -> (&'static str, String) {
    match w.panel.id {
        WISH => ("wish", w.scope.clone()),
        DAILY => ("dessert", format!("{DAILY}:{day}:{}", g.id)),
        _ => (
            "regular",
            format!("{}:{}:{}", w.scope, period(g, day), g.id),
        ),
    }
}
struct Progress<'a> {
    goal: &'a Goal,
    count: u32,
    claimed: bool,
}
struct State<'a> {
    info: pb::PlayerActivityRegular,
    progress: Vec<Progress<'a>>,
}
fn frames(states: &[State<'_>], group: u8) -> Frames {
    let mut counts = Vec::new();
    let mut info = Vec::new();
    for s in states {
        let id = s.info.activity_id;
        let own = match id {
            DAILY => 0,
            WISH => 2,
            _ => 1,
        };
        if own != group {
            continue;
        }
        info.push(s.info.clone());
        counts.extend(s.progress.iter().map(|r| pb::Achieve {
            achieve_id: r.goal.id,
            count: u64::from(r.count),
        }));
    }
    let mut out = Vec::new();
    if !counts.is_empty() {
        out.push((
            1720,
            0,
            pb::AchieveNotice {
                status: OK,
                achieves: counts,
            }
            .encode_to_vec(),
        ));
    }
    if !info.is_empty() {
        out.push((
            1994,
            0,
            pb::ActivityRegularDataNotice { status: OK, info }.encode_to_vec(),
        ));
    }
    out
}

async fn snapshot<'a>(
    tx: &mut Tx<'_>,
    uid: i64,
    stamp: i64,
    windows: &[Window<'a>],
) -> Result<Vec<State<'a>>, sqlx::Error> {
    if windows.is_empty() {
        return Ok(vec![]);
    }
    let day = day(stamp);
    let mut keys = Vec::new();
    let mut ach = Vec::new();
    let mut login_scopes = Vec::new();
    let mut quest_ids = Set::new();
    let options: Vec<_> = windows
        .iter()
        .map(|w| {
            let goals = selected(w.panel, uid, &day);
            if w.panel.id != WISH && goals.iter().any(|g| g.pool == 3 && g.kind == 82) {
                login_scopes.push(w.scope.clone());
            }
            for g in &goals {
                keys.push(receipt(w, g, &day).1);
                if g.pool == 3 && g.kind != 82 {
                    ach.push(i64::from(g.id));
                }
                if g.kind == 136 {
                    quest_ids.extend(g.param.iter().copied());
                }
            }
            goals
        })
        .collect();
    if !login_scopes.is_empty() {
        sqlx::query("WITH seen AS (INSERT INTO of_native_regular_counts SELECT $1,unnest($2::text[]),$3,82,0,1 ON CONFLICT DO NOTHING RETURNING uid,edition)
         INSERT INTO of_native_regular_counts SELECT uid,edition,'',82,0,1 FROM seen ON CONFLICT(uid,edition,period,kind,param) DO UPDATE SET count=of_native_regular_counts.count+1").bind(uid).bind(login_scopes).bind(&day).execute(&mut **tx).await?;
    }
    let scopes = windows.iter().map(|w| w.scope.clone()).collect::<Vec<_>>();
    let totals:Vec<(String,String,i64,i64,i64)>=sqlx::query_as("SELECT edition,period,kind,param,count FROM of_native_regular_counts WHERE uid=$1 AND edition=ANY($2) AND (period='' OR period=$3)").bind(uid).bind(scopes).bind(&day).fetch_all(&mut **tx).await?;
    let received: Set<(String, String)> = sqlx::query_as(
        "SELECT system,key FROM of_native_regular_claims WHERE uid=$1 AND key=ANY($2)",
    )
    .bind(uid)
    .bind(keys)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .collect();
    let lifetime: Map<i64, i64> = if ach.is_empty() {
        Map::new()
    } else {
        sqlx::query_as("SELECT achievement,count FROM of_native_econ_achievements WHERE uid=$1 AND achievement=ANY($2)").bind(uid).bind(ach).fetch_all(&mut **tx).await?.into_iter().collect()
    };
    let finished = if quest_ids.is_empty() {
        Set::new()
    } else {
        let mut done: Set<u32> = sqlx::query_scalar::<_, i64>(
            "SELECT quest FROM of_native_regular_finished WHERE uid=$1 AND quest=ANY($2)",
        )
        .bind(uid)
        .bind(quest_ids.iter().copied().map(i64::from).collect::<Vec<_>>())
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(|i| i as u32)
        .collect();
        if !quest_ids.is_subset(&done) {
            let legacy:Option<Option<Vec<u8>>>=sqlx::query_scalar("SELECT p.main_snapshot FROM of_native_econ_roots r JOIN of_native_players p USING(uid) WHERE r.uid=$1 AND r.version IS NULL AND NOT r.regular_quests_imported").bind(uid).fetch_optional(&mut **tx).await?;
            if let Some(bytes) = legacy {
                let main: pb::PlayerMainDataRsp = decode(&bytes.unwrap_or_default())?;
                let finished = main
                    .quest_detail
                    .into_iter()
                    .flat_map(|d| d.quests)
                    .filter(|q| q.status == 3)
                    .map(|q| i64::from(q.quest_id))
                    .collect::<Vec<_>>();
                done.extend(finished.iter().map(|i| *i as u32));
                register_quests(tx, uid, &finished).await?;
            }
        }
        done
    };
    let mut output = Vec::new();
    for (w, goals) in windows.iter().zip(options) {
        let ms = |v: Option<i64>| v.map_or(0, |t| (t - CN) * 1000);
        let mut info = pb::PlayerActivityRegular {
            activity_id: w.panel.id,
            open_time: ms(w.start),
            close_time: ms(w.end),
            ..Default::default()
        };
        let mut progress = vec![];
        let mut wish = 0;
        if w.panel.id == WISH {
            let ordinal = (stamp + CN - 14400).div_euclid(86400) + 719163;
            let max = goals
                .first()
                .ok_or_else(|| invalid("wish login milestone missing"))?
                .target;
            let row:Option<(i64,bool)>=sqlx::query_as("INSERT INTO of_native_regular_wish(uid,edition,last_day,days) VALUES($1,$2,$3,1) ON CONFLICT(uid,edition) DO UPDATE SET last_day=excluded.last_day,days=least(of_native_regular_wish.days+1,$4) WHERE of_native_regular_wish.last_day<excluded.last_day RETURNING days,txt<>''").bind(uid).bind(&w.scope).bind(ordinal).bind(i64::from(max)).fetch_optional(&mut **tx).await?;
            let (days, has_text) = match row {
                Some(row) => row,
                None => sqlx::query_as(
                    "SELECT days,txt<>'' FROM of_native_regular_wish WHERE uid=$1 AND edition=$2",
                )
                .bind(uid)
                .bind(&w.scope)
                .fetch_one(&mut **tx)
                .await?,
            };
            wish = days;
            info.param1 = has_text;
        }
        for g in goals {
            let (domain, key) = receipt(w, g, &day);
            let claimed = received.contains(&(domain.into(), key));
            let at = period(g, &day);
            let param = i64::from(*g.param.first().unwrap_or(&0));
            let own = totals
                .iter()
                .find(|(scope, period, kind, argument, _)| {
                    scope == &w.scope
                        && period == &at
                        && *kind == i64::from(g.kind)
                        && *argument == param
                })
                .map_or(0, |r| r.4);
            let count = if w.panel.id == WISH {
                wish
            } else if g.kind == 82 && g.pool != 3 {
                1
            } else if g.kind == 136 && !g.param.is_empty() {
                i64::from(finished.contains(&g.param[0]))
            } else if g.pool == 3 && g.kind != 82 {
                own.max(*lifetime.get(&i64::from(g.id)).unwrap_or(&0))
            } else {
                own
            };
            let row = pb::ActivityRegularAchieve {
                achieve_id: g.id,
                is_reward: claimed,
            };
            match g.pool {
                3 => info.pool_achieve.push(row),
                4 => info.daily_refresh_achieve.push(row),
                _ => info.daily_achieve.push(row),
            }
            progress.push(Progress {
                goal: g,
                count: count.clamp(0, i64::from(g.target)) as u32,
                claimed,
            });
        }
        output.push(State { info, progress });
    }
    Ok(output)
}
pub(in crate::economy::shop) async fn login(
    tx: &mut Tx<'_>,
    uid: i64,
    stamp: i64,
    cfg: &Value,
    steam: bool,
) -> Result<Frames, sqlx::Error> {
    let rules = rules()?;
    let windows: Vec<_> = rules
        .panels
        .iter()
        .filter_map(|r| rules.window(r, stamp, cfg, steam, true))
        .collect();
    let summary = snapshot(tx, uid, stamp, &windows).await?;
    let mut out = Vec::new();
    for group in 0..3 {
        out.extend(frames(&summary, group));
    }
    Ok(out)
}
async fn now(tx: &mut Tx<'_>) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT floor(extract(epoch FROM transaction_timestamp()))::bigint")
        .fetch_one(&mut **tx)
        .await
}
/// Record a server-observed gameplay fact in the caller's player transaction.
/// Request retries are fenced by the enclosing gameplay command receipt.
pub(crate) async fn regular_record(
    tx: &mut Tx<'_>,
    uid: i64,
    kind: u32,
    amount: i64,
    param: Option<u32>,
    steam: bool,
) -> Result<Frames, sqlx::Error> {
    let r = rules()?;
    if kind == 136 && amount > 0 {
        if let Some(quest) = param {
            sqlx::query(
                "INSERT INTO of_native_regular_finished VALUES($1,$2) ON CONFLICT DO NOTHING",
            )
            .bind(uid)
            .bind(i64::from(quest))
            .execute(&mut **tx)
            .await?;
        }
    }
    let matches = |g: &Goal| g.kind == kind && g.param.as_slice() == param.as_slice();
    if amount <= 0 || !r.panels.iter().any(|p| p.goals.iter().any(matches)) {
        return Ok(vec![]);
    }
    let stamp = now(tx).await?;
    let cfg = staged::policy(tx).await?;
    let day = day(stamp);
    let mut counts = Vec::new();
    for p in &r.panels {
        if matches!(p.id, DAILY | WISH) || !p.goals.iter().any(matches) {
            continue;
        }
        let Some(w) = r.window(p, stamp, &cfg, steam, true) else {
            continue;
        };
        let mut groups = Map::<String, Vec<&Goal>>::new();
        for g in selected(p, uid, &day).into_iter().filter(|g| matches(g)) {
            groups.entry(period(g, &day)).or_default().push(g);
        }
        for (per, goals) in groups {
            let total:i64=sqlx::query_scalar("INSERT INTO of_native_regular_counts VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(uid,edition,period,kind,param) DO UPDATE SET count=of_native_regular_counts.count+excluded.count RETURNING count").bind(uid).bind(&w.scope).bind(per).bind(i64::from(kind)).bind(i64::from(param.unwrap_or(0))).bind(amount).fetch_one(&mut **tx).await?;
            for g in goals {
                if total - amount < i64::from(g.target) {
                    counts.push(pb::Achieve {
                        achieve_id: g.id,
                        count: total.min(i64::from(g.target)) as u64,
                    });
                }
            }
        }
    }
    Ok(if counts.is_empty() {
        vec![]
    } else {
        vec![(
            1720,
            0,
            pb::AchieveNotice {
                status: OK,
                achieves: counts,
            }
            .encode_to_vec(),
        )]
    })
}
pub(crate) async fn regular_request(
    pool: &PgPool,
    uid: i64,
    epoch: i64,
    msg: u32,
    packet: u32,
    body: &[u8],
    resource: &str,
    client: &str,
) -> Result<Frames, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let session = operation_session(&mut tx, uid, epoch).await?;
    let key = match msg {
        1995 => decode::<pb::ActivityRegularRewardReq>(body)?.encode_to_vec(),
        4515 => decode::<pb::ActivityUploadWishTxtReq>(body)?.encode_to_vec(),
        _ => return Err(invalid("unknown regular event request")),
    };
    if packet != 0 {
        let found:Option<Vec<u8>>=sqlx::query_scalar("SELECT reply FROM of_native_econ_cmd_receipts WHERE uid=$1 AND session=$2 AND cmd=$3 AND packet=$4 AND request=$5").bind(uid).bind(session).bind(msg as i32).bind(i64::from(packet)).bind(&key).fetch_optional(&mut *tx).await?;
        if let Some(raw) = found {
            tx.commit().await?;
            return Ok(vec![(msg + 1, packet, raw)]);
        }
    }
    let output = request(
        &mut tx,
        uid,
        msg,
        packet,
        body,
        Edition::source(resource, client).steam(),
    )
    .await?;
    if let Some((_, _, raw)) = output.last() {
        let status = if msg == 1995 {
            decode::<pb::ActivityRegularRewardRsp>(raw)?.status
        } else {
            decode::<pb::ActivityUploadWishTxtRsp>(raw)?.status
        };
        if packet != 0 && status == OK {
            sqlx::query("INSERT INTO of_native_econ_cmd_receipts VALUES($1,$2,$3,$4,$5,$6)")
                .bind(uid)
                .bind(session)
                .bind(msg as i32)
                .bind(i64::from(packet))
                .bind(key)
                .bind(raw)
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(output)
}
async fn request(
    tx: &mut Tx<'_>,
    uid: i64,
    msg: u32,
    packet: u32,
    body: &[u8],
    steam: bool,
) -> Result<Frames, sqlx::Error> {
    let rules = rules()?;
    let stamp = now(tx).await?;
    let cfg = staged::policy(tx).await?;
    if msg == 4515 {
        let q: pb::ActivityUploadWishTxtReq = decode(body)?;
        let fail = |status| {
            vec![(
                4516,
                packet,
                pb::ActivityUploadWishTxtRsp {
                    status,
                    ..Default::default()
                }
                .encode_to_vec(),
            )]
        };
        if q.activity_id != WISH {
            return Ok(fail(12));
        }
        let p = rules
            .panels
            .iter()
            .find(|p| p.id == WISH)
            .ok_or_else(|| invalid("wish panel missing"))?;
        let Some(w) = rules.window(p, stamp, &cfg, false, false) else {
            return Ok(fail(310));
        };
        if q.txt.trim().is_empty() || q.txt.len() > 1024 || q.txt.chars().any(|ch| ch < ' ') {
            return Ok(fail(3));
        }
        sqlx::query("INSERT INTO of_native_regular_wish(uid,edition,txt) VALUES($1,$2,$3) ON CONFLICT(uid,edition) DO UPDATE SET txt=excluded.txt").bind(uid).bind(&w.scope).bind(&q.txt).execute(&mut **tx).await?;
        let mut out = frames(&snapshot(tx, uid, stamp, &[w]).await?, 2);
        out.push((
            4516,
            packet,
            pb::ActivityUploadWishTxtRsp {
                status: OK,
                activity_id: WISH,
                txt: q.txt,
            }
            .encode_to_vec(),
        ));
        return Ok(out);
    }
    let q: pb::ActivityRegularRewardReq = decode(body)?;
    let fail = |status| {
        vec![(
            1996,
            packet,
            pb::ActivityRegularRewardRsp {
                status,
                ..Default::default()
            }
            .encode_to_vec(),
        )]
    };
    let Some(p) = rules.panels.iter().find(|r| r.id == q.activity_id) else {
        return Ok(fail(3));
    };
    let Some(w) = rules.window(
        p,
        stamp,
        &cfg,
        steam && !matches!(p.id, WISH | DAILY),
        false,
    ) else {
        return Ok(fail(310));
    };
    let mut views = snapshot(tx, uid, stamp, std::slice::from_ref(&w)).await?;
    let Some(row) = views[0]
        .progress
        .iter()
        .find(|r| r.goal.id == q.param)
        .filter(|r| r.goal.pool == q.pool_type)
    else {
        return Ok(fail(3));
    };
    let mut out = Vec::new();
    let mut rsp = pb::ActivityRegularRewardRsp {
        status: OK,
        param: q.param,
        pool_type: q.pool_type,
        ..Default::default()
    };
    if !row.claimed {
        if row.count < row.goal.target {
            return Ok(fail(if p.id == WISH { 2 } else { 3 }));
        }
        let (kind, key) = receipt(&w, row.goal, &day(stamp));
        match crate::economy::grants::activity_rewards(tx, uid, &row.goal.items).await? {
            Ok((granted, signals)) => {
                rsp.rewards = granted;
                out.extend(signals);
            }
            Err(code) => return Ok(fail(code)),
        }
        sqlx::query("INSERT INTO of_native_regular_claims VALUES($1,$2,$3)")
            .bind(uid)
            .bind(kind)
            .bind(key)
            .execute(&mut **tx)
            .await?;
        let info = &mut views[0].info;
        for item in info
            .daily_achieve
            .iter_mut()
            .chain(info.pool_achieve.iter_mut())
            .chain(info.daily_refresh_achieve.iter_mut())
        {
            if item.achieve_id == q.param {
                item.is_reward = true;
            }
        }
    } else if p.id == WISH {
        rsp.status = 207;
    }
    if p.id != WISH {
        out.extend(frames(&views, if p.id == DAILY { 0 } else { 1 }));
    }
    out.push((1996, packet, rsp.encode_to_vec()));
    Ok(out)
}
