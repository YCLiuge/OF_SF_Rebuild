use super::*;
mod http_catalog;
pub(crate) use http_catalog::{catalogue, http_delivery};
use crate::economy::{grants, Letter, CLAIM};
use crate::proto::{
    BaseItem, CreatePayOrderReq, CreatePayOrderRsp, MailBriefData, MonthCardNotice,
    MonthCardRewardReq, MonthCardRewardRsp, OperateMailsRsp, PackNotice, PaySendGoodsNotice,
    ReceiveMailNotice, UseRedemptionCodeReq, UseRedemptionCodeRsp,
};
use base64::{engine::general_purpose::STANDARD, Engine};
const SENDER: &str = "区服免费商店";
const HELP:&str="区服免费商店：打开设置中的兑换码，输入 OFMONTH（月卡）、OFGEMS（菱石）、OFSALE（打折优惠）或 OFPASS（当期通行证）。打开游戏邮箱，选中商品后点「领取」。「一键领取」会领取邮箱内全部可领附件。";
struct Gifts {
    labels: Value,
    max_days: i64,
    daily: (u32, i64),
}
static GIFTS: OnceLock<Gifts> = OnceLock::new();
fn cfg() -> Result<&'static Gifts, sqlx::Error> {
    GIFTS
        .get()
        .ok_or_else(|| invalid("gift catalog not loaded"))
}
pub(super) fn load(root: &Path) -> Result<(), sqlx::Error> {
    let dir = root.join("data");
    super::staged::load(&dir)?;
    super::season::load(&dir)?;
    super::koi::load(&dir)?;
    let read = |name: &str| -> Result<Value, sqlx::Error> {
        serde_json::from_slice(&std::fs::read(dir.join(name))?)
            .map_err(|_| invalid("invalid gift resource"))
    };
    let global = read("GlobalConfig.json")?;
    let param = |which: &str| {
        list(&global["config"], "datas")
            .iter()
            .find(|r| r["key"] == which)
            .and_then(|r| r["values"][0].as_str())
            .ok_or_else(|| invalid("missing month card configuration"))
    };
    let parse = |v: &str| {
        v.parse::<i64>()
            .map_err(|_| invalid("bad month configuration"))
    };
    let (item, num) = param("MoonCard_Rveryday_Currency")?
        .split_once(':')
        .ok_or_else(|| invalid("bad daily reward"))?;
    GIFTS
        .set(Gifts {
            labels: read("PrivateGiftLabels.json")?,
            max_days: parse(param("MoonCard_MaxRemainingDay")?)?,
            daily: (parse(item)? as u32, parse(num)?),
        })
        .map_err(|_| invalid("duplicate gift catalog"))
}
pub async fn import_offer_policy(tx: &mut Tx<'_>, header: &Value) -> Result<(), sqlx::Error> {
    super::sandbag::import_totals(tx, header).await?;
    super::koi::event_policy_changed();
    let policy = match &header["event_policy"] {
        Value::Null => None,
        Value::String(s) => {
            let v: Value =
                serde_json::from_str(s).map_err(|_| invalid("invalid imported event policy"))?;
            if !v.is_object() {
                return Err(invalid("invalid event setting"));
            }
            Some(v.to_string())
        }
        v if v.is_object() => Some(v.to_string()),
        _ => return Err(invalid("invalid imported event policy")),
    };
    let specified = header["reserved_offer_codes"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut codes = Set::new();
    for entry in specified {
        let code = entry
            .as_str()
            .filter(|s| matches!(*s, "OFGEMS" | "OFMONTH" | "OFSALE" | "OFPASS"))
            .ok_or_else(|| invalid("invalid reserved offer name"))?;
        codes.insert(code.to_owned());
    }
    let prior: Option<Option<String>> =
        sqlx::query_scalar("SELECT settings FROM of_native_econ_event_policy WHERE single")
            .fetch_optional(&mut **tx)
            .await?;
    if let Some(previous) = prior {
        let stored: Vec<String> =
            sqlx::query_scalar("SELECT code FROM of_native_econ_reserved_codes")
                .fetch_all(&mut **tx)
                .await?;
        if previous != policy || stored.into_iter().collect::<Set<_>>() != codes {
            return Err(invalid(
                "different realm event or offer settings already imported",
            ));
        }
        return Ok(());
    }
    sqlx::query("INSERT INTO of_native_econ_event_policy VALUES(true,$1)")
        .bind(policy)
        .execute(&mut **tx)
        .await?;
    sqlx::query("INSERT INTO of_native_econ_reserved_codes SELECT unnest($1::text[])")
        .bind(codes.into_iter().collect::<Vec<_>>())
        .execute(&mut **tx)
        .await?;
    Ok(())
}
pub(crate) async fn import(tx: &mut Tx<'_>, uid: i64, seed: &Value) -> Result<(), sqlx::Error> {
    super::wheels::import(tx, uid, seed).await?;
    super::sandbag::import(tx, uid, seed).await?;
    super::referrals::import(tx, uid, seed).await?;
    super::regular::import(tx, uid, seed).await?;
    super::signs::import(tx, uid, seed).await?;
    let entries = |k: &str| -> Result<&[Value], sqlx::Error> {
        match seed.get(k) {
            None => Ok(&[]),
            Some(v) => v
                .as_array()
                .map(Vec::as_slice)
                .ok_or_else(|| invalid("invalid historical offer table")),
        }
    };
    let int = |v: &Value| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            .filter(|v| *v >= 0)
            .ok_or_else(|| invalid("invalid historical entitlement count"))
    };
    for row in entries("offer_links")? {
        let key = row[0]
            .as_str()
            .ok_or_else(|| invalid("invalid native offer key"))?;
        let id = int(&row[1])?;
        if id == 0
            || key
                .split('/')
                .take(2)
                .filter_map(|v| v.parse::<u32>().ok())
                .count()
                != 2
        {
            return Err(invalid("invalid linked offer"));
        }
        sqlx::query("INSERT INTO of_native_econ_offers VALUES($1,$2,$3)")
            .bind(uid)
            .bind(key)
            .bind(id)
            .execute(&mut **tx)
            .await?;
    }
    let high = if seed["mail_high"].is_null() {
        0
    } else {
        int(&seed["mail_high"])?
    };
    for r in entries("gift_modes")? {
        let flag = match &r[1] {
            Value::Bool(value) => *value,
            v => match int(v)? {
                0 => false,
                1 => true,
                _ => return Err(invalid("invalid historical staged gift flag")),
            },
        };
        sqlx::query("INSERT INTO of_native_econ_gift_modes VALUES($1,$2,$3)")
            .bind(uid)
            .bind(int(&r[0])?)
            .bind(flag)
            .execute(&mut **tx)
            .await?;
    }
    if seed["free_store_help"] == true {
        sqlx::query("INSERT INTO of_native_econ_delivery VALUES($1,'free_store_help') ON CONFLICT DO NOTHING").bind(uid).execute(&mut **tx).await?;
    }
    for r in entries("pass_kv")? {
        let Some(series) = r[0].as_str().filter(|s| {
            matches!(
                *s,
                "pass_card"
                    | "private_pass"
                    | "pass_xp"
                    | "pass_week_xp"
                    | "pass_period_count"
                    | "pass_goal_base"
            )
        }) else {
            return Err(invalid("invalid historical pass namespace"));
        };
        sqlx::query("INSERT INTO of_native_econ_pass_data VALUES($1,$2,$3,$4)")
            .bind(uid)
            .bind(series)
            .bind(r[1].as_str().ok_or_else(|| invalid("invalid pass key"))?)
            .bind(int(&r[2])?)
            .execute(&mut **tx)
            .await?;
    }
    for r in entries("pass_claims")? {
        let Some(series) = r[0]
            .as_str()
            .filter(|s| matches!(*s, "pass_level" | "pass_goal"))
        else {
            return Err(invalid("invalid historical pass claims namespace"));
        };
        sqlx::query("INSERT INTO of_native_econ_pass_claims VALUES($1,$2,$3)")
            .bind(uid)
            .bind(series)
            .bind(
                r[1].as_str()
                    .ok_or_else(|| invalid("invalid pass claim key"))?,
            )
            .execute(&mut **tx)
            .await?;
    }
    let mut achievements = Vec::new();
    let mut counts = Vec::new();
    for r in entries("achievement_counts")? {
        achievements.push(int(&r[0])?);
        counts.push(int(&r[1])?);
    }
    sqlx::query("INSERT INTO of_native_econ_achievements SELECT $1,* FROM unnest($2::bigint[],$3::bigint[]) ON CONFLICT(uid,achievement) DO UPDATE SET count=greatest(of_native_econ_achievements.count,EXCLUDED.count)").bind(uid).bind(achievements).bind(counts).execute(&mut **tx).await?;
    for r in entries("login_days")? {
        let Ok(aid) = int(&r[0]) else { continue };
        if !super::staged::is_activity(aid) {
            continue;
        }
        sqlx::query("INSERT INTO of_native_econ_event_days VALUES($1,$2,$3,$4,$5)")
            .bind(uid)
            .bind(aid)
            .bind(int(&r[1])?)
            .bind(int(&r[2])?)
            .bind(int(&r[3])?)
            .execute(&mut **tx)
            .await?;
    }
    for r in entries("activity_gift_claims")? {
        let (a, g) = r
            .as_str()
            .and_then(|v| v.split_once(':'))
            .ok_or_else(|| invalid("invalid historical staged gift claim"))?;
        let id = |v: &str| {
            v.parse::<u32>()
                .map(i64::from)
                .map_err(|_| invalid("invalid historical staged gift ID"))
        };
        sqlx::query("INSERT INTO of_native_econ_staged_claims VALUES($1,$2,$3)")
            .bind(uid)
            .bind(id(a)?)
            .bind(id(g)?)
            .execute(&mut **tx)
            .await?;
    }
    sqlx::query("INSERT INTO of_native_econ_mail_sequence VALUES($1,$2)")
        .bind(uid)
        .bind(high)
        .execute(&mut **tx)
        .await?;
    if !seed["month_card"].is_null() {
        let m = &seed["month_card"];
        let optional_count = |v: &Value| if v.is_null() { Ok(0) } else { int(v) };
        if m.as_array().is_none_or(|row| row.len() != 2) {
            return Err(invalid("invalid historical monthly subscription"));
        }
        sqlx::query("INSERT INTO of_native_econ_month VALUES($1,$2,$3)")
            .bind(uid)
            .bind(optional_count(&m[0])?)
            .bind(optional_count(&m[1])?)
            .execute(&mut **tx)
            .await?;
    }
    for v in entries("month_days")? {
        sqlx::query("INSERT INTO of_native_econ_month_days VALUES($1,$2::date)")
            .bind(uid)
            .bind(
                v.as_str()
                    .ok_or_else(|| invalid("invalid subscription reward day"))?,
            )
            .execute(&mut **tx)
            .await?;
    }
    for r in entries("gift_claims")? {
        let raw = STANDARD
            .decode(
                r[3].as_str()
                    .ok_or_else(|| invalid("missing gift receipt"))?,
            )
            .map_err(|_| invalid("invalid gift receipt bytes"))?;
        let msg: PaySendGoodsNotice = decode(&raw)?;
        let board = int(&r[1])?;
        if i64::from(msg.shop_id) != board || msg.status != OK {
            return Err(invalid("gift receipt key mismatch"));
        }
        sqlx::query("INSERT INTO of_native_econ_gift_receipts VALUES($1,$2,$3,$4,$5)")
            .bind(uid)
            .bind(
                r[0].as_str()
                    .ok_or_else(|| invalid("missing gift request"))?,
            )
            .bind(board)
            .bind(int(&r[2])?)
            .bind(raw)
            .execute(&mut **tx)
            .await?;
    }
    for r in entries("koi_accounts")? {
        let settled = match &r[4] {
            Value::Bool(v) => *v,
            _ => match int(&r[4])? {
                0 => false,
                1 => true,
                _ => return Err(invalid("invalid event settlement flag")),
            },
        };
        sqlx::query("INSERT INTO of_native_econ_koi VALUES($1,$2,$3,$4,$5,$6)")
            .bind(uid)
            .bind(int(&r[0])?)
            .bind(int(&r[1])?)
            .bind(int(&r[2])?)
            .bind(int(&r[3])?)
            .bind(settled)
            .execute(&mut **tx)
            .await?;
    }
    for r in entries("koi_codes")? {
        sqlx::query("INSERT INTO of_native_econ_koi_codes VALUES($1,$2,$3,$4)")
            .bind(uid)
            .bind(int(&r[0])?)
            .bind(int(&r[1])?)
            .bind(r[2].as_str().ok_or_else(|| invalid("invalid Koi code"))?)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}
pub(crate) async fn letter(
    tx: &mut Tx<'_>,
    uid: i64,
    sender: &str,
    title: String,
    text: &str,
    items: Vec<BaseItem>,
    external: bool,
) -> Result<MailBriefData, sqlx::Error> {
    let (mid,now):(i64,i64)=sqlx::query_as("INSERT INTO of_native_econ_mail_sequence(uid,high) SELECT $1,1+greatest(coalesce((SELECT max(mail_id) FROM of_native_econ_mail WHERE uid=$1),0),coalesce((SELECT high FROM of_native_econ_mail_sequence WHERE uid=$1),0)) ON CONFLICT(uid) DO UPDATE SET high=EXCLUDED.high RETURNING high,floor(extract(epoch FROM transaction_timestamp()))::bigint").bind(uid).fetch_one(&mut **tx).await?;
    let m = MailBriefData {
        mail_id: u32::try_from(mid).map_err(|_| invalid("mail identifier exhausted"))?,
        sender: sender.into(),
        send_time: now,
        title,
        content: text.into(),
        content_type: 1,
        items,
        ..Default::default()
    };
    sqlx::query("INSERT INTO of_native_econ_mail VALUES($1,$2,$3,$4)")
        .bind(uid)
        .bind(mid)
        .bind(m.encode_to_vec())
        .bind(external)
        .execute(&mut **tx)
        .await?;
    Ok(m)
}
fn received(m: MailBriefData) -> (u32, u32, Vec<u8>) {
    (
        1128,
        0,
        ReceiveMailNotice {
            status: OK,
            mail: Some(m),
            ..Default::default()
        }
        .encode_to_vec(),
    )
}
pub(super) async fn help(tx: &mut Tx<'_>, uid: i64) -> Result<Frames, sqlx::Error> {
    let done = sqlx::query(
        "INSERT INTO of_native_econ_delivery VALUES($1,'free_store_help') ON CONFLICT DO NOTHING",
    )
    .bind(uid)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if done == 0 {
        return Ok(vec![]);
    }
    Ok(vec![received(
        letter(
            tx,
            uid,
            SENDER,
            "免费商店领取指南".into(),
            HELP,
            vec![],
            false,
        )
        .await?,
    )])
}
pub(super) fn regular_board(id: u32) -> bool {
    matches!(id, 100 | 200 | 300)
}
async fn issue(
    tx: &mut Tx<'_>,
    uid: i64,
    code: &str,
    c: &Context,
) -> Result<(i32, Frames), sqlx::Error> {
    let reserved: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM of_native_econ_reserved_codes WHERE code=$1)",
    )
    .bind(code)
    .fetch_one(&mut **tx)
    .await?;
    if reserved {
        return Ok((890, vec![]));
    }
    let boards: Vec<_> = match code {
        "OFGEMS" => vec![(100, None)],
        "OFMONTH" => vec![(200, None)],
        "OFSALE" => vec![(300, None)],
        "OFPASS" => {
            let active = super::season::seasons(tx, &c.now, false).await?;
            active
                .iter()
                .filter(|v| active.iter().filter(|s| s.shop == v.shop).count() == 1)
                .cloned()
                .map(|v| (v.shop, Some(v)))
                .collect()
        }
        _ => return Ok((890, vec![])),
    };
    if boards.is_empty() {
        return Ok((310, vec![]));
    }
    let mut frames = vec![];
    let mut available = 0;
    let rules = rules()?;
    for (board, season) in boards {
        let dated = season.as_ref().map(|s| s.store_date(&c.now));
        let grids = rules
            .boards
            .get(&board)
            .ok_or_else(|| invalid("missing free shop"))?;
        for grid in list(grids, "items") {
            if grid["goods_i_d"].as_str().unwrap_or("").is_empty() {
                continue;
            }
            let k = counter(grid, c);
            let k = season
                .as_ref()
                .map_or_else(|| k.clone(), |s| s.counter(k.clone()));
            let bought = *c.counts.get(&k).unwrap_or(&0);
            let limit = grid["buy_max_count"].as_i64().unwrap_or(-1);
            if limit >= 0 && i64::from(bought) >= limit {
                continue;
            }
            let basic = n(grid, "shop_pool_i_d", 0);
            let pool = if bought == 0 {
                n(grid, "first_buy_shop_pool_i_d", basic)
            } else {
                basic
            };
            let Some(g) = rules.pools.get(&pool).and_then(|r| {
                list(r, "items").iter().find(|g| {
                    (n(g, "min_level", 1)..=n(g, "max_level", 100)).contains(&c.level)
                        && dated.as_ref().is_none_or(|d| open(g, d))
                })
            }) else {
                continue;
            };
            let (id, qty) = (n(g, "item_i_d", 0), n(g, "item_num", 0));
            if id == 0 || qty == 0 {
                continue;
            }
            available += 1;
            let mut key = format!("{board}/{}", n(grid, "grid_i_d", 0));
            if let Some(s) = &season {
                if !s.rotation.is_empty() {
                    key.push('/');
                    key.push_str(&s.rotation)
                }
            }
            let prior:Option<(Vec<u8>,i64)>=sqlx::query_as("SELECT m.payload,floor(extract(epoch FROM transaction_timestamp()))::bigint FROM of_native_econ_offers l JOIN of_native_econ_mail m USING(uid,mail_id) WHERE l.uid=$1 AND l.product=$2").bind(uid).bind(&key).fetch_optional(&mut **tx).await?;
            if let Some((bytes, now)) = prior {
                let mut m: MailBriefData = decode(&bytes)?;
                if m.mail_state != 3 {
                    if m.overdue_day == 0 || now < m.send_time + i64::from(m.overdue_day) * 86400 {
                        continue;
                    }
                    m.mail_state = 3;
                    crate::economy::save(tx, uid, &[m]).await?;
                }
            }
            let pass_title;
            let title = if let Some(s) = &season {
                pass_title = format!("高级通行证 {}", &super::calendar::format(s.start)[..10]);
                &pass_title
            } else if board == 200 {
                "月卡 · 30天"
            } else {
                cfg()?.labels["titles"][basic.to_string()]
                    .as_str()
                    .ok_or_else(|| invalid("missing offer title"))?
            };
            let text = match board {
                100 => "点「领取」即可免费获得本服商品。首领加赠按领取时的角色记录结算。",
                200 => "点「领取」即可免费获得本服商品。月卡日奖请在月卡页领取。",
                _ => "点「领取」即可免费获得本服商品。",
            };
            let m = letter(
                tx,
                uid,
                SENDER,
                title.into(),
                text,
                vec![BaseItem {
                    item_id: id,
                    num: i64::from(qty),
                }],
                true,
            )
            .await?;
            sqlx::query("INSERT INTO of_native_econ_offers VALUES($1,$2,$3) ON CONFLICT(uid,product) DO UPDATE SET mail_id=EXCLUDED.mail_id").bind(uid).bind(key).bind(i64::from(m.mail_id)).execute(&mut **tx).await?;
            frames.push(received(m));
        }
    }
    Ok((if available == 0 { 494 } else { OK }, frames))
}
struct Delivery {
    data: PaySendGoodsNotice,
    pack: PackNotice,
    extra: Frames,
}
async fn execute(
    tx: &mut Tx<'_>,
    uid: i64,
    board: u32,
    grid_id: u32,
    requested: u32,
    request: &str,
) -> Result<Result<Delivery, i32>, sqlx::Error> {
    let prior: Option<(i64, i64, Vec<u8>)> = sqlx::query_as(
        "SELECT shop,grid,reply FROM of_native_econ_gift_receipts WHERE uid=$1 AND request=$2",
    )
    .bind(uid)
    .bind(request)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((shop, grid, bytes)) = prior {
        return Ok(if shop == i64::from(board) && grid == i64::from(grid_id) {
            Ok(Delivery {
                data: decode(&bytes)?,
                pack: PackNotice{status:OK,..Default::default()},
                extra: vec![],
            })
        } else {
            Err(3)
        });
    }
    let cfg = rules()?;
    let Some(grid) = cfg.boards.get(&board).and_then(|v| {
        list(v, "items").iter().find(|g| {
            n(g, "grid_i_d", 0) == grid_id && g["goods_i_d"].as_str().is_some_and(|s| !s.is_empty())
        })
    }) else {
        return Ok(Err(12));
    };
    let staged = super::staged::by_shop(board);
    let c = context(tx, uid).await?;
    let season = if super::season::is_shop(board) {
        match super::season::for_shop(tx, board, &c.now).await? {
            Some(v) => Some(v),
            None => return Ok(Err(310)),
        }
    } else {
        None
    };
    let dates = match staged {
        Some(event) => match super::staged::begin_purchase(tx, uid, event, &c.now).await? {
            Ok(dates) => Some(dates),
            Err(code) => return Ok(Err(code)),
        },
        None => None,
    };
    let key = counter(grid, &c);
    let key = season
        .as_ref()
        .map_or_else(|| key.clone(), |s| s.counter(key.clone()));
    let bought = *c.counts.get(&key).unwrap_or(&0);
    let max = grid["buy_max_count"].as_i64().unwrap_or(-1);
    if max >= 0 && i64::from(bought) >= max {
        return Ok(Err(494));
    }
    let base = n(grid, "shop_pool_i_d", 0);
    let first = n(grid, "first_buy_shop_pool_i_d", base);
    if requested != 0 && requested != base && requested != first {
        return Ok(Err(12));
    }
    let selected = if bought == 0 { first } else { base };
    let Some(pool) = cfg.pools.get(&selected) else {
        return Ok(Err(12));
    };
    let offers: Vec<_> = list(pool, "items")
        .iter()
        .filter(|g| (n(g, "min_level", 1)..=n(g, "max_level", 100)).contains(&c.level))
        .collect();
    let dated = season.as_ref().map(|s| s.store_date(&c.now));
    let Some(g) = offers
        .iter()
        .copied()
        .find(|g| staged.is_some() || open(g, dated.as_ref().unwrap_or(&c.now)))
        .or_else(|| {
            if dated.is_none() {
                offers.last().copied()
            } else {
                None
            }
        })
    else {
        return Ok(Err(if dated.is_some() { 310 } else { 12 }));
    };
    let mut totals = Map::new();
    for (id, num) in [
        (n(g, "item_i_d", 0), n(g, "item_num", 0)),
        (n(g, "add_item_i_d", 0), n(g, "add_item_num", 0)),
    ] {
        if id != 0 && num > 0 {
            *totals.entry(id).or_insert(0_i64) += i64::from(num);
        }
    }
    if totals.is_empty() && staged.is_none() {
        return Ok(Err(12));
    }
    let item_rules = &catalog::get()?.items;
    for (id, qty) in totals.clone() {
        if item_rules.get(&id).is_some_and(|v| v.tag == 1) && !inventory_gift(cfg, id) {
            if let Some(parts) = fixed(cfg, id, &c) {
                totals.remove(&id);
                for (part, units) in parts {
                    let Some(total) = units
                        .checked_mul(qty)
                        .and_then(|v| totals.get(&part).copied().unwrap_or(0).checked_add(v))
                    else {
                        return Ok(Err(12));
                    };
                    totals.insert(part, total);
                }
            }
        }
    }
    if totals.keys().any(|id| {
        item_rules
            .get(id)
            .is_none_or(|t| matches!(t.tag, 7 | 17 | 56))
    }) {
        return Ok(Err(12));
    }
    let mut extra = vec![];
    let expires = if board == 200 {
        let Some(expires) = month_expiry(tx, uid, 1).await? else {
            return Ok(Err(1760));
        };
        Some(expires)
    } else {
        None
    };
    let mut keys: Vec<_> = totals.keys().copied().map(i64::from).collect();
    keys.push(i64::from(super::koi::ticket()?));
    let mut bag = Trade::load(tx, uid, &keys).await?;
    let mut delivery = PaySendGoodsNotice {
        status: OK,
        shop_id: board,
        ..Default::default()
    };
    for (id, total) in totals {
        match bag.grant_many(id, total, None) {
            Ok(awards) => delivery.items.extend(awards),
            Err(code) => return Ok(Err(code)),
        }
    }
    if let (Some(event), Some(dates)) = (staged, dates) {
        extra.extend(super::staged::purchased(tx, uid, event, &dates).await?);
    }
    if let Some(s) = &season {
        match super::season::purchase(tx, uid, s).await? {
            Ok(f) => extra.push(f),
            Err(code) => return Ok(Err(code)),
        }
    }
    if let Some(expires) = expires {
        extra.push(extend_month(tx, uid, expires).await?);
    }
    extra.extend(super::koi::payment(tx, uid, &c.now, g, &mut bag, &mut delivery.items).await?);
    let Some(after) = bought.checked_add(1) else {
        return Err(invalid("purchase count overflow"));
    };
    let mut display = view(board, grid, g, after);
    display.pool_id = selected;
    delivery.grids = Some(display);
    sqlx::query("INSERT INTO of_native_econ_shop_counts VALUES($1,$2,$3) ON CONFLICT(uid,product) DO UPDATE SET bought=EXCLUDED.bought").bind(uid).bind(key).bind(i64::from(after)).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO of_native_econ_gift_receipts VALUES($1,$2,$3,$4,$5)")
        .bind(uid)
        .bind(request)
        .bind(i64::from(board))
        .bind(i64::from(grid_id))
        .bind(delivery.encode_to_vec())
        .execute(&mut **tx)
        .await?;
    Ok(Ok(Delivery {
        data: delivery,
        pack: bag.save(tx, uid).await?,
        extra,
    }))
}
pub(crate) async fn claim_mail(
    tx: &mut Tx<'_>,
    uid: i64,
    letters: &[&Letter],
    reply: &mut OperateMailsRsp,
) -> Result<Option<Frames>, sqlx::Error> {
    let mut pack = PackNotice {
        status: OK,
        ..Default::default()
    };
    let mut extras = vec![];
    let mut levels = vec![];
    let ordinary: Vec<_> = letters.iter().copied().filter(|m| !m.external).collect();
    if !ordinary.is_empty() {
        let Some(frames) = grants::regular_claim(tx, uid, &ordinary, reply).await? else {
            return Ok(None);
        };
        for (id, pid, bytes) in frames {
            if id == 1400 {
                pack.items.extend(decode::<PackNotice>(&bytes)?.items)
            } else {
                levels.push((id, pid, bytes))
            }
        }
    }
    let now: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch FROM transaction_timestamp()))::bigint")
            .fetch_one(&mut **tx)
            .await?;
    for letter in letters.iter().filter(|m| m.external) {
        let mut m = letter.data.clone();
        if !letter.external || m.sender != SENDER {
            return Ok(None);
        }
        let product: Option<String> = sqlx::query_scalar(
            "SELECT product FROM of_native_econ_offers WHERE uid=$1 AND mail_id=$2",
        )
        .bind(uid)
        .bind(i64::from(m.mail_id))
        .fetch_optional(&mut **tx)
        .await?;
        let Some(product) = product else {
            return Ok(None);
        };
        let mut key = product.split('/');
        let (Some(board), Some(grid)) = (
            key.next().and_then(|x| x.parse().ok()),
            key.next().and_then(|x| x.parse().ok()),
        ) else {
            return Ok(None);
        };
        let rotation = key.next().unwrap_or("");
        let is_pass = super::season::is_shop(board);
        if (!regular_board(board) && !is_pass)
            || key.next().is_some()
            || !is_pass && !rotation.is_empty()
        {
            return Ok(None);
        }
        let wrong_season = if is_pass {
            let c = context(tx, uid).await?;
            super::season::for_shop(tx, board, &c.now)
                .await?
                .is_none_or(|s| s.rotation != rotation)
        } else {
            false
        };
        let benefits = if m.overdue_day > 0
            && now >= m.send_time.saturating_add(i64::from(m.overdue_day) * 86400)
        {
            Err(421)
        } else if wrong_season {
            Err(310)
        } else {
            execute(
                tx,
                uid,
                board,
                grid,
                0,
                &format!("realm-offer-mail-{:010}", m.mail_id),
            )
            .await?
        };
        match benefits {
            Ok(d) => {
                reply.claim_result.extend(d.data.items);
                pack.items.extend(d.pack.items);
                extras.extend(d.extra);
            }
            Err(code @ 1760) => {
                if reply.operate_type == CLAIM {
                    reply.status = code
                }
                continue;
            }
            Err(code @ (494 | 310 | 421 | 1505)) => {
                if reply.operate_type == CLAIM {
                    reply.status = code
                }
            }
            Err(_) => return Ok(None),
        }
        sqlx::query("INSERT INTO of_native_econ_claims(uid,mail_id) VALUES($1,$2)")
            .bind(uid)
            .bind(i64::from(m.mail_id))
            .execute(&mut **tx)
            .await?;
        m.mail_state = 3;
        reply.mails.push(m);
    }
    let mut output = vec![];
    if !pack.items.is_empty() {
        output.push((1400, 0, pack.encode_to_vec()))
    }
    output.extend(levels);
    output.extend(extras);
    Ok(Some(output))
}
async fn month_expiry(tx: &mut Tx<'_>, uid: i64, cards: u32) -> Result<Option<i64>, sqlx::Error> {
    let (old,stamp):(i64,i64)=sqlx::query_as("SELECT coalesce((SELECT expires FROM of_native_econ_month WHERE uid=$1),0),floor(extract(epoch FROM transaction_timestamp()))::bigint").bind(uid).fetch_one(&mut **tx).await?;
    let max = stamp + cfg()?.max_days * 86400;
    Ok(old
        .max(stamp)
        .checked_add(i64::from(cards) * 30 * 86400)
        .filter(|v| *v <= max))
}
async fn extend_month(
    tx: &mut Tx<'_>,
    uid: i64,
    expires: i64,
) -> Result<(u32, u32, Vec<u8>), sqlx::Error> {
    let today:bool=sqlx::query_scalar("INSERT INTO of_native_econ_month(uid,expires) VALUES($1,$2) ON CONFLICT(uid) DO UPDATE SET expires=EXCLUDED.expires RETURNING EXISTS(SELECT FROM of_native_econ_month_days WHERE uid=$1 AND day=(transaction_timestamp() AT TIME ZONE 'Asia/Shanghai'-interval '4 hours')::date)").bind(uid).bind(expires).fetch_one(&mut **tx).await?;
    Ok((
        2126,
        0,
        MonthCardNotice {
            status: OK,
            over_due_time: expires,
            is_reward_today: today,
        }
        .encode_to_vec(),
    ))
}
async fn activate(
    tx: &mut Tx<'_>,
    uid: i64,
    q: crate::proto::ItemUseReq,
    p: u32,
) -> Result<Frames, sqlx::Error> {
    let fail = |status| {
        vec![(
            1960,
            p,
            crate::proto::ItemUseRsp {
                status,
                ..Default::default()
            }
            .encode_to_vec(),
        )]
    };
    if q.choose_item_id != 0 || q.num == 0 || q.item_id == 128 && q.num != 1 {
        return Ok(fail(3));
    }
    let mut bag = Trade::load(tx, uid, &[i64::from(q.item_id)]).await?;
    let mut notes = vec![];
    if q.item_id == 127 {
        let Some(expiry) = month_expiry(tx, uid, q.num).await? else {
            return Ok(fail(1760));
        };
        if let Err(c) = bag.change(q.item_id, -i64::from(q.num)) {
            return Ok(fail(c));
        }
        notes.push(extend_month(tx, uid, expiry).await?);
    } else {
        let now = context(tx, uid).await?.now;
        let active = super::season::seasons(tx, &now, false).await?;
        let [pass] = active.as_slice() else {
            return Ok(fail(310));
        };
        let key = super::season::ownership(tx, uid, pass).await?;
        if key {
            return Ok(fail(1505));
        }
        if let Err(c) = bag.change(q.item_id, -1) {
            return Ok(fail(c));
        }
        match super::season::enable(tx, uid, pass, true).await? {
            Ok(frame) => notes.push(frame),
            Err(code) => return Ok(fail(code)),
        }
        notes.extend(super::season::single_notice(tx, uid, pass, &now).await?);
    }
    let mut out = vec![(1400, 0, bag.save(tx, uid).await?.encode_to_vec())];
    out.extend(notes);
    out.extend(fail(OK));
    Ok(out)
}
async fn month(tx: &mut Tx<'_>, uid: i64, packet: u32) -> Result<Frames, sqlx::Error> {
    let (expires,days,now,day):(i64,i64,i64,String)=sqlx::query_as("SELECT coalesce(expires,0),coalesce(days,0),floor(extract(epoch FROM transaction_timestamp()))::bigint,to_char(transaction_timestamp() AT TIME ZONE 'Asia/Shanghai' - interval '4 hours','YYYY-MM-DD') FROM (SELECT 1) x LEFT JOIN of_native_econ_month m ON m.uid=$1").bind(uid).fetch_one(&mut **tx).await?;
    let mut rsp = MonthCardRewardRsp {
        status: 2,
        month_card_reward_days: 0,
    };
    let mut frames = vec![];
    if expires > now {
        rsp.month_card_reward_days = days as u32;
        let today: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM of_native_econ_month_days WHERE uid=$1 AND day=$2::date)",
        )
        .bind(uid)
        .bind(&day)
        .fetch_one(&mut **tx)
        .await?;
        if today {
            rsp.status = 1760
        } else {
            let (item, qty) = cfg()?.daily;
            let mut bag = Trade::load(tx, uid, &[i64::from(item)]).await?;
            bag.change(item, qty)
                .map_err(|_| invalid("daily month card reward cannot be credited"))?;
            let pack = bag.save(tx, uid).await?;
            sqlx::query("INSERT INTO of_native_econ_month_days VALUES($1,$2::date)")
                .bind(uid)
                .bind(day)
                .execute(&mut **tx)
                .await?;
            sqlx::query("UPDATE of_native_econ_month SET days=days+1 WHERE uid=$1")
                .bind(uid)
                .execute(&mut **tx)
                .await?;
            rsp.month_card_reward_days = rsp
                .month_card_reward_days
                .checked_add(1)
                .ok_or_else(|| invalid("subscription days overflow"))?;
            rsp.status = OK;
            frames.push((1400, 0, pack.encode_to_vec()));
        }
    }
    frames.push((2310, packet, rsp.encode_to_vec()));
    Ok(frames)
}
pub(crate) async fn handle(
    db: &PgPool,
    uid: i64,
    session: &str,
    msg: u32,
    packet: u32,
    body: &[u8],
    resource: &str,
) -> Result<Option<Frames>, sqlx::Error> {
    use crate::economy::explorer;
    // Check the current connection before returning a cached success from a
    // previous session on the same reconnect lineage.
    let explorer_claim = msg == 2151 && explorer::is_claim(&decode::<UseRedemptionCodeReq>(body)?.code);
    if explorer_claim && !crate::profile::roster::explorer_enabled(resource) {
        return Ok(Some(explorer::refuse(packet, 890)));
    }
    let mut tx = db.begin().await?;
    let op = operation_session(
        &mut tx,
        uid,
        session
            .parse()
            .map_err(|_| invalid("invalid entitlement session"))?,
    )
    .await?;
    if matches!(msg, 2635 | 2637) {
        let result = super::wheels::request(&mut tx, uid, op, msg, packet, body).await?;
        tx.commit().await?;
        return Ok(Some(result));
    }
    let request = if packet == 0 {
        None
    } else {
        match msg {
            1959 => Some(decode::<crate::proto::ItemUseReq>(body)?.encode_to_vec()),
            1985 => Some(decode::<crate::proto::ActivitySignInReq>(body)?.encode_to_vec()),
            2131 => {
                Some(decode::<crate::proto::ActivityBattlePassBuyExpReq>(body)?.encode_to_vec())
            }
            2133 => Some(
                decode::<crate::proto::GetActivityBattlePassLevelRewardReq>(body)?.encode_to_vec(),
            ),
            2135 => Some(
                decode::<crate::proto::GetActivityBattlePassQuestRewardReq>(body)?.encode_to_vec(),
            ),
            2121 => Some(decode::<crate::proto::ActivityGiftRewardReq>(body)?.encode_to_vec()),
            2309 => Some(decode::<MonthCardRewardReq>(body)?.encode_to_vec()),
            4519 => Some(decode::<crate::proto::ActivityKoiUseItemReq>(body)?.encode_to_vec()),
            2151 => {
                let q: UseRedemptionCodeReq = decode(body)?;
                if q.code.len() > 128 {
                    None
                } else {
                    Some(q.encode_to_vec())
                }
            }
            3001 => {
                let q = decode::<crate::proto::InheritCodeUseReq>(body)?;
                (q.code.len() <= 128).then(|| q.encode_to_vec())
            }
            _ => None,
        }
    };
    if let Some(key) = &request {
        let cached:Option<Vec<u8>>=sqlx::query_scalar("SELECT reply FROM of_native_econ_cmd_receipts WHERE uid=$1 AND session=$2 AND cmd=$3 AND packet=$4 AND request=$5")
            .bind(uid).bind(op).bind(msg as i32).bind(i64::from(packet)).bind(key).fetch_optional(&mut *tx).await?;
        if let Some(raw) = cached {
            tx.commit().await?;
            return Ok(Some(vec![(msg + 1, packet, raw)]));
        }
    }
    let output = match msg {
        1985 => super::signs::claim(&mut tx, uid, body, packet).await?,
        1959 => {
            let q: crate::proto::ItemUseReq = decode(body)?;
            if matches!(q.item_id, 127 | 128) {
                activate(&mut tx, uid, q, packet).await?
            } else if catalog::get()?
                .items
                .get(&q.item_id)
                .is_some_and(|v| v.tag == 57)
            {
                crate::economy::pets::expand(&mut tx, uid, q, packet).await?
            } else if catalog::get()?
                .items
                .get(&q.item_id)
                .is_some_and(|t| matches!(t.tag, 32 | 35))
            {
                crate::economy::recovery::potion(&mut tx, uid, q, packet).await?
            } else if rules()?.bags.contains_key(&q.item_id) {
                super::boxes::handle(&mut tx, uid, q, packet).await?
            } else {
                // A material is not usable just because its number also
                // identifies a reward pool. This is a handled refusal.
                vec![(1960, packet, crate::proto::ItemUseRsp {
                    status: crate::proto::StatusCode::BadReq as i32,
                    ..Default::default()
                }.encode_to_vec())]
            }
        }
        2131 | 2133 | 2135 => {
            let c = context(&mut tx, uid).await?;
            super::season::handle(&mut tx, uid, msg, packet, body, &c.now).await?
        }
        2121 => {
            let ctx = context(&mut tx, uid).await?;
            super::staged::claim(&mut tx, uid, &ctx.now, packet, body).await?
        }
        2151 if explorer_claim => explorer::claim(&mut tx, uid, packet).await?,
        2151 | 3001 => {
            let input = if msg == 2151 {
                decode::<UseRedemptionCodeReq>(body)?.code
            } else {
                decode::<crate::proto::InheritCodeUseReq>(body)?.code
            };
            if let Some(frames) =
                crate::management::redeem(&mut tx, uid, &input, msg, packet).await?
            {
                frames
            } else if msg == 3001 {
                vec![(
                    3002,
                    packet,
                    crate::proto::InheritCodeUseRsp {
                        status: 890,
                        code_str: input,
                        ..Default::default()
                    }
                    .encode_to_vec(),
                )]
            } else {
                let code = input.trim().to_ascii_uppercase();
                if !matches!(code.as_str(), "OFGEMS" | "OFSALE" | "OFMONTH" | "OFPASS") {
                    return Ok(Some(vec![(
                        2152,
                        packet,
                        UseRedemptionCodeRsp {
                            status: 890,
                            ..Default::default()
                        }
                        .encode_to_vec(),
                    )]));
                }
                let ctx = context(&mut tx, uid).await?;
                let (status, mut notices) = issue(&mut tx, uid, &code, &ctx).await?;
                notices.push((
                    2152,
                    packet,
                    UseRedemptionCodeRsp {
                        status,
                        code: if status == OK { input } else { String::new() },
                        ..Default::default()
                    }
                    .encode_to_vec(),
                ));
                notices
            }
        }
        2101 => {
            let q: CreatePayOrderReq = decode(body)?;
            let request = if packet == 0 {
                format!("native-{:032x}", rand::random::<u128>())
            } else {
                format!("native-{op:016x}-{packet:08x}")
            };
            let mut notices = vec![];
            let status = if q.to_player_id != 0 && i64::from(q.to_player_id) != uid {
                3
            } else {
                match execute(&mut tx, uid, q.shop_id, q.grid_id, q.pool_id, &request).await? {
                    Ok(d) => {
                        if !d.pack.items.is_empty() {
                            notices.push((1400, 0, d.pack.encode_to_vec()))
                        }
                        notices.extend(d.extra);
                        notices.push((2104, 0, d.data.encode_to_vec()));
                        1451
                    }
                    Err(code) => code,
                }
            };
            notices.insert(
                0,
                (
                    2102,
                    packet,
                    CreatePayOrderRsp {
                        status,
                        ..Default::default()
                    }
                    .encode_to_vec(),
                ),
            );
            notices
        }
        2309 => {
            let _: MonthCardRewardReq = decode(body)?;
            month(&mut tx, uid, packet).await?
        }
        4519 => {
            let ctx = context(&mut tx, uid).await?;
            super::koi::use_tickets(&mut tx, uid, &ctx.now, body, packet).await?
        }
        _ => return Ok(None),
    };
    if output.iter().any(|f| f.2.len() > crate::wire::MAX_BODY) {
        // A committed reward must have a deliverable acknowledgement.
        if msg == 2101 {
            tx.rollback().await?;
            return Ok(Some(vec![(
                2102,
                packet,
                CreatePayOrderRsp {
                    status: 1350,
                    ..Default::default()
                }
                .encode_to_vec(),
            )]));
        }
        return Err(invalid("native reward exceeds maximum frame"));
    }
    if let (Some(key), Some((id, _, bytes))) = (request, output.last()) {
        let success = match *id {
            1960 => decode::<crate::proto::ItemUseRsp>(bytes)?.status == OK,
            1986 => decode::<crate::proto::ActivitySignInRsp>(bytes)?.status == OK,
            2132 => decode::<crate::proto::ActivityBattlePassBuyExpRsp>(bytes)?.status == OK,
            2134 => {
                decode::<crate::proto::GetActivityBattlePassLevelRewardRsp>(bytes)?.status == OK
            }
            2136 => {
                decode::<crate::proto::GetActivityBattlePassQuestRewardRsp>(bytes)?.status == OK
            }
            2122 => decode::<crate::proto::ActivityGiftRewardRsp>(bytes)?.status == OK,
            2310 => decode::<MonthCardRewardRsp>(bytes)?.status == OK,
            2152 => decode::<UseRedemptionCodeRsp>(bytes)?.status == OK,
            3002 => decode::<crate::proto::InheritCodeUseRsp>(bytes)?.status == OK,
            4520 => decode::<crate::proto::ActivityKoiUseItemRsp>(bytes)?.status == OK,
            _ => false,
        };
        if success {
            sqlx::query("INSERT INTO of_native_econ_cmd_receipts VALUES($1,$2,$3,$4,$5,$6)")
                .bind(uid)
                .bind(op)
                .bind(msg as i32)
                .bind(i64::from(packet))
                .bind(key)
                .bind(bytes)
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(Some(output))
}
