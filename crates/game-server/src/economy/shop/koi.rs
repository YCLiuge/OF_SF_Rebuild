use super::*;
use crate::proto::{
    ActivityKoiNotice, ActivityKoiUseItemReq, ActivityKoiUseItemRsp, PackNotice,
    PlayerActivityBase, PlayerActivityKoiData,
};
use rand::{rngs::OsRng, Rng};
const EVENT: u32 = 260326180;
use std::sync::atomic::{AtomicBool, Ordering};
static MAY_NEED_SYNC: AtomicBool = AtomicBool::new(true);
pub fn event_policy_changed() {
    super::signs::changed();
    MAY_NEED_SYNC.store(true, Ordering::Release);
}
pub(crate) async fn prepare(db: &PgPool) -> Result<(), sqlx::Error> {
    let end = spec()?.row["closing_time"]
        .as_str()
        .ok_or_else(|| invalid("missing Koi end"))?;
    let needed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_econ_koi WHERE NOT settled) OR EXISTS(SELECT FROM of_native_econ_event_policy WHERE settings IS NOT NULL) OR transaction_timestamp()<=$1::timestamp AT TIME ZONE 'Asia/Shanghai'").bind(end).fetch_one(db).await?;
    MAY_NEED_SYNC.store(needed, Ordering::Release);
    Ok(())
}
#[cfg(test)]
pub(in crate::economy) async fn koi_sync(
    db: &PgPool,
    uid: i64,
    epoch: i64,
) -> Result<Frames, sqlx::Error> {
    if !MAY_NEED_SYNC.load(Ordering::Acquire) {
        return Ok(vec![]);
    }
    let mut tx = db.begin().await?;
    operation_session(&mut tx, uid, epoch).await?;
    let (now,stamp):(String,i64)=sqlx::query_as("SELECT to_char(transaction_timestamp() AT TIME ZONE 'Asia/Shanghai','YYYY-MM-DD HH24:MI:SS'),floor(extract(epoch FROM transaction_timestamp()))::bigint").fetch_one(&mut *tx).await?;
    let config = super::staged::policy(&mut tx).await?;
    let frames = login(&mut tx, uid, &now, stamp, &config, false).await?;
    tx.commit().await?;
    Ok(frames)
}
pub(super) async fn login(
    tx: &mut Tx<'_>,
    uid: i64,
    now: &str,
    stamp: i64,
    settings: &Value,
    steam: bool,
) -> Result<Frames, sqlx::Error> {
    if !MAY_NEED_SYNC.load(Ordering::Acquire) {
        return Ok(vec![]);
    }
    let mut frames = vec![];
    if let Some(w) = configured(now, settings, steam)? {
        remember(tx, uid, &w).await?;
        frames.push(snapshot(tx, uid, &w).await?);
    } else {
        let due:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_econ_koi WHERE uid=$1 AND event=$2 AND NOT settled AND expires<$3)").bind(uid).bind(i64::from(EVENT)).bind(stamp).fetch_one(&mut **tx).await?;
        if due {
            let t = ticket()?;
            let mut bag = Trade::load(tx, uid, &[i64::from(t), 102]).await?;
            let qty = bag.balance(t);
            if qty > 0 {
                if bag.change(t, -qty).is_err() || bag.change(102, 10 * qty).is_err() {
                    return Ok(vec![]);
                }
                frames.push((1400, 0, bag.save(tx, uid).await?.encode_to_vec()));
            }
            sqlx::query("UPDATE of_native_econ_koi SET settled=true WHERE uid=$1 AND event=$2")
                .bind(uid)
                .bind(i64::from(EVENT))
                .execute(&mut **tx)
                .await?;
        }
    }
    Ok(frames)
}
pub(super) struct Rule {
    row: Value,
    spec: Value,
    offset: i64,
}
static RULE: OnceLock<Rule> = OnceLock::new();
pub(super) fn load(data: &Path) -> Result<(), sqlx::Error> {
    let row = |name: &str, key: &str| -> Result<Value, sqlx::Error> {
        let file: Value =
            serde_json::from_slice(&std::fs::read(data.join(format!("{name}.json")))?)
                .map_err(|_| invalid("invalid Koi event file"))?;
        list(&file[key], "datas")
            .iter()
            .find(|r| n(r, "i_d", 0) == EVENT)
            .cloned()
            .ok_or_else(|| invalid("missing Koi resource"))
    };
    // Original settlement closes exactly one day before the authored event end.
    let r = row("Activity", "activity")?;
    let spec = row("ActivityJinli", "jinli")?;
    if spec["settle_time"] != "2026-04-10 23:59:59" || r["opening_time"] != "2026-03-26 05:00:00" {
        return Err(invalid(
            "Koi resource calendar differs from the captured revision",
        ));
    }
    RULE.set(Rule {
        row: r,
        spec,
        offset: 15 * 86400 + 18 * 3600 + 59 * 60 + 59,
    })
    .map_err(|_| invalid("duplicate Koi catalog"))
}
struct Window {
    open: i64,
    close: i64,
    exchange: bool,
}
fn spec() -> Result<&'static Rule, sqlx::Error> {
    RULE.get().ok_or_else(|| invalid("Koi catalog not loaded"))
}
async fn window(tx: &mut Tx<'_>, now: &str) -> Result<Option<Window>, sqlx::Error> {
    configured(now, &super::staged::policy(tx).await?, false)
}
fn configured(now: &str, settings: &Value, steam: bool) -> Result<Option<Window>, sqlx::Error> {
    let cfg = spec()?;
    let mut opens = cfg.row["opening_time"].as_str().unwrap_or("");
    let mut closes = cfg.row["closing_time"].as_str().unwrap_or("");
    let mut enabled = true;
    let forever = settings["mode"] == "permanent" && !steam;
    if forever {
        opens = "2020-01-01 00:00:00";
        closes = "2099-12-31 23:59:59";
    } else {
        if let Some(r) = list(&settings, "events")
            .iter()
            .find(|r| n(r, "id", 0) == EVENT)
        {
            enabled = r["enabled"].as_bool().unwrap_or(false);
            opens = r["opens_at"].as_str().unwrap_or(opens);
            closes = r["closes_at"].as_str().unwrap_or(closes);
        }
        let p = &settings["plaza"];
        if let (Some(a), Some(z)) = (p["opens_at"].as_str(), p["closes_at"].as_str()) {
            if a <= now
                && now <= z
                && list(p, "activities")
                    .iter()
                    .any(|it| it.as_u64() == Some(u64::from(EVENT)))
            {
                enabled = true;
                opens = a;
                closes = z;
            }
        }
    }
    if !enabled || now < opens || now > closes {
        return Ok(None);
    }
    let timestamp = |s: &str| {
        super::calendar::parse(s)
            .map(|v| v - 28800)
            .ok_or_else(|| invalid("invalid Koi schedule"))
    };
    let (start, end, current) = (timestamp(opens)?, timestamp(closes)?, timestamp(now)?);
    Ok(Some(Window {
        open: start,
        close: end,
        exchange: forever || current <= end.min(start + cfg.offset),
    }))
}
async fn remember(tx: &mut Tx<'_>, uid: i64, w: &Window) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO of_native_econ_koi VALUES($1,$2,0,0,$3,false) ON CONFLICT(uid,event) DO UPDATE SET expires=EXCLUDED.expires,settled=false WHERE of_native_econ_koi.expires<>EXCLUDED.expires").bind(uid).bind(i64::from(EVENT)).bind(w.close).execute(&mut **tx).await?;
    Ok(())
}
async fn snapshot(
    tx: &mut Tx<'_>,
    uid: i64,
    w: &Window,
) -> Result<(u32, u32, Vec<u8>), sqlx::Error> {
    let s = &spec()?.spec;
    let (paid, issued,codes): (i64, i64,Vec<String>) =
        sqlx::query_as("SELECT cents,issued,ARRAY(SELECT code FROM of_native_econ_koi_codes WHERE uid=$1 AND event=$2 ORDER BY seq) FROM of_native_econ_koi WHERE uid=$1 AND event=$2")
            .bind(uid)
            .bind(i64::from(EVENT))
            .fetch_one(&mut **tx)
            .await?;
    let base = PlayerActivityBase {
        activity_id: EVENT,
        activity_type: 13,
        open_time: w.open * 1000,
        close_time: w.close * 1000,
    };
    let entry = PlayerActivityKoiData {
        base: Some(base),
        codes,
        total_payment_num: (paid / 100) as u32,
        next_reward_payment_num: if (issued as u32) < n(s, "params4", 0) {
            ((issued as u32) / n(s, "params3", 1) + 1) * n(s, "params1", 0)
        } else {
            0
        },
    };
    Ok((
        4518,
        0,
        ActivityKoiNotice {
            status: OK,
            info: vec![entry],
        }
        .encode_to_vec(),
    ))
}
pub(super) async fn payment(
    tx: &mut Tx<'_>,
    uid: i64,
    now: &str,
    g: &Value,
    trade: &mut Trade,
    amounts: &mut Vec<ItemDetail>,
) -> Result<Frames, sqlx::Error> {
    let cents: i64 = list(g, "shop_currency_item")
        .iter()
        .filter(|r| n(r, "currency_i_d", 0) == 0)
        .map(|r| i64::from(n(r, "price", 0)))
        .sum();
    if cents == 0 {
        return Ok(vec![]);
    }
    let Some(w) = window(tx, now).await?.filter(|w| w.exchange) else {
        return Ok(vec![]);
    };
    remember(tx, uid, &w).await?;
    let s = &spec()?.spec;
    let (paid, issued): (i64, i64) =
        sqlx::query_as("SELECT cents,issued FROM of_native_econ_koi WHERE uid=$1 AND event=$2")
            .bind(uid)
            .bind(i64::from(EVENT))
            .fetch_one(&mut **tx)
            .await?;
    let paid = (paid + cents).min(i64::from(u32::MAX) * 100);
    let entitled = (paid / (i64::from(n(s, "params1", 1)) * 100) * i64::from(n(s, "params3", 1)))
        .min(i64::from(n(s, "params4", 0)));
    if entitled > issued {
        amounts.extend(
            trade
                .grant_many(n(s, "params2", 0), entitled - issued, None)
                .map_err(|_| invalid("Koi reward cannot be credited"))?,
        );
    }
    sqlx::query("UPDATE of_native_econ_koi SET cents=$3,issued=$4 WHERE uid=$1 AND event=$2")
        .bind(uid)
        .bind(i64::from(EVENT))
        .bind(paid)
        .bind(entitled)
        .execute(&mut **tx)
        .await?;
    Ok(vec![snapshot(tx, uid, &w).await?])
}
pub(super) fn ticket() -> Result<u32, sqlx::Error> {
    Ok(n(&spec()?.spec, "params2", 0))
}
pub(super) async fn use_tickets(
    tx: &mut Tx<'_>,
    uid: i64,
    now: &str,
    raw: &[u8],
    pid: u32,
) -> Result<Frames, sqlx::Error> {
    let q: ActivityKoiUseItemReq = decode(raw)?;
    let fail = |status| {
        vec![(
            4520,
            pid,
            ActivityKoiUseItemRsp {
                status,
                ..Default::default()
            }
            .encode_to_vec(),
        )]
    };
    let cap = n(&spec()?.spec, "params4", 0);
    if q.activity_id != EVENT {
        return Ok(fail(12));
    }
    if q.num == 0 || q.num > cap {
        return Ok(fail(3));
    }
    let Some(w) = window(tx, now).await?.filter(|w| w.exchange) else {
        return Ok(fail(310));
    };
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM of_native_econ_koi_codes WHERE uid=$1 AND event=$2",
    )
    .bind(uid)
    .bind(i64::from(EVENT))
    .fetch_one(&mut **tx)
    .await?;
    if count + i64::from(q.num) > i64::from(cap) {
        return Ok(fail(3));
    }
    let ticket = ticket()?;
    let mut bag = Trade::load(tx, uid, &[i64::from(ticket)]).await?;
    if let Err(code) = bag.change(ticket, -i64::from(q.num)) {
        return Ok(fail(code));
    }
    remember(tx, uid, &w).await?;
    let mut codes = vec![];
    for seq in count + 1..=count + i64::from(q.num) {
        let mut issued = false;
        for _ in 0..128 {
            let code = format!("{:08}", OsRng.gen_range(0..100000000));
            if sqlx::query("INSERT INTO of_native_econ_koi_codes VALUES($1,$2,$3,$4) ON CONFLICT(event,code) DO NOTHING").bind(uid).bind(i64::from(EVENT)).bind(seq).bind(&code).execute(&mut **tx).await?.rows_affected()==1{codes.push(code);issued=true;break;}
        }
        if !issued {
            return Err(invalid("could not issue unique Koi code"));
        }
    }
    let pack: PackNotice = bag.save(tx, uid).await?;
    let rsp = ActivityKoiUseItemRsp {
        status: OK,
        activity_id: EVENT,
        num: q.num,
        codes,
    };
    Ok(vec![
        (1400, 0, pack.encode_to_vec()),
        snapshot(tx, uid, &w).await?,
        (4520, pid, rsp.encode_to_vec()),
    ])
}
