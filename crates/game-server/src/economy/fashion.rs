use super::{
    banners::{self, Banner, Edition},
    decode, equipment, invalid, settle, Frames, Tx, OK,
};
use crate::proto::{GachaInfo, GachaRsp, OptionalUpPoolItemReq, OptionalUpPoolItemRsp};
use prost::Message;
use rand::{rngs::OsRng, Rng};
use std::collections::{BTreeMap as Map, BTreeSet as Set};

const OUTFIT: u32 = 40004;
const BASIC: [u32; 13] = [
    1101401, 1101402, 1101404, 1102401, 1103401, 1201401, 1201403, 1202401, 1302401, 1303401,
    1401401, 1402401, 1403401,
];
#[derive(Default, Copy, Clone)]
pub(super) struct Wish {
    group: u32,
    id: u32,
    misses: u32,
}
fn in_window(edition: Edition, group: u32, item: u32, now: &str) -> Result<bool, sqlx::Error> {
    let options = &banners::get()?.windows[usize::from(edition.steam())];
    Ok(options
        .get(&group)
        .and_then(|m| m.get(&item))
        .is_some_and(|w| {
            w[0].as_deref().unwrap_or("") <= now && now <= w[1].as_deref().unwrap_or("9999")
        }))
}
async fn current(
    tx: &mut Tx<'_>,
    uid: i64,
    edition: Edition,
) -> Result<(Wish, String), sqlx::Error> {
    let (now,group,id,misses):(String,Option<i64>,Option<i64>,Option<i32>)=sqlx::query_as("SELECT to_char(transaction_timestamp() AT TIME ZONE 'Asia/Shanghai','YYYY-MM-DD HH24:MI:SS'),w.reward_group,w.item,w.misses FROM (SELECT 1) x LEFT JOIN of_native_econ_fashion_wishes w ON w.uid=$1").bind(uid).fetch_one(&mut **tx).await?;
    let mut wish = Wish::default();
    if let (Some(g), Some(id), Some(m)) = (group, id, misses) {
        if in_window(edition, g as u32, id as u32, &now)? {
            wish = Wish {
                group: g as u32,
                id: id as u32,
                misses: m as u32,
            }
        }
    }
    Ok((wish, now))
}
fn rate(wish: Wish) -> Result<u32, sqlx::Error> {
    let [base, step] = equipment::get()?.wish;
    Ok((base + step.saturating_mul(wish.misses)).min(100))
}
fn info(n: i64, w: Wish) -> Result<GachaInfo, sqlx::Error> {
    Ok(GachaInfo {
        gacha_id: 4000,
        gacha_times: n as u32,
        choose_pool_id: w.group,
        optional_up_item: w.id,
        optional_value: if w.id == 0 { 0 } else { rate(w)? },
        ..Default::default()
    })
}
pub(super) async fn list(
    tx: &mut Tx<'_>,
    uid: i64,
    edition: Edition,
    n: i64,
) -> Result<GachaInfo, sqlx::Error> {
    info(n, current(tx, uid, edition).await?.0)
}
pub(super) async fn select(
    tx: &mut Tx<'_>,
    uid: i64,
    edition: Edition,
    n: i64,
    packet: u32,
    raw: &[u8],
    enabled: bool,
) -> Result<Frames, sqlx::Error> {
    let q: OptionalUpPoolItemReq = decode(raw)?;
    let mut response = OptionalUpPoolItemRsp {
        status: 3,
        info: None,
    };
    if enabled && q.gacha_id == 4000 {
        let (old, now) = current(tx, uid, edition).await?;
        let changed = if q.item_id == 0 && (q.poo_id == 0 || q.poo_id == old.group) {
            sqlx::query("DELETE FROM of_native_econ_fashion_wishes WHERE uid=$1")
                .bind(uid)
                .execute(&mut **tx)
                .await?;
            true
        } else if in_window(edition, q.poo_id, q.item_id, &now)? {
            sqlx::query("INSERT INTO of_native_econ_fashion_wishes VALUES($1,$2,$3,0) ON CONFLICT(uid) DO UPDATE SET reward_group=EXCLUDED.reward_group,item=EXCLUDED.item,misses=0 WHERE (of_native_econ_fashion_wishes.reward_group,of_native_econ_fashion_wishes.item)<>(EXCLUDED.reward_group,EXCLUDED.item)")
                .bind(uid).bind(i64::from(q.poo_id)).bind(i64::from(q.item_id)).execute(&mut **tx).await?;
            true
        } else {
            false
        };
        if changed {
            response.status = OK;
            response.info = Some(list(tx, uid, edition, n).await?);
        }
    }
    Ok(vec![(2208, packet, response.encode_to_vec())])
}
fn outcomes(
    b: &Banner,
    edition: Edition,
    owned: &Set<u32>,
    wish: Wish,
) -> Result<Vec<u32>, sqlx::Error> {
    let catalog = banners::get()?;
    let families = &equipment::get()?.families;
    let mut allowed: Set<&str> = BASIC
        .iter()
        .chain(owned.iter())
        .filter_map(|id| families.get(id).map(String::as_str))
        .collect();
    for group in [40002, 40003] {
        for id in catalog.windows[0][&group].keys() {
            if let Some(family) = families.get(id) {
                allowed.insert(family);
            }
        }
    }
    let source = catalog.groups(edition);
    let mut groups = Map::new();
    for id in 40000..=OUTFIT {
        let items: Vec<u32> = source
            .get(&id)
            .ok_or_else(|| invalid("missing fashion group"))?
            .iter()
            .copied()
            .filter(|t| {
                !matches!(id, 40002 | 40003)
                    || families
                        .get(t)
                        .is_some_and(|f| allowed.contains(f.as_str()))
            })
            .collect();
        if items.is_empty() {
            return Err(invalid("empty eligible fashion group"));
        }
        groups.insert(id, items);
    }
    let choice = |v: &Vec<u32>| v[OsRng.gen_range(0..v.len())];
    let mut items = vec![];
    for _ in 0..10 {
        let mut roll = OsRng.gen_range(0..10_000);
        let group = b
            .weights
            .iter()
            .find_map(|&(id, w)| {
                if roll < w {
                    Some(id)
                } else {
                    roll -= w;
                    None
                }
            })
            .ok_or_else(|| invalid("bad fashion weights"))?;
        items.push(choice(&groups[&group]));
    }
    let outfits = &groups[&OUTFIT];
    if !items.iter().any(|i| outfits.contains(i)) {
        items[9] = choice(outfits);
    }
    if wish.id != 0 && !items.contains(&wish.id) && OsRng.gen_range(0..100) < rate(wish)? {
        let locked = if !outfits.contains(&wish.id)
            && items.iter().filter(|i| outfits.contains(i)).count() == 1
        {
            items.iter().position(|i| outfits.contains(i))
        } else {
            None
        };
        let choices: Vec<_> = (0..10).filter(|i| Some(*i) != locked).collect();
        items[choices[OsRng.gen_range(0..choices.len())]] = wish.id;
    }
    Ok(items)
}
pub(super) async fn draw(
    tx: &mut Tx<'_>,
    uid: i64,
    epoch: i64,
    packet: u32,
    b: &Banner,
    edition: Edition,
    n: i64,
    single: bool,
) -> Result<Frames, sqlx::Error> {
    let fail = |status| {
        vec![(
            1446,
            packet,
            GachaRsp {
                status,
                ..Default::default()
            }
            .encode_to_vec(),
        )]
    };
    let (count, ticket, charge) = b.methods[1];
    if single || count != 10 {
        return Ok(fail(3));
    }
    let (mut wish, _) = current(tx, uid, edition).await?;
    let mut owned = settle::owned(tx, uid).await?;
    let items = outcomes(b, edition, &owned, wish)?;
    let keys: Vec<i64> = items
        .iter()
        .chain(std::iter::once(&ticket))
        .copied()
        .map(i64::from)
        .collect();
    let mut trade = settle::Trade::load(tx, uid, &keys).await?;
    if let Err(status) = trade.change(ticket, -charge) {
        return Ok(fail(status));
    }
    let mut awards = vec![];
    for &id in &items {
        let mut d = match trade.grant(id, None) {
            Ok(d) => d,
            Err(status) => return Ok(fail(status)),
        };
        d.main_item
            .as_mut()
            .ok_or_else(|| invalid("fashion award missing native data"))?
            .is_new = owned.insert(id);
        awards.push(d);
    }
    let pack = trade.save(tx, uid).await?;
    if wish.id != 0 {
        wish.misses = if items.contains(&wish.id) {
            0
        } else {
            (wish.misses + 1).min(100)
        };
        sqlx::query("UPDATE of_native_econ_fashion_wishes SET misses=$2 WHERE uid=$1")
            .bind(uid)
            .bind(wish.misses as i32)
            .execute(&mut **tx)
            .await?;
    }
    let ids: Vec<i64> = items.iter().copied().map(i64::from).collect();
    let payload: Vec<_> = awards.iter().map(Message::encode_to_vec).collect();
    sqlx::query("INSERT INTO of_native_econ_recruit_log(uid,pool,seq,item,at,detail,source_origin) SELECT $1,4000,$2+ord,id,floor(extract(epoch FROM transaction_timestamp()))::bigint,raw,'draw' FROM unnest($3::bigint[],$4::bytea[]) WITH ORDINALITY AS v(id,raw,ord)").bind(uid).bind(n).bind(ids).bind(payload).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO of_native_econ_recruit(uid,pool,pulls) VALUES($1,4000,$2) ON CONFLICT(uid,pool) DO UPDATE SET pulls=EXCLUDED.pulls").bind(uid).bind(n+10).execute(&mut **tx).await?;
    let reply = GachaRsp {
        status: OK,
        info: Some(info(n + 10, wish)?),
        items: awards,
    }
    .encode_to_vec();
    if packet != 0 {
        sqlx::query("INSERT INTO of_native_econ_recruit_receipts(uid,epoch,packet,pool,single,reply) VALUES($1,$2,$3,4000,false,$4)").bind(uid).bind(epoch).bind(i64::from(packet)).bind(&reply).execute(&mut **tx).await?;
    }
    Ok(vec![(1400, 0, pack.encode_to_vec()), (1446, packet, reply)])
}
