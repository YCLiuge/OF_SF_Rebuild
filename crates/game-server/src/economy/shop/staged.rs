use super::*;
use crate::proto::{
    Achieve, ActivityGiftBuyNotice, ActivityGiftDataNotice, ActivityGiftRewardReq,
    ActivityGiftRewardRsp, PlayerActivityGift,
};

struct Stage {
    goal: u32,
    days: i64,
    rewards: Map<u32, i64>,
}
pub(super) struct Event {
    activity: u32,
    gift: u32,
    shop: u32,
    start: String,
    end: String,
    stages: Vec<Stage>,
    max_days: i64,
}
static EVENTS: OnceLock<Vec<Event>> = OnceLock::new();
fn events() -> &'static [Event] {
    EVENTS.get().map(Vec::as_slice).unwrap_or_default()
}
pub(super) fn by_shop(shop: u32) -> Option<&'static Event> {
    events().iter().find(|v| v.shop == shop)
}
pub(super) fn is_activity(aid: i64) -> bool {
    events().iter().any(|e| i64::from(e.activity) == aid)
}
pub(super) fn load(data: &Path) -> Result<(), sqlx::Error> {
    let table = |name: &str, which: &str| -> Result<Table, sqlx::Error> {
        let v: Value = serde_json::from_slice(&std::fs::read(data.join(format!("{name}.json")))?)
            .map_err(|_| invalid("invalid staged gift resource"))?;
        let rows = v[which]["datas"]
            .as_array()
            .ok_or_else(|| invalid("missing staged gift table"))?;
        Ok(rows.iter().map(|v| (n(v, "i_d", 0), v.clone())).collect())
    };
    let gifts = table("ActivityGift", "activity_gift")?;
    let goals = table("Achieve", "achieve")?;
    let mut out = vec![];
    for a in table("Activity", "activity")?
        .values()
        .filter(|v| n(v, "new_activity_type", 0) == 2)
    {
        let aid = n(a, "i_d", 0);
        let gid = n(a, "activity_i_d", aid);
        let g = gifts
            .get(&gid)
            .ok_or_else(|| invalid("missing activity gift template"))?;
        let mut stages = vec![];
        for s in list(g, "activity_gift_item") {
            let goal = n(s, "achieve_i_d", 0);
            let days = goals
                .get(&goal)
                .map(|r| n(r, "count_param", 0))
                .unwrap_or(0);
            let mut rewards = Map::new();
            for row in list(s, "a_activity_gift_reward_item") {
                *rewards.entry(n(row, "item_i_d", 0)).or_default() +=
                    i64::from(n(row, "item_num", 0));
            }
            if days == 0 || rewards.is_empty() || rewards.contains_key(&0) {
                return Err(invalid("invalid staged benefit"));
            }
            stages.push(Stage {
                goal,
                days: i64::from(days),
                rewards,
            });
        }
        let max_days = stages
            .iter()
            .map(|s| s.days)
            .max()
            .ok_or_else(|| invalid("empty staged gift"))?;
        out.push(Event {
            activity: aid,
            gift: gid,
            shop: n(g, "shop_i_d", 0),
            start: a["opening_time"].as_str().unwrap_or("").into(),
            end: a["closing_time"].as_str().unwrap_or("").into(),
            stages,
            max_days,
        });
    }
    EVENTS
        .set(out)
        .map_err(|_| invalid("duplicate staged gift catalog"))
}
pub(super) async fn policy(tx: &mut Tx<'_>) -> Result<Value, sqlx::Error> {
    let raw: Option<Option<String>> =
        sqlx::query_scalar("SELECT settings FROM of_native_econ_event_policy WHERE single")
            .fetch_optional(&mut **tx)
            .await?;
    raw.flatten()
        .map(|v| serde_json::from_str(&v).map_err(|_| invalid("invalid stored event policy")))
        .transpose()
        .map(|v| v.unwrap_or(Value::Null))
}
pub(super) fn window(e: &Event, now: &str, c: &Value, steam: bool) -> Option<(String, String)> {
    // These six native gifts have no calendar family and do not rotate after their authored dates.
    if c["mode"] == "permanent"
        && (!steam || matches!(e.activity, 3001 | 3003 | 260212110 | 260212111))
    {
        return Some(("2020-01-01 00:00:00".into(), "2099-12-31 23:59:59".into()));
    }
    let entry = list(c, "events")
        .iter()
        .find(|v| n(v, "id", 0) == e.activity);
    if entry.is_some_and(|v| v["enabled"] == false) {
        return None;
    }
    let start = entry
        .and_then(|v| v["opens_at"].as_str())
        .unwrap_or(&e.start);
    let end = entry
        .and_then(|v| v["closes_at"].as_str())
        .unwrap_or(&e.end);
    (start <= now && (end.is_empty() || now <= end)).then(|| (start.to_string(), end.to_string()))
}
pub(super) async fn mode(
    tx: &mut Tx<'_>,
    uid: i64,
    e: &Event,
) -> Result<Option<bool>, sqlx::Error> {
    sqlx::query_scalar("SELECT coalesce((SELECT staged FROM of_native_econ_gift_modes WHERE uid=$1 AND gift=$2),CASE WHEN EXISTS (SELECT FROM of_native_econ_gift_receipts WHERE uid=$1 AND shop=$3) THEN false END)")
        .bind(uid).bind(i64::from(e.gift)).bind(i64::from(e.shop)).fetch_one(&mut **tx).await
}
async fn observe(
    tx: &mut Tx<'_>,
    uid: i64,
    e: &Event,
    start: &str,
    end: &str,
    purchased: Option<bool>,
    out: &mut ActivityGiftDataNotice,
) -> Result<(), sqlx::Error> {
    let (day,now_ms,opens,closes):(i64,i64,i64,i64)=sqlx::query_as("SELECT ((transaction_timestamp() AT TIME ZONE 'Asia/Shanghai' - interval '4 hours')::date - date '0001-01-01'+1)::bigint,floor(extract(epoch FROM transaction_timestamp())*1000)::bigint,coalesce(extract(epoch FROM nullif($1,'')::timestamp AT TIME ZONE 'Asia/Shanghai')::bigint*1000,0),coalesce(extract(epoch FROM nullif($2,'')::timestamp AT TIME ZONE 'Asia/Shanghai')::bigint*1000,0)").bind(start).bind(end).fetch_one(&mut **tx).await?;
    let aid = i64::from(e.activity);
    let count:Option<i64>=sqlx::query_scalar("INSERT INTO of_native_econ_event_days(uid,activity,last_day,days,first_ms) VALUES($1,$2,$3,1,$4) ON CONFLICT(uid,activity) DO UPDATE SET last_day=EXCLUDED.last_day,days=least(of_native_econ_event_days.days+1,$5) WHERE of_native_econ_event_days.last_day<EXCLUDED.last_day RETURNING days")
        .bind(uid).bind(aid).bind(day).bind(now_ms).bind(e.max_days).fetch_optional(&mut **tx).await?;
    let days = match count {
        Some(value) => value,
        None => {
            sqlx::query_scalar(
                "SELECT days FROM of_native_econ_event_days WHERE uid=$1 AND activity=$2",
            )
            .bind(uid)
            .bind(aid)
            .fetch_one(&mut **tx)
            .await?
        }
    };
    let claimed: Vec<i64> = sqlx::query_scalar(
        "SELECT goal FROM of_native_econ_staged_claims WHERE uid=$1 AND activity=$2 ORDER BY goal",
    )
    .bind(uid)
    .bind(aid)
    .fetch_all(&mut **tx)
    .await?;
    append(out, e, opens, closes, purchased, days, &claimed);
    Ok(())
}
fn append(
    out: &mut ActivityGiftDataNotice,
    e: &Event,
    opens: i64,
    closes: i64,
    purchased: Option<bool>,
    days: i64,
    claimed: &[i64],
) {
    let mut info = PlayerActivityGift {
        activity_id: e.activity,
        open_time: opens,
        close_time: closes,
        has_buy: purchased.is_some(),
        ..Default::default()
    };
    for s in &e.stages {
        out.quest_info_lst.push(Achieve {
            achieve_id: s.goal,
            count: days.min(s.days) as u64,
        });
        if purchased == Some(false) || claimed.binary_search(&i64::from(s.goal)).is_ok() {
            info.rewarded_id_lst.push(s.goal)
        }
    }
    out.info.push(info);
}
pub(super) async fn available(
    tx: &mut Tx<'_>,
    now: &str,
    e: &Event,
) -> Result<Option<(String, String)>, sqlx::Error> {
    Ok(window(e, now, &policy(tx).await?, false))
}
pub(super) async fn begin_purchase(
    tx: &mut Tx<'_>,
    uid: i64,
    e: &Event,
    now: &str,
) -> Result<Result<(String, String), i32>, sqlx::Error> {
    if mode(tx, uid, e).await?.is_some() {
        return Ok(Err(1507));
    }
    Ok(available(tx, now, e).await?.ok_or(310))
}
pub(super) async fn purchased(
    tx: &mut Tx<'_>,
    uid: i64,
    e: &Event,
    dates: &(String, String),
) -> Result<Frames, sqlx::Error> {
    sqlx::query("INSERT INTO of_native_econ_gift_modes VALUES($1,$2,true)")
        .bind(uid)
        .bind(i64::from(e.gift))
        .execute(&mut **tx)
        .await?;
    let mut data = ActivityGiftDataNotice {
        status: OK,
        ..Default::default()
    };
    observe(tx, uid, e, &dates.0, &dates.1, Some(true), &mut data).await?;
    Ok(vec![
        (
            2140,
            0,
            ActivityGiftBuyNotice {
                status: OK,
                activity_gift_id: e.gift,
            }
            .encode_to_vec(),
        ),
        (2124, 0, data.encode_to_vec()),
    ])
}
#[cfg(test)]
pub(in crate::economy) async fn staged_login(
    pool: &PgPool,
    uid: i64,
    epoch: i64,
    resource: &str,
    client: &str,
) -> Result<Frames, sqlx::Error> {
    let steam = crate::economy::banners::Edition::source(resource, client).steam();
    let mut tx = pool.begin().await?;
    operation_session(&mut tx, uid, epoch).await?;
    let now:String=sqlx::query_scalar("SELECT to_char(transaction_timestamp() AT TIME ZONE 'Asia/Shanghai','YYYY-MM-DD HH24:MI:SS')").fetch_one(&mut *tx).await?;
    let cfg = policy(&mut tx).await?;
    let frames = login(&mut tx, uid, &now, &cfg, steam).await?;
    tx.commit().await?;
    Ok(frames)
}
pub(super) async fn login(
    tx: &mut Tx<'_>,
    uid: i64,
    now: &str,
    cfg: &Value,
    steam: bool,
) -> Result<Frames, sqlx::Error> {
    let mut out = ActivityGiftDataNotice {
        status: OK,
        ..Default::default()
    };
    let open: Vec<_> = events()
        .iter()
        .filter_map(|e| window(e, now, cfg, steam).map(|dates| (e, dates)))
        .collect();
    if open.is_empty() {
        return Ok(vec![]);
    }
    let clock = super::calendar::parse(now).ok_or_else(|| invalid("invalid staged gift clock"))?;
    let today = 719163 + (clock - 4 * 3600).div_euclid(86400);
    let views:Vec<(i64,Option<bool>,Vec<i64>)>=sqlx::query_as(
        "WITH entries AS MATERIALIZED(
           SELECT * FROM unnest($2::bigint[],$3::bigint[],$4::bigint[],$5::bigint[]) WITH ORDINALITY e(activity,gift,shop,cap,ord)
         ), observed AS MATERIALIZED(
           SELECT e.*,d.last_day,CASE WHEN d.last_day IS NULL THEN 1 WHEN d.last_day<$6 THEN least(d.days+1,e.cap) ELSE d.days END AS days
           FROM entries e LEFT JOIN of_native_econ_event_days d ON d.uid=$1 AND d.activity=e.activity
         ), advance AS (
           INSERT INTO of_native_econ_event_days(uid,activity,last_day,days,first_ms)
           SELECT $1,activity,$6,days,floor(extract(epoch FROM transaction_timestamp())*1000)::bigint FROM observed WHERE last_day IS NULL OR last_day<$6
           ON CONFLICT(uid,activity) DO UPDATE SET last_day=EXCLUDED.last_day,days=EXCLUDED.days
         )
         SELECT e.days,coalesce(m.staged,CASE WHEN EXISTS(SELECT FROM of_native_econ_gift_receipts WHERE uid=$1 AND shop=e.shop) THEN false END),
           ARRAY(SELECT goal FROM of_native_econ_staged_claims WHERE uid=$1 AND activity=e.activity ORDER BY goal)
         FROM observed e LEFT JOIN of_native_econ_gift_modes m ON m.uid=$1 AND m.gift=e.gift ORDER BY e.ord")
        .bind(uid).bind(open.iter().map(|(e,_)|i64::from(e.activity)).collect::<Vec<_>>())
        .bind(open.iter().map(|(e,_)|i64::from(e.gift)).collect::<Vec<_>>())
        .bind(open.iter().map(|(e,_)|i64::from(e.shop)).collect::<Vec<_>>())
        .bind(open.iter().map(|(e,_)|e.max_days).collect::<Vec<_>>()).bind(today).fetch_all(&mut **tx).await?;
    let ms = |s: &str| super::calendar::parse(s).map_or(0, |t| (t - 8 * 3600) * 1000);
    for ((e, (start, end)), (days, purchased, claimed)) in open.into_iter().zip(views) {
        append(&mut out, e, ms(&start), ms(&end), purchased, days, &claimed)
    }
    Ok(if out.info.is_empty() {
        vec![]
    } else {
        vec![(2124, 0, out.encode_to_vec())]
    })
}
pub(super) async fn claim(
    tx: &mut Tx<'_>,
    uid: i64,
    now: &str,
    packet: u32,
    body: &[u8],
) -> Result<Frames, sqlx::Error> {
    let q: ActivityGiftRewardReq = decode(body)?;
    let fail = |status| {
        vec![(
            2122,
            packet,
            ActivityGiftRewardRsp {
                status,
                ..Default::default()
            }
            .encode_to_vec(),
        )]
    };
    let Some(e) = events().iter().find(|e| e.activity == q.activity_id) else {
        return Ok(fail(12));
    };
    let Some((a, z)) = available(tx, now, e).await? else {
        return Ok(fail(310));
    };
    let Some(s) = e.stages.iter().find(|v| v.goal == q.achieve_id) else {
        return Ok(fail(3));
    };
    match mode(tx, uid, e).await? {
        None => return Ok(fail(2)),
        Some(false) => return Ok(fail(1506)),
        Some(true) => {}
    }
    let mut data = ActivityGiftDataNotice {
        status: OK,
        ..Default::default()
    };
    observe(tx, uid, e, &a, &z, Some(true), &mut data).await?;
    if data.info[0].rewarded_id_lst.contains(&s.goal) {
        return Ok(fail(1506));
    }
    if !data
        .quest_info_lst
        .iter()
        .any(|v| v.achieve_id == s.goal && v.count >= s.days as u64)
    {
        return Ok(fail(2));
    }
    let mut trade = Trade::load(
        tx,
        uid,
        &s.rewards.keys().copied().map(i64::from).collect::<Vec<_>>(),
    )
    .await?;
    let mut rsp = ActivityGiftRewardRsp {
        status: OK,
        ..Default::default()
    };
    for (&id, &qty) in &s.rewards {
        match trade.grant_many(id, qty, None) {
            Ok(v) => rsp.rewards.extend(v),
            Err(_) => return Ok(fail(12)),
        }
    }
    sqlx::query("INSERT INTO of_native_econ_staged_claims VALUES($1,$2,$3)")
        .bind(uid)
        .bind(i64::from(e.activity))
        .bind(i64::from(s.goal))
        .execute(&mut **tx)
        .await?;
    data.info[0].rewarded_id_lst.push(s.goal);
    data.info[0].rewarded_id_lst.sort_unstable();
    let mut frames = vec![];
    let pack = trade.save(tx, uid).await?;
    if !pack.items.is_empty() {
        frames.push((1400, 0, pack.encode_to_vec()))
    }
    frames.extend([
        (2124, 0, data.encode_to_vec()),
        (2122, packet, rsp.encode_to_vec()),
    ]);
    Ok(frames)
}
