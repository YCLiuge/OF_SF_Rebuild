//! Two-player native gifting, including deferred offline delivery.
use super::*;
use crate::economy::payments::Receipt;
use crate::{network::Peer, proto as pb, scene::Scene, wire::Packet};
use sqlx::Row;
mod import;
pub(crate) use import::{backfill, history, panel};
struct Limits {
    maximum: i64,
    virtual_points: i64,
    goods_points: i64,
    age: i64,
    weekly: i64,
    cutoff: i64,
}
static LIMITS: OnceLock<Limits> = OnceLock::new();
pub(super) fn load(cfg: &Value) -> Result<(), sqlx::Error> {
    let setting = |key: &str| -> Result<i64, sqlx::Error> {
        list(&cfg["config"], "datas")
            .iter()
            .find(|r| r["key"] == key)
            .and_then(|r| r["values"][0].as_str())
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| invalid("missing wish list limit"))
    };
    LIMITS
        .set(Limits {
            maximum: setting("WishListsMaximumNumber")?,
            virtual_points: setting("CommodityGiftIntimacyLimitNumber")?,
            goods_points: setting("RhombicStoneGiftIntimacyLimitNumber")?,
            age: setting("CommodityGiftFriendLimitTime")?,
            weekly: setting("CommodityGiftLimitNumber")?,
            cutoff: setting("SystemRefreshTime")?,
        })
        .map_err(|_| invalid("duplicate wish list policy"))
}
fn limits() -> Result<&'static Limits, sqlx::Error> {
    LIMITS
        .get()
        .ok_or_else(|| invalid("wish list limit missing"))
}
pub(crate) async fn friendship(
    tx: &mut Tx<'_>,
    a: i64,
    b: i64,
    active: bool,
) -> Result<(), sqlx::Error> {
    let (a, b) = (a.min(b), a.max(b));
    if active {
        sqlx::query("INSERT INTO of_native_friend_since VALUES($1,$2,floor(extract(epoch FROM now()))::bigint) ON CONFLICT DO NOTHING").bind(a).bind(b).execute(&mut **tx).await?;
    } else {
        sqlx::query("DELETE FROM of_native_friend_since WHERE a=$1 AND b=$2")
            .bind(a)
            .bind(b)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}
async fn weekly(tx: &mut Tx<'_>, uid: i64) -> Result<(String, i64), sqlx::Error> {
    sqlx::query_as("WITH day AS (SELECT to_char(date_trunc('week',now() AT TIME ZONE 'Asia/Shanghai'-($2::bigint*interval '1 hour')),'YYYY-MM-DD') AS monday) SELECT monday,coalesce((SELECT sent FROM of_native_wish_weeks WHERE uid=$1 AND week=monday),0)::bigint FROM day").bind(uid).bind(limits()?.cutoff).fetch_one(&mut **tx).await
}
async fn selection(
    tx: &mut Tx<'_>,
    uid: i64,
    board: u32,
    key: u32,
) -> Result<Option<(&'static Value, &'static Value, Option<&'static Value>)>, sqlx::Error> {
    let c = rules()?;
    let (lv,now):(i32,String)=sqlx::query_as("SELECT level,to_char(now() AT TIME ZONE 'Asia/Shanghai','YYYY-MM-DD HH24:MI:SS') FROM of_native_players WHERE uid=$1").bind(uid).fetch_one(&mut **tx).await?;
    let Some(grid) = c.boards.get(&board).and_then(|b| {
        list(b, "items")
            .iter()
            .find(|r| n(r, "grid_i_d", 0) == key && r["is_gift"] == true)
    }) else {
        return Ok(None);
    };
    let info = c.info.get(&board);
    if info.is_some_and(|r| !open(r, &now)) {
        return Ok(None);
    }
    let row = c
        .pools
        .get(&n(grid, "shop_pool_i_d", 0))
        .and_then(|p| {
            list(p, "items").iter().find(|r| {
                (n(r, "min_level", 1)..=n(r, "max_level", 100)).contains(&(lv as u32))
                    && open(r, &now)
            })
        })
        .filter(|g| n(g, "item_i_d", 0) > 0);
    Ok(row.map(|g| (grid, g, info)))
}
async fn operate(
    tx: &mut Tx<'_>,
    uid: i64,
    q: pb::WishListOperateReq,
    r: &mut pb::WishListOperateRsp,
) -> Result<i32, sqlx::Error> {
    let (s, k) = (i64::from(q.shop_id), i64::from(q.grid_id));
    let old: Option<i64> = sqlx::query_scalar(
        "SELECT pool FROM of_native_wishes WHERE uid=$1 AND shop=$2 AND grid=$3 AND live",
    )
    .bind(uid)
    .bind(s)
    .bind(k)
    .fetch_optional(&mut **tx)
    .await?;
    if q.operate_type == 2 {
        let Some(pool) = old else { return Ok(1723) };
        r.pool_id = pool as u32;
        sqlx::query("UPDATE of_native_wishes SET live=false WHERE uid=$1 AND shop=$2 AND grid=$3")
            .bind(uid)
            .bind(s)
            .bind(k)
            .execute(&mut **tx)
            .await?;
        return Ok(OK);
    }
    if q.operate_type != 1 {
        return Ok(3);
    }
    let Some((g, _, _)) = selection(tx, uid, q.shop_id, q.grid_id).await? else {
        return Ok(1720);
    };
    r.pool_id = n(g, "shop_pool_i_d", 0);
    if old.is_some() {
        return Ok(1721);
    }
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM of_native_wishes WHERE uid=$1 AND live")
            .bind(uid)
            .fetch_one(&mut **tx)
            .await?;
    if count >= limits()?.maximum {
        return Ok(1722);
    }
    sqlx::query("INSERT INTO of_native_wishes VALUES($1,$2,$3,$4,floor(extract(epoch FROM now()))::bigint,true) ON CONFLICT(uid,shop,grid) DO UPDATE SET created=greatest(excluded.created,of_native_wishes.created+1),live=true,pool=excluded.pool").bind(uid).bind(s).bind(k).bind(i64::from(r.pool_id)).execute(&mut **tx).await?;
    Ok(OK)
}
async fn by_friend(
    tx: &mut Tx<'_>,
    uid: i64,
    target: u32,
) -> Result<pb::WishListByFriendIdRsp, sqlx::Error> {
    let mut r = pb::WishListByFriendIdRsp {
        status: OK,
        player_id: target,
        ..Default::default()
    };
    if target == 0 {
        return Ok(r);
    }
    let t = i64::from(target);
    if t!=uid&&!sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM of_native_friends WHERE owner=$1 AND other_uid=$2 AND status=2)").bind(uid).bind(t).fetch_one(&mut **tx).await?{r.status=780;return Ok(r)}
    r.wish_list=sqlx::query_as::<_,(i64,i64,i64,i64)>("SELECT shop,grid,pool,created FROM of_native_wishes WHERE uid=$1 AND live ORDER BY created,shop,grid").bind(t).fetch_all(&mut **tx).await?.into_iter().map(|(s,g,p,create_time)|pb::WishListInfo{shop_id:s as u32,grid_id:g as u32,pool_id:p as u32,create_time}).collect();
    r.week_send_count = weekly(tx, uid).await?.1 as u32;
    Ok(r)
}
async fn by_shop(
    tx: &mut Tx<'_>,
    scene: &Scene,
    uid: i64,
    q: pb::WishListByShopIdReq,
) -> anyhow::Result<pb::WishListByShopIdRsp> {
    let sql=format!("SELECT {},f.alias,f.tag,f.intimacy,f.background FROM of_native_friends f JOIN of_native_wishes w ON w.uid=f.other_uid AND w.live JOIN of_native_players p ON p.uid=w.uid WHERE f.owner=$1 AND f.status=2 AND w.shop=$2 AND w.grid=$3 ORDER BY p.uid",crate::social::FIELDS);
    let mut info = vec![];
    for row in sqlx::query(&sql)
        .bind(uid)
        .bind(i64::from(q.shop_id))
        .bind(i64::from(q.grid_id))
        .fetch_all(&mut **tx)
        .await?
    {
        info.push(pb::FriendBriefInfo {
            alias: row.get("alias"),
            info: Some(crate::social::brief(&row, scene, Some(uid as u32))?),
            friend_tag: row.get::<i64, _>("tag") as u32,
            friend_intimacy: row.get::<i64, _>("intimacy") as u32,
            friend_background: row.get::<i64, _>("background") as u32,
        });
    }
    Ok(pb::WishListByShopIdRsp {
        status: OK,
        info,
        week_send_count: weekly(tx, uid).await?.1 as u32,
    })
}
async fn owned(tx: &mut Tx<'_>, uid: i64, id: u32) -> Result<bool, sqlx::Error> {
    let tag = catalog::get()?
        .items
        .get(&id)
        .ok_or_else(|| invalid("unknown wished item"))?
        .tag;
    if matches!(tag, 2 | 3 | 5 | 53) {
        let items: Vec<Vec<u8>> = sqlx::query_scalar(
            "SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND instance",
        )
        .bind(uid)
        .fetch_all(&mut **tx)
        .await?;
        for raw in items {
            if decode::<pb::ItemDetail>(&raw)?
                .main_item
                .is_some_and(|m| m.item_id == id)
            {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    let b:Option<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND NOT instance AND item_key=$2").bind(uid).bind(i64::from(id)).fetch_optional(&mut **tx).await?;
    Ok(b.as_deref()
        .map(decode::<pb::ItemDetail>)
        .transpose()?
        .as_ref()
        .and_then(seed::positive)
        == Some(id))
}
async fn mail(
    tx: &mut Tx<'_>,
    uid: i64,
    title: String,
    text: &str,
    items: Vec<pb::BaseItem>,
    out: &mut Frames,
) -> Result<u32, sqlx::Error> {
    let m = gifts::letter(tx, uid, "罗塔售后部", title, text, items, false).await?;
    let id = m.mail_id;
    out.push((
        1128,
        0,
        pb::ReceiveMailNotice {
            status: OK,
            mail: Some(m),
            ..Default::default()
        }
        .encode_to_vec(),
    ));
    Ok(id)
}
async fn deliver(tx: &mut Tx<'_>, uid: i64, out: &mut Frames) -> Result<(), sqlx::Error> {
    let orders=sqlx::query("SELECT o.*,p.name,(o.closing<>'' AND to_char(now() AT TIME ZONE 'Asia/Shanghai','YYYY-MM-DD HH24:MI:SS')>o.closing) AS expired FROM of_native_wish_orders o JOIN of_native_players p ON p.uid=o.giver WHERE o.recipient=$1 AND mail=0 ORDER BY id").bind(uid).fetch_all(&mut **tx).await?;
    for o in orders {
        let item = o.get::<i64, _>("item") as u32;
        let mut replace = o.get::<bool, _>("expired");
        if !replace && o.get::<bool, _>("unique_goods") {
            replace = owned(tx, uid, item).await?;
            if !replace {
                let rows:Vec<Vec<u8>>=sqlx::query_scalar("SELECT m.payload FROM of_native_wish_orders o JOIN of_native_econ_mail m ON m.uid=o.recipient AND m.mail_id=o.mail WHERE recipient=$1 AND item=$2 AND mail>0").bind(uid).bind(i64::from(item)).fetch_all(&mut **tx).await?;
                for b in rows {
                    let m = decode::<pb::MailBriefData>(&b)?;
                    if m.mail_state != 3 && m.items.iter().any(|i| i.item_id == item) {
                        replace = true;
                        break;
                    }
                }
            }
        }
        let name: String = o.get("name");
        let units: i64 = o.get("units");
        let mut body = format!("好友 {name} 送来了心愿单商品 #{item} × {units}。");
        let rewards = if replace {
            body.push_str("商品已经下架或重复，等价货币已随信附上。");
            vec![(
                o.get::<i64, _>("replacement") as u32,
                o.get::<i64, _>("price"),
            )]
        } else {
            vec![
                (item, units),
                (
                    o.get::<i64, _>("extra") as u32,
                    o.get::<i64, _>("extra_units"),
                ),
            ]
        };
        let attachments = rewards
            .into_iter()
            .filter(|(id, n)| *id != 0 && *n > 0)
            .map(|(item_id, num)| pb::BaseItem { item_id, num })
            .collect();
        let mid = mail(
            tx,
            uid,
            format!("来自{name}的赠礼"),
            &body,
            attachments,
            out,
        )
        .await?;
        let board = o.get::<i64, _>("shop") as u32;
        sqlx::query("UPDATE of_native_wish_orders SET mail=$2 WHERE id=$1")
            .bind(o.get::<i64, _>("id"))
            .bind(i64::from(mid))
            .execute(&mut **tx)
            .await?;
        out.push((
            2688,
            0,
            pb::WishListBuyNotice {
                status: OK,
                shop_id: board,
                grids: Some(pb::ShopGrid {
                    id: board,
                    grid_id: o.get::<i64, _>("grid") as u32,
                    pool_id: o.get::<i64, _>("pool") as u32,
                    ..Default::default()
                }),
            }
            .encode_to_vec(),
        ));
    }
    Ok(())
}
pub(crate) async fn login(db: &PgPool, p: &Peer) -> Result<Frames, sqlx::Error> {
    let mut tx = db.begin().await?;
    let uid = i64::from(p.player.uid);
    operation_session(&mut tx, uid, p.player.epoch).await?;
    let mut out = vec![];
    deliver(&mut tx, uid, &mut out).await?;
    tx.commit().await?;
    Ok(out)
}
async fn buy(
    tx: &mut Tx<'_>,
    uid: i64,
    t: i64,
    w: pb::WishListInfo,
    r: &mut pb::WishListBuyRsp,
    out: &mut Frames,
) -> Result<i32, sqlx::Error> {
    if t == uid || t == 0 {
        return Ok(3);
    }
    let points:Option<i64>=sqlx::query_scalar("SELECT a.intimacy FROM of_native_friends a JOIN of_native_friends b ON b.owner=a.other_uid AND b.other_uid=a.owner WHERE a.owner=$1 AND a.other_uid=$2 AND a.status=2 AND b.status=2").bind(uid).bind(t).fetch_optional(&mut **tx).await?;
    let Some(points) = points else { return Ok(780) };
    let (s, g) = (i64::from(w.shop_id), i64::from(w.grid_id));
    if w.create_time != 0 {
        let paid:Option<(i64,i64)>=sqlx::query_as("SELECT pool,count_at_send FROM of_native_wish_orders WHERE giver=$1 AND recipient=$2 AND shop=$3 AND grid=$4 AND created=$5").bind(uid).bind(t).bind(s).bind(g).bind(w.create_time).fetch_optional(&mut **tx).await?;
        if let Some((_, n)) =
            paid.filter(|(pool, _)| w.pool_id == 0 || i64::from(w.pool_id) == *pool)
        {
            r.week_send_count = n as u32;
            return Ok(OK);
        }
    }
    let wished: Option<(i64, i64)> = sqlx::query_as(
        "SELECT pool,created FROM of_native_wishes WHERE uid=$1 AND shop=$2 AND grid=$3 AND live",
    )
    .bind(t)
    .bind(s)
    .bind(g)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((pool, created)) =
        wished.filter(|(_, stamp)| w.create_time == 0 || w.create_time == *stamp)
    else {
        return Ok(1723);
    };
    if w.pool_id != 0 && i64::from(w.pool_id) != pool {
        return Ok(1720);
    }
    let Some((grid, goods, board)) = selection(tx, t, w.shop_id, w.grid_id)
        .await?
        .filter(|(g, _, _)| i64::from(n(g, "shop_pool_i_d", 0)) == pool)
    else {
        return Ok(1720);
    };
    let virtual_goods =
        grid["goods_i_d"].as_str().is_some_and(|v| !v.is_empty()) || n(grid, "goods_i_d", 0) != 0;
    if points
        < (if virtual_goods {
            limits()?.virtual_points
        } else {
            limits()?.goods_points
        })
    {
        return Ok(1724);
    }
    let age:Option<i64>=sqlx::query_scalar("SELECT floor(extract(epoch FROM now()))::bigint-since FROM of_native_friend_since WHERE a=$1 AND b=$2").bind(uid.min(t)).bind(uid.max(t)).fetch_optional(&mut **tx).await?;
    if age.is_some_and(|elapsed| elapsed < limits().expect("loaded").age * 86400) {
        return Ok(1725);
    }
    let [price_row] = list(goods, "shop_currency_item") else {
        return Ok(12);
    };
    let mut price = i64::from(n(price_row, "wishlist_price", 0));
    if price == 0 {
        price = i64::from(n(price_row, "price", 0))
    }
    let item = n(goods, "item_i_d", 0);
    let units = n(goods, "item_num", 0);
    if price == 0 || units == 0 {
        return Ok(12);
    }
    let (week, mut used) = weekly(tx, uid).await?;
    let replacement = if virtual_goods {
        if price % 10 != 0 {
            return Ok(12);
        }
        price /= 10;
        108i64
    } else {
        if n(price_row, "currency_i_d", 0) != 108 {
            return Ok(12);
        }
        if used >= limits()?.weekly {
            return Ok(1751);
        }
        match crate::economy::payments::pay(tx, uid, &Map::from([(108, price)])).await? {
            Ok(pack) => out.push((1400, 0, pack.encode_to_vec())),
            Err(code) => return Ok(code),
        }
        used += 1;
        sqlx::query("INSERT INTO of_native_wish_weeks VALUES($1,$2,$3) ON CONFLICT(uid) DO UPDATE SET week=excluded.week,sent=excluded.sent").bind(uid).bind(&week).bind(used).execute(&mut **tx).await?;
        102
    };
    let deadline = [
        goods.get("closing_time"),
        board.and_then(|b| b.get("closing_time")),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .filter(|s| !s.is_empty())
    .min()
    .unwrap_or("");
    sqlx::query("INSERT INTO of_native_wish_orders(giver,recipient,shop,grid,pool,created,item,units,extra,extra_units,replacement,price,unique_goods,closing,sent,count_at_send) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,floor(extract(epoch FROM now()))::bigint,$15)")
        .bind(uid).bind(t).bind(s).bind(g).bind(pool).bind(created).bind(i64::from(item)).bind(i64::from(units)).bind(i64::from(n(goods,"add_item_i_d",0))).bind(i64::from(n(goods,"add_item_num",0))).bind(replacement).bind(price).bind(goods["is_repeated_in_bag"]!=true).bind(deadline).bind(used).execute(&mut **tx).await?;
    sqlx::query("UPDATE of_native_wishes SET live=false WHERE uid=$1 AND shop=$2 AND grid=$3")
        .bind(t)
        .bind(s)
        .bind(g)
        .execute(&mut **tx)
        .await?;
    let name: String = sqlx::query_scalar("SELECT name FROM of_native_players WHERE uid=$1")
        .bind(t)
        .fetch_one(&mut **tx)
        .await?;
    mail(
        tx,
        uid,
        "ROTA速达".into(),
        &format!("已为好友 {name} 寄出心愿单商品 #{item}。"),
        vec![],
        out,
    )
    .await?;
    r.week_send_count = used as u32;
    Ok(OK)
}
pub(crate) async fn handle(
    db: &PgPool,
    scene: &Scene,
    p: &Peer,
    q: &Packet,
) -> anyhow::Result<Frames> {
    let uid = i64::from(p.player.uid);
    let mut tx = db.begin().await?;
    let buy_req = if q.msg_id == 2689 {
        Some(decode::<pb::WishListBuyReq>(&q.body)?)
    } else {
        None
    };
    if let Some(r) = buy_req {
        sqlx::query(
            "SELECT uid FROM of_native_players WHERE uid=ANY($1) ORDER BY uid FOR NO KEY UPDATE",
        )
        .bind(vec![uid, i64::from(r.player_id)])
        .fetch_all(&mut *tx)
        .await?;
    }
    let session = operation_session(&mut tx, uid, p.player.epoch).await?;
    let receipt = Receipt::new(uid, session, q);
    let mutation = matches!(q.msg_id, 2681 | 2689);
    if mutation {
        if let Some(b) = receipt.prior(&mut tx).await? {
            tx.commit().await?;
            return Ok(vec![(q.msg_id + 1, q.packet_id, b)]);
        }
    }
    let mut out = vec![];
    let mut target = vec![];
    let mut receiver = None;
    let (status, b) = match q.msg_id {
        2681 => {
            let v = decode::<pb::WishListOperateReq>(&q.body)?;
            let mut r = pb::WishListOperateRsp {
                operate_type: v.operate_type,
                shop_id: v.shop_id,
                grid_id: v.grid_id,
                ..Default::default()
            };
            r.status = operate(&mut tx, uid, v, &mut r).await?;
            (r.status, r.encode_to_vec())
        }
        2685 => {
            let r = by_friend(
                &mut tx,
                uid,
                decode::<pb::WishListByFriendIdReq>(&q.body)?.player_id,
            )
            .await?;
            (r.status, r.encode_to_vec())
        }
        2683 => {
            let r = by_shop(&mut tx, scene, uid, decode(&q.body)?).await?;
            (r.status, r.encode_to_vec())
        }
        2689 => {
            let v = buy_req.expect("decoded wish buy");
            let mut r = pb::WishListBuyRsp {
                player_id: v.player_id,
                info: Some(v.info.unwrap_or_default()),
                ..Default::default()
            };
            r.status = buy(
                &mut tx,
                uid,
                i64::from(v.player_id),
                v.info.unwrap_or_default(),
                &mut r,
                &mut out,
            )
            .await?;
            if r.status == OK {
                receiver = scene.online_peer(v.player_id);
                if receiver.is_some() {
                    deliver(&mut tx, i64::from(v.player_id), &mut target).await?;
                }
            }
            (r.status, r.encode_to_vec())
        }
        _ => anyhow::bail!("unknown wish list operation"),
    };
    if status == OK {
        if mutation {
            receipt.save(&mut tx, &b).await?;
        }
        tx.commit().await?;
        // A recipient can enter the scene while an offline order is committing.
        if receiver.is_none() {
            if let Some(peer) = buy_req.and_then(|b| scene.online_peer(b.player_id)) {
                target = login(db, &peer).await?;
                receiver = Some(peer);
            }
        }
        if let Some(peer) = receiver {
            for (id, seq, raw) in target {
                let _ = peer.send(id, seq, raw.into());
            }
        }
    } else {
        tx.rollback().await?;
        out.clear();
    }
    out.push((q.msg_id + 1, q.packet_id, b));
    Ok(out)
}
