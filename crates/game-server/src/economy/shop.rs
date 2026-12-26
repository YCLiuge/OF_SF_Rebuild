use super::{catalog, decode, invalid, operation_session, seed, settle::Trade, Frames, Tx, OK};
mod boxes;
pub(crate) mod wishes;
mod signs;
pub(crate) use signs::sign_heartbeat;
pub(crate) mod calendar;
pub(super) mod gifts;
mod koi;
mod season;
#[cfg(test)]
pub(super) use season::verify_stock_calendar;
mod referrals;
#[cfg(test)]
pub(super) use referrals::native_referrals;
mod regular;
mod newcomer;
pub(crate) use newcomer::request as newcomer_request;
mod sandbag;
pub(crate) use referrals::{referral_request, ReferralView};
#[cfg(test)]
pub(super) use sandbag::native_sandbag;
mod staged;
mod wheels;
use crate::proto::{
    ItemDetail, PlayerMainDataRsp, ShopBuyReq, ShopBuyRsp, ShopGrid, ShopInfoReq, ShopInfoRsp,
    StatusCode,
};
pub use koi::event_policy_changed;
#[cfg(test)]
pub(super) use koi::koi_sync;
pub(super) use koi::prepare as prepare_koi;
use prost::Message;
pub(crate) use regular::{regular_record, regular_request};
pub(crate) use regular::dialogue_activity_open;
pub(crate) use sandbag::{sandbag_request, SandbagView};
use serde_json::Value;
use sqlx::PgPool;
#[cfg(test)]
pub(super) use staged::staged_login;
use std::{
    collections::{BTreeMap as Map, BTreeSet as Set},
    path::Path,
    sync::OnceLock,
};

type Table = Map<u32, Value>;
#[cfg(test)]
pub async fn offer_login(
    pool: &PgPool,
    uid: i64,
    epoch: i64,
    resource: &str,
    client: &str,
) -> Result<Frames, sqlx::Error> {
    Ok(login_data(pool, uid, epoch, resource, client).await?.0)
}
pub(crate) async fn offer_login_peer(
    pool: &PgPool,
    peer: &crate::network::Peer,
) -> Result<Frames, sqlx::Error> {
    let (out, schedule) = login_data(
        pool,
        i64::from(peer.player.uid),
        peer.player.epoch,
        &peer.resource_version,
        &peer.client_version,
    )
    .await?;
    schedule.arm(peer);
    Ok(out)
}
async fn login_data(
    pool: &PgPool,
    uid: i64,
    epoch: i64,
    resource: &str,
    client: &str,
) -> Result<(Frames, signs::Schedule), sqlx::Error> {
    let steam = crate::economy::banners::Edition::source(resource, client).steam();
    let mut tx = pool.begin().await?;
    operation_session(&mut tx, uid, epoch).await?;
    let (now,stamp):(String,i64)=sqlx::query_as("SELECT to_char(transaction_timestamp() AT TIME ZONE 'Asia/Shanghai','YYYY-MM-DD HH24:MI:SS'),floor(extract(epoch FROM transaction_timestamp()))::bigint").fetch_one(&mut *tx).await?;
    let revision = signs::version();
    let cfg = staged::policy(&mut tx).await?;
    let (mut out, mut schedule) =
        signs::login(&mut tx, uid, stamp, &cfg, steam, &[], revision, true).await?;
    out.extend(staged::login(&mut tx, uid, &now, &cfg, steam).await?);
    out.extend(koi::login(&mut tx, uid, &now, stamp, &cfg, steam).await?);
    out.append(&mut schedule.referral_frames);
    out.extend(regular::login(&mut tx, uid, stamp, &cfg, steam).await?);
    out.extend(season::login(&mut tx, uid, stamp + 28800, &cfg, steam).await?);
    let (panel,counts)=newcomer::login(&mut tx,uid,stamp,&cfg).await?;
    out.extend(panel);
    schedule.newcomer=counts;
    tx.commit().await?;
    Ok((out, schedule))
}
pub(super) struct Catalog {
    boards: Table,
    board_order: Vec<u32>,
    info: Table,
    pools: Table,
    increasing: Table,
    bags: Table,
    world: Table,
    groups: Table,
    leaves: Table,
    special: Set<u32>,
    shipped: Set<u32>,
    max_buy: u32,
    base_world: u32,
    monster_levels: Map<u32, u32>,
    released: Set<u32>,
}
static RULES: OnceLock<Catalog> = OnceLock::new();
fn rules() -> Result<&'static Catalog, sqlx::Error> {
    RULES
        .get()
        .ok_or_else(|| invalid("shop catalog not loaded"))
}
pub(super) fn released_equipment() -> Result<&'static Set<u32>, sqlx::Error> {
    Ok(&rules()?.released)
}
/// World, reward and leaf pools use the same authoring tables as fixed shop
/// bundles, with individual rolls across the eligible leaves for game rewards.
pub(crate) fn roll_reward(id: u32, world: u32, level: u32) -> Result<Map<u32, i64>, sqlx::Error> {
    Ok(ordered_reward(id,world,level)?.into_iter().collect())
}
pub(crate) fn ordered_reward(id:u32,world:u32,level:u32)->Result<Vec<(u32,i64)>,sqlx::Error>{
    use rand::Rng;
    let cfg = rules()?;
    let levels = cfg
        .world
        .get(&id)
        .map(|r| list(r, "world_level_pool_group"))
        .unwrap_or_default();
    let at = |w: u32| {
        levels
            .iter()
            .filter(|v| n(v, "world_level", 0) == w)
            .map(|v| n(v, "pool_i_d", 0))
            .collect::<Vec<_>>()
    };
    let mut pools = at(world);
    if pools.is_empty() {
        pools = at(0);
    }
    if pools.is_empty() {
        pools.push(id);
    }
    let mut rewards:Vec<(u32,i64)> = Vec::new();
    let mut rng = rand::thread_rng();
    for pool in pools {
        let mut leaves: Vec<_> = cfg
            .groups
            .get(&pool)
            .map(|r| list(r, "reward_pool_group"))
            .unwrap_or_default()
            .iter()
            .map(|r| n(r, "reward_pool_group_i_d", 0))
            .collect();
        if leaves.is_empty() {
            leaves.push(pool);
        }
        for leaf in leaves {
            for row in cfg
                .leaves
                .get(&leaf)
                .map(|r| list(r, "reward_item_pool_group"))
                .unwrap_or_default()
            {
                let max = n(row, "max_level_limit", 0);
                if level < n(row, "min_level_limit", 0) || (max != 0 && level > max) {
                    continue;
                }
                let low = n(row, "item_min_count", 1);
                let high = n(row, "item_max_count", low);
                if high < low {
                    return Err(invalid("invalid authored reward range"));
                }
                let amount = rng.gen_range(low..=high);
                if amount > 0 {
                    let id=n(row,"item_i_d",0);
                    if let Some((_,sum))=rewards.iter_mut().find(|r|r.0==id){*sum+=i64::from(amount);}
                    else{rewards.push((id,i64::from(amount)));}
                }
            }
        }
    }
    Ok(rewards)
}
fn n(r: &Value, key: &str, default: u32) -> u32 {
    r[key]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(default)
}
fn list<'a>(r: &'a Value, key: &str) -> &'a [Value] {
    r[key].as_array().map(Vec::as_slice).unwrap_or(&[])
}
pub(super) fn load(dir: &Path) -> Result<(), sqlx::Error> {
    wheels::load(dir)?;
    sandbag::load(dir)?;
    referrals::load(dir)?;
    regular::load(dir)?;
    newcomer::load(dir)?;
    signs::load(dir)?;
    gifts::load(dir)?;
    let load = |name: &str| -> Result<Value, sqlx::Error> {
        serde_json::from_slice(&std::fs::read(
            dir.join("data").join(format!("{name}.json")),
        )?)
        .map_err(|_| invalid("invalid shop catalog json"))
    };
    let table = |v: &Value, key: &str| -> Result<Table, sqlx::Error> {
        v[key]["datas"]
            .as_array()
            .map(|rows| rows.iter().map(|r| (n(r, "i_d", 0), r.clone())).collect())
            .ok_or_else(|| invalid("missing shop catalog table"))
    };
    let shop = load("Shop")?;
    let reward = load("Reward")?;
    let config = load("GlobalConfig")?;
    wishes::load(&config)?;
    let params = |key: &str| -> Result<Vec<u32>, sqlx::Error> {
        let row = list(&config["config"], "datas")
            .iter()
            .find(|r| r["key"] == key)
            .ok_or_else(|| invalid("missing shop parameters"))?;
        list(row, "values")
            .iter()
            .map(|v| {
                v.as_str()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| invalid("invalid shop parameter"))
            })
            .collect()
    };
    let mut special = Set::new();
    for (name, key) in [
        ("ActivityGift", "activity_gift"),
        ("BattlePass", "battle_pass"),
    ] {
        for r in table(&load(name)?, key)?.values() {
            special.insert(n(r, "shop_i_d", 0));
        }
    }
    RULES
        .set(Catalog {
            monster_levels: list(&load("Level")?["world_level"], "datas")
                .iter()
                .map(|r| (n(r, "level", 0), n(r, "monster_level", 1)))
                .collect(),
            released: load("ReleasedEquipment")?["equipment_ids"]
                .as_array()
                .ok_or_else(|| invalid("missing released equipment"))?
                .iter()
                .filter_map(|x| x.as_u64().map(|v| v as u32))
                .collect(),
            boards: table(&shop, "grid")?,
            board_order: list(&shop["grid"],"datas").iter().map(|r| n(r,"i_d",0)).collect(),
            info: table(&shop, "info")?,
            pools: table(&shop, "pool")?,
            increasing: table(&shop, "increasing")?,
            bags: table(&load("GiftBag")?, "gift_bag")?,
            world: table(&reward, "world_level_pool")?,
            groups: table(&reward, "reward_pool")?,
            leaves: table(&reward, "reward_item_pool")?,
            special,
            shipped: params("Shop_Dispatched_ItemIDList")?.into_iter().collect(),
            max_buy: *params("ShopBuy_Item_MaxNum")?
                .first()
                .ok_or_else(|| invalid("missing max purchase quantity"))?,
            base_world: PlayerMainDataRsp::decode(
                include_bytes!("../../content/starter-main.pb").as_slice(),
            )
            .map_err(|_| invalid("invalid starter world"))?
            .world_level,
        })
        .map_err(|_| invalid("duplicate shop catalog"))
}
fn open(row: &Value, now: &str) -> bool {
    row["opening_time"].as_str().unwrap_or("") <= now
        && now
            <= row["closing_time"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("9999")
}
struct Context {
    now: String,
    day: i64,
    week: String,
    month: String,
    level: u32,
    world: u32,
    counts: Map<String, u32>,
}
async fn context(tx: &mut Tx<'_>, uid: i64) -> Result<Context, sqlx::Error> {
    let (now,day,week,month,level,selected,main):(String,i64,String,String,i32,Option<i32>,Option<Vec<u8>>)=sqlx::query_as(
        "SELECT to_char(t,'YYYY-MM-DD HH24:MI:SS'),
          floor(extract(epoch FROM date_trunc('day',t) AT TIME ZONE 'Asia/Shanghai')/86400)::bigint-(extract(hour FROM t)<4)::integer,
          to_char(t,'IYYY-\"W\"IW'),to_char(t,'YYYYMM'),level,world_selected,CASE WHEN world_selected IS NULL THEN main_snapshot END
          FROM of_native_players CROSS JOIN (SELECT transaction_timestamp() AT TIME ZONE 'Asia/Shanghai' AS t) clock WHERE uid=$1")
          .bind(uid).fetch_one(&mut **tx).await?;
    let counts: Vec<(String, i64)> =
        sqlx::query_as("SELECT product,bought FROM of_native_econ_shop_counts WHERE uid=$1")
            .bind(uid)
            .fetch_all(&mut **tx)
            .await?;
    Ok(Context {
        now,
        day,
        week,
        month,
        level: level as u32,
        world: selected.map(|v| v as u32).unwrap_or(
            main.as_deref()
                .map(decode::<PlayerMainDataRsp>)
                .transpose()?
                .map_or(rules()?.base_world, |m| m.world_level),
        ),
        counts: counts.into_iter().map(|(k, v)| (k, v as u32)).collect(),
    })
}
fn counter(grid: &Value, c: &Context) -> String {
    let period = match n(grid, "new_shop_refresh_type", 0) {
        2 => format!("d{}", c.day),
        3 => format!("w{}", c.week),
        4 => format!("m{}", c.month),
        _ => "p".to_owned(),
    };
    format!("{}:{period}", n(grid, "shop_pool_i_d", 0))
}
fn eligible(g: &Value, c: &Context) -> bool {
    (n(g, "min_level", 1)..=n(g, "max_level", 100)).contains(&c.level) && open(g, &c.now)
}
fn goods<'a>(
    cfg: &'a Catalog,
    board: u32,
    grid: &Value,
    c: &Context,
    uid: i64,
) -> Option<(&'a Value, String, u32)> {
    let pool = n(grid, "shop_pool_i_d", 0);
    let key = counter(grid, c);
    let bought = *c.counts.get(&key).unwrap_or(&0);
    let rows = list(cfg.pools.get(&pool)?, "items");
    if board == 20600 && pool == 20611 {
        let mut options: Vec<_> = rows.iter().filter(|r| eligible(r, c)).collect();
        let mut slots: Vec<_> = list(cfg.boards.get(&board)?, "items")
            .iter()
            .filter(|r| n(r, "shop_pool_i_d", 0) == pool)
            .map(|r| n(r, "grid_i_d", 0))
            .collect();
        slots.sort();
        let slot = n(grid, "grid_i_d", 0);
        let index = slots.iter().position(|s| *s == slot)?;
        let start = usize::from(bought > 0 && !options.is_empty());
        super::shop_shuffle::shuffle(&format!("{uid}:{key}"), &mut options[start..]);
        let key = format!("{key}:slot{slot}");
        let total = c
            .counts
            .get(&key)
            .unwrap_or(&0)
            .saturating_add(if index == 0 { bought } else { 0 });
        return options.get(index).map(|v| (*v, key, total));
    }
    rows.iter()
        .find(|r| eligible(r, c))
        .map(|r| (r, key, bought))
}
fn view(board: u32, grid: &Value, g: &Value, bought: u32) -> ShopGrid {
    ShopGrid {
        id: board,
        grid_id: n(grid, "grid_i_d", 0),
        pool_id: n(grid, "shop_pool_i_d", 0),
        pool_index: n(g, "index", 1),
        buy_times: bought,
        ..Default::default()
    }
}
fn inventory_gift(cfg: &Catalog, id: u32) -> bool {
    boxes::equipment_placeholder(id).is_some() || matches!(
        id,
        6000040
            | 6000090
            | 6000150
            | 6020330
            | 6020910
            | 6020930
            | 6020960
            | 6020980
            | 6025010
            | 6025030
            | 6025050
            | 6025070
            | 6025090
            | 6025110
            | 6022010
            | 6022050
            | 6000080
            | 6010100
    ) || cfg.bags.get(&id).is_some_and(|r| {
        r["new_special_gift_bag"].as_bool().unwrap_or(false) || n(r, "new_special_gift_bag", 0) != 0
    })
}
pub(super) async fn life_rewards(tx:&mut Tx<'_>,uid:i64,id:u32)->Result<Option<Vec<(u32,i64)>>,sqlx::Error>{
    let context=context(tx,uid).await?;let mut out=vec![];
    let Some(groups)=boxes::groups(rules()?,id,&context)else{return Ok(None)};
    for choices in groups{
        let [row]=choices.as_slice()else{return Ok(None)};let low=n(row,"item_min_count",1);
        if low==0||low!=n(row,"item_max_count",1)||!list(row,"need_items").is_empty(){return Ok(None)}
        let item=n(row,"item_i_d",0);
        if let Some((_,count))=out.iter_mut().find(|(key,_)|*key==item){*count+=i64::from(low);}else{out.push((item,i64::from(low)));}
    }
    Ok((!out.is_empty()).then_some(out))
}
fn fixed(cfg: &Catalog, id: u32, c: &Context) -> Option<Map<u32, i64>> {
    let bag = cfg.bags.get(&id)?;
    if c.level < n(bag, "player_lv", 1) {
        return None;
    }
    let mut out = Map::new();
    for child in list(bag, "gift_bag_group") {
        for candidates in boxes::groups(cfg, n(child, "reward_pool_group_i_d", 0), c)? {
            let [row] = candidates.as_slice() else {
                return None;
            };
            let low = n(row, "item_min_count", 1);
            if low == 0 || low != n(row, "item_max_count", 1) || !list(row, "need_items").is_empty()
            {
                return None;
            }
            *out.entry(n(row, "item_i_d", 0)).or_default() += i64::from(low);
        }
    }
    (!out.is_empty()).then_some(out)
}
pub(super) async fn player_reward(tx:&mut Tx<'_>,uid:i64,id:u32)->Result<Vec<(u32,i64)>,sqlx::Error>{
    let ctx=context(tx,uid).await?;ordered_reward(id,ctx.world,ctx.level)
}
pub(super) fn dig_reward(level:u32,pool:u32)->Result<Option<(u32,i64)>,sqlx::Error>{
    use rand::{seq::SliceRandom,Rng};let cfg=rules()?;let mut options=vec![];
    if let Some(p)=cfg.groups.get(&pool){for group in list(p,"reward_pool_group"){if let Some(leaf)=cfg.leaves.get(&n(group,"reward_pool_group_i_d",0)){options.extend(list(leaf,"reward_item_pool_group").iter().filter(|r|(n(r,"min_level_limit",0)..=n(r,"max_level_limit",u32::MAX)).contains(&level)));}}}
    let mut rng=rand::rngs::OsRng;let Some(row)=options.choose(&mut rng)else{return Ok(None)};let key=n(row,"item_i_d",0);let (low,high)=(n(row,"item_min_count",1),n(row,"item_max_count",1));
    if !list(row,"need_items").is_empty()||!super::catalog::get()?.items.contains_key(&key)||low>high{return Ok(None)}
    let q=rng.gen_range(low..=high);Ok((q>0).then_some((key,i64::from(q))))
}
fn quote(cfg: &Catalog, g: &Value, bought: u32, quantity: u32) -> Option<Map<u32, i64>> {
    let text = g
        .get("discount")
        .map(Value::to_string)
        .unwrap_or_else(|| "1".into());
    let (whole, frac) = text.split_once('.').unwrap_or((&text, ""));
    let denom = 10_i128.checked_pow(frac.len() as u32)?;
    let factor = whole
        .parse::<i128>()
        .ok()?
        .checked_mul(denom)?
        .checked_add(if frac.is_empty() {
            0
        } else {
            frac.parse().ok()?
        })?;
    let mut charges = Map::new();
    for coin in list(g, "shop_currency_item") {
        let currency = n(coin, "currency_i_d", 0);
        if currency == 0 {
            return None;
        }
        let mut price = n(coin, "price", 0);
        let schedule = n(coin, "increasing_i_d", 0);
        if bought > 0 && schedule != 0 {
            let steps = list(cfg.increasing.get(&schedule)?, "items");
            price = n(
                steps.get((bought as usize - 1).min(steps.len().checked_sub(1)?))?,
                "price",
                0,
            );
        }
        let total = i128::from(price) * i128::from(quantity) * factor;
        if total < 0 {
            return None;
        }
        let rounded = i64::try_from((total + denom / 2) / denom).ok()?;
        let old = charges.entry(currency).or_insert(0_i64);
        *old = old.checked_add(rounded)?;
    }
    Some(charges)
}
fn fail(shop: u32, packet: u32, status: i32) -> Frames {
    vec![(
        1678,
        packet,
        ShopBuyRsp {
            shop_id: shop,
            status,
            ..Default::default()
        }
        .encode_to_vec(),
    )]
}
pub(super) async fn handle(
    db: &PgPool,
    uid: i64,
    session: &str,
    msg: u32,
    packet: u32,
    raw: &[u8],
) -> Result<Frames, sqlx::Error> {
    match execute(db, uid, session, msg, packet, raw).await {
        Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("55P03") => {
            // A lock timeout aborts the transaction. Reply on the original request so
            // the client can dismiss its spinner and retry on the same connection.
            let status = StatusCode::PlayerOperationLocked as i32;
            if msg == 1675 {
                let q: ShopInfoReq = decode(raw)?;
                return Ok(vec![(
                    1676,
                    packet,
                    ShopInfoRsp {
                        shop_id: q.shop_id,
                        status,
                        ..Default::default()
                    }
                    .encode_to_vec(),
                )]);
            }
            let q: ShopBuyReq = decode(raw)?;
            Ok(fail(q.shop_id, packet, status))
        }
        result => result,
    }
}

async fn execute(
    db: &PgPool,
    uid: i64,
    session: &str,
    msg: u32,
    packet: u32,
    raw: &[u8],
) -> Result<Frames, sqlx::Error> {
    let cfg = rules()?;
    let mut tx = db.begin().await?;
    sqlx::query("SET LOCAL lock_timeout = '1s'")
        .execute(&mut *tx)
        .await?;
    if msg == 1675 {
        let q: ShopInfoReq = decode(raw)?;
        let mut frames = vec![];
        if gifts::regular_board(q.shop_id) || season::is_shop(q.shop_id) {
            operation_session(
                &mut tx,
                uid,
                session
                    .parse()
                    .map_err(|_| invalid("invalid native shop session"))?,
            )
            .await?;
            frames.extend(gifts::help(&mut tx, uid).await?);
        } else {
            sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .execute(&mut *tx)
                .await?;
        }
        let mut reply = ShopInfoRsp {
            shop_id: q.shop_id,
            status: 12,
            ..Default::default()
        };
        if let Some(board) = cfg.boards.get(&q.shop_id) {
            let c = context(&mut tx, uid).await?;
            reply.status = OK;
            if let Some(event) = staged::by_shop(q.shop_id) {
                if staged::available(&mut tx, &c.now, event).await?.is_some() {
                    let ownership = u32::from(staged::mode(&mut tx, uid, event).await?.is_some());
                    for grid in list(board, "items") {
                        if let Some(g) = cfg.pools.get(&n(grid, "shop_pool_i_d", 0)).and_then(|p| {
                            list(p, "items").iter().find(|g| {
                                (n(g, "min_level", 1)..=n(g, "max_level", 100)).contains(&c.level)
                            })
                        }) {
                            reply.grids.push(view(
                                q.shop_id,
                                grid,
                                g,
                                ownership.max(*c.counts.get(&counter(grid, &c)).unwrap_or(&0)),
                            ));
                        }
                    }
                }
            } else if season::is_shop(q.shop_id) {
                if let Some(s) = season::for_shop(&mut tx, q.shop_id, &c.now).await? {
                    let original = s.store_date(&c.now);
                    for grid in list(board, "items") {
                        let count = *c.counts.get(&s.counter(counter(grid, &c))).unwrap_or(&0);
                        if let Some(g) = cfg.pools.get(&n(grid, "shop_pool_i_d", 0)).and_then(|p| {
                            list(p, "items").iter().find(|g| {
                                (n(g, "min_level", 1)..=n(g, "max_level", 100)).contains(&c.level)
                                    && open(g, &original)
                            })
                        }) {
                            reply.grids.push(view(q.shop_id, grid, g, count));
                        }
                    }
                }
            } else if cfg.info.get(&q.shop_id).is_none_or(|r| open(r, &c.now)) {
                for grid in list(board, "items") {
                    if let Some((g, _, count)) = goods(cfg, q.shop_id, grid, &c, uid) {
                        reply.grids.push(view(q.shop_id, grid, g, count));
                    }
                }
            }
        }
        tx.commit().await?;
        frames.push((1676, packet, reply.encode_to_vec()));
        return Ok(frames);
    }
    let q: ShopBuyReq = decode(raw)?;
    let op = operation_session(
        &mut tx,
        uid,
        session
            .parse()
            .map_err(|_| invalid("invalid shop session"))?,
    )
    .await?;
    let canonical = q.encode_to_vec();
    if packet != 0 {
        let saved:Option<Vec<u8>>=sqlx::query_scalar("SELECT reply FROM of_native_econ_shop_receipts WHERE uid=$1 AND session=$2 AND packet=$3 AND request=$4").bind(uid).bind(op).bind(i64::from(packet)).bind(&canonical).fetch_optional(&mut *tx).await?;
        if let Some(bytes) = saved {
            tx.commit().await?;
            return Ok(vec![(1678, packet, bytes)]);
        }
    }
    let error = |code| fail(q.shop_id, packet, code);
    let Some(grid) = cfg.boards.get(&q.shop_id).and_then(|board| {
        list(board, "items")
            .iter()
            .find(|g| n(g, "grid_i_d", 0) == q.grid_id)
    }) else {
        return Ok(error(12));
    };
    let c = context(&mut tx, uid).await?;
    if cfg.special.contains(&q.shop_id)
        || grid["goods_i_d"].as_str().is_some_and(|s| !s.is_empty())
        || cfg.info.get(&q.shop_id).is_some_and(|r| !open(r, &c.now))
    {
        return Ok(error(30));
    }
    let Some((g, key, bought)) = goods(cfg, q.shop_id, grid, &c, uid) else {
        return Ok(error(12));
    };
    let id = n(g, "item_i_d", 0);
    if q.item_id != 0 && q.item_id != id {
        return Ok(error(3));
    }
    let qty = q.buy_times;
    if qty == 0 || qty > cfg.max_buy {
        return Ok(error(493));
    }
    let limit = grid["buy_max_count"].as_i64().unwrap_or(-1);
    let Some(after) = bought.checked_add(qty) else {
        return Ok(error(494));
    };
    if limit >= 0 && i64::from(after) > limit {
        return Ok(error(494));
    }
    let mut amounts = Map::new();
    amounts.insert(id, i64::from(n(g, "item_num", 0)) * i64::from(qty));
    let (i, num) = (n(g, "add_item_i_d", 0), n(g, "add_item_num", 0));
    if i != 0 && num != 0 {
        *amounts.entry(i).or_default() += i64::from(num) * i64::from(qty);
    }
    let items = &catalog::get()?.items;
    for (id, total) in amounts.clone() {
        if items.get(&id).is_some_and(|i| i.tag == 1) && !inventory_gift(cfg, id) {
            let Some(contents) = fixed(cfg, id, &c) else {
                return Ok(error(12));
            };
            amounts.remove(&id);
            for (key, count) in contents {
                let Some(add) = total.checked_mul(count) else {
                    return Ok(error(1350));
                };
                *amounts.entry(key).or_default() += add;
            }
        }
    }
    if amounts.keys().any(|id| {
        cfg.shipped.contains(id)
            || items.get(id).is_none_or(|i| {
                matches!(i.tag, 1 | 7 | 17 | 41 | 47 | 48 | 49 | 50 | 56)
                    && !inventory_gift(cfg, *id)
            })
    }) {
        return Ok(error(30));
    }
    let Some(mut charges) = quote(cfg, g, bought, qty) else {
        return Ok(error(12));
    };
    if !charges.values().any(|p| *p > 0) && limit < 1 {
        return Ok(error(30));
    }
    let keys: Vec<_> = charges
        .keys()
        .chain(amounts.keys())
        .copied()
        .chain([id, 102, 108])
        .map(i64::from)
        .collect();
    let mut trade = Trade::load(&mut tx, uid, &keys).await?;
    let tag = items
        .get(&id)
        .ok_or_else(|| invalid("missing shop output item"))?
        .tag;
    if !g["is_repeated_in_bag"].as_bool().unwrap_or(false) || tag == 21 {
        let has = if matches!(tag, 2 | 3 | 5 | 53) {
            let rows: Vec<Vec<u8>> = sqlx::query_scalar(
                "SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND instance",
            )
            .bind(uid)
            .fetch_all(&mut *tx)
            .await?;
            let mut found = false;
            for b in rows {
                found |= seed::positive(&decode::<ItemDetail>(&b)?) == Some(id);
            }
            found
        } else {
            trade.current(id).and_then(seed::positive).is_some()
        };
        if has {
            return Ok(error(491));
        }
        if qty > 1 {
            return Ok(error(493));
        }
    }
    if let Some(price) = charges.get_mut(&102) {
        let missing = (*price - trade.balance(102)).max(0);
        *price -= missing;
        *charges.entry(108).or_default() += missing
    }
    for (k, price) in charges {
        if price > 0 {
            if let Err(code) = trade.change(k, -price) {
                return Ok(error(code));
            }
        }
    }
    let mut awarded = vec![];
    for (k, num) in amounts {
        match trade.grant_many(k, num, None) {
            Ok(items) => awarded.extend(items),
            Err(code) => return Ok(error(code)),
        }
    }
    let pack = trade.save(&mut tx, uid).await?;
    let local = c.counts.get(&key).copied().unwrap_or(0) + qty;
    sqlx::query("INSERT INTO of_native_econ_shop_counts VALUES($1,$2,$3) ON CONFLICT(uid,product) DO UPDATE SET bought=EXCLUDED.bought").bind(uid).bind(key).bind(i64::from(local)).execute(&mut *tx).await?;
    let reply = ShopBuyRsp {
        status: OK,
        shop_id: q.shop_id,
        grids: Some(view(q.shop_id, grid, g, after)),
        items: awarded,
    }
    .encode_to_vec();
    if packet != 0 {
        sqlx::query("INSERT INTO of_native_econ_shop_receipts VALUES($1,$2,$3,$4,$5)")
            .bind(uid)
            .bind(op)
            .bind(i64::from(packet))
            .bind(canonical)
            .bind(&reply)
            .execute(&mut *tx)
            .await?;
    }
    if pack.encoded_len() > crate::wire::MAX_BODY || reply.len() > crate::wire::MAX_BODY {
        return Ok(error(1350));
    }
    tx.commit().await?;
    Ok(vec![(1400, 0, pack.encode_to_vec()), (1678, packet, reply)])
}
