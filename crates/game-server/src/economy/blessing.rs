use super::{decode, invalid, operation_session, settle::Trade, Frames, Tx};
use crate::{management::calendar, proto as pb};
use prost::Message;
use serde::Deserialize;
use sqlx::{Acquire, PgPool};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::OnceLock,
};

#[derive(Deserialize)]
struct Node {
    box_i_d: u32,
    #[serde(default)]
    relate_box_i_d: u32,
    item_i_d: u32,
    item_count: i64,
    reward_item_i_d: u32,
    reward_item_count: i64,
}
#[derive(Deserialize)]
struct Layout {
    i_d: u32,
    blessing_tree_info_group_info: Vec<Node>,
}
#[derive(Deserialize)]
struct Rows {
    datas: Vec<Layout>,
}
#[derive(Deserialize)]
struct File {
    blessing_tree_info: Rows,
}
type Layouts = BTreeMap<u32, BTreeMap<u32, Node>>;
static TREES: OnceLock<Layouts> = OnceLock::new();
pub(super) fn load(path: &Path) -> Result<(), sqlx::Error> {
    if TREES.get().is_some() {
        return Ok(());
    }
    let f: File = serde_json::from_slice(&std::fs::read(path.join("data/BlessingTree.json"))?)
        .map_err(|e| invalid(&e.to_string()))?;
    let trees = f
        .blessing_tree_info
        .datas
        .into_iter()
        .map(|r| {
            (
                r.i_d,
                r.blessing_tree_info_group_info
                    .into_iter()
                    .map(|n| (n.box_i_d, n))
                    .collect(),
            )
        })
        .collect();
    let _ = TREES.set(trees);
    Ok(())
}
pub(crate) async fn login(db: &PgPool, uid: i64) -> Result<pb::BlessTreeNotice, sqlx::Error> {
    let mut all = HashMap::new();
    let cfg = calendar::policy();
    let now = calendar::now();
    let mut cycles = BTreeMap::new();
    for id in TREES
        .get()
        .ok_or_else(|| invalid("blessing data missing"))?
        .keys()
    {
        cycles.insert(
            *id,
            calendar::tree_period(*id, &cfg, now).map_or(0, |r| r.2),
        );
        all.insert(*id, pb::PlayerBlessTreeInfo::default());
    }
    let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT tree,cycle,node FROM of_native_bless_nodes WHERE uid=$1 ORDER BY seq",
    )
    .bind(uid)
    .fetch_all(db)
    .await?;
    for (tree, cycle, node) in rows {
        let id = tree as u32;
        if cycles.get(&id) == Some(&cycle) {
            if let Some(r) = all.get_mut(&id) {
                r.tree_ids.push(node as u32);
            }
        }
    }
    Ok(pb::BlessTreeNotice {
        status: 1,
        trees: all,
    })
}
async fn unlock(
    tx: &mut Tx<'_>,
    uid: i64,
    tree: u32,
    node: u32,
    period: Option<(i64, i64, i64, bool)>,
    now: i64,
) -> Result<(i32, Vec<pb::ItemDetail>, Frames), sqlx::Error> {
    let Some(model) = TREES
        .get()
        .and_then(|v| v.get(&tree))
        .and_then(|v| v.get(&node))
    else {
        return Ok((12, vec![], vec![]));
    };
    let Some((s, e, cycle, enabled)) = period else {
        return Ok((12, vec![], vec![]));
    };
    let claims:Vec<i64>=sqlx::query_scalar("SELECT node FROM of_native_bless_nodes WHERE uid=$1 AND tree=$2 AND cycle=$3 AND node=ANY($4)")
        .bind(uid).bind(i64::from(tree)).bind(cycle).bind(vec![i64::from(node),i64::from(model.relate_box_i_d)]).fetch_all(&mut **tx).await?;
    if claims.contains(&i64::from(node)) {
        return Ok((1680, vec![], vec![]));
    }
    if !enabled || !(s..=e).contains(&now) {
        return Ok((310, vec![], vec![]));
    }
    if model.relate_box_i_d != 0 && !claims.contains(&i64::from(model.relate_box_i_d)) {
        return Ok((1681, vec![], vec![]));
    }
    let mut save = tx.begin().await?;
    let mut stock = Trade::load(&mut save, uid, &[i64::from(model.item_i_d)]).await?;
    if stock.balance(model.item_i_d) < model.item_count
        || stock.change(model.item_i_d, -model.item_count).is_err()
    {
        return Ok((13, vec![], vec![]));
    }
    let spent = stock.save(&mut save, uid).await?;
    let (items, mut notices) = match super::code_rewards(
        &mut save,
        uid,
        &[(model.reward_item_i_d, model.reward_item_count)],
    )
    .await?
    {
        Ok(output) => output,
        Err(_) => return Ok((12, vec![], vec![])),
    };
    if model.reward_item_i_d != model.item_i_d {
        if let Some(pack) = notices.iter_mut().find(|f| f.0 == 1400) {
            let mut update: pb::PackNotice = decode(&pack.2)?;
            update.items.extend(spent.items);
            pack.2 = update.encode_to_vec()
        } else {
            notices.push((1400, 0, spent.encode_to_vec()))
        }
    }
    sqlx::query("INSERT INTO of_native_bless_nodes(uid,tree,cycle,node) VALUES($1,$2,$3,$4)")
        .bind(uid)
        .bind(i64::from(tree))
        .bind(cycle)
        .bind(i64::from(node))
        .execute(&mut *save)
        .await?;
    save.commit().await?;
    Ok((1, items, notices))
}
pub(super) async fn handle(
    db: &PgPool,
    uid: i64,
    epoch: &str,
    msg: u32,
    packet: u32,
    body: &[u8],
) -> Result<Frames, sqlx::Error> {
    let mut tx = db.begin().await?;
    let session = operation_session(
        &mut tx,
        uid,
        epoch.parse().map_err(|_| invalid("blessing session"))?,
    )
    .await?;
    let (tree, node) = if msg == 2585 {
        (decode::<pb::BlessTreeReq>(body)?.def_id, 0)
    } else {
        let q: pb::BlessTreeUnlockReq = decode(body)?;
        (q.def_id, q.tree_id)
    };
    let now = calendar::now();
    let period = calendar::tree_period(tree, &calendar::policy(), now);
    if msg == 2585 {
        let nodes = if period.is_some() {
            Some(pb::PlayerBlessTreeInfo{tree_ids:sqlx::query_scalar::<_,i64>("SELECT node FROM of_native_bless_nodes WHERE uid=$1 AND tree=$2 AND cycle=$3 ORDER BY seq")
            .bind(uid).bind(i64::from(tree)).bind(period.unwrap().2).fetch_all(&mut *tx).await?.into_iter().map(|v|v as u32).collect()})
        } else {
            None
        };
        let bytes = pb::BlessTreeRsp {
            status: if nodes.is_some() { 1 } else { 12 },
            def_id: tree,
            tress: nodes,
        }
        .encode_to_vec();
        tx.commit().await?;
        return Ok(vec![(2586, packet, bytes)]);
    }
    if packet != 0 {
        let cached:Option<Vec<u8>>=sqlx::query_scalar("SELECT response FROM of_native_bless_receipts WHERE uid=$1 AND session=$2 AND packet=$3 AND tree=$4 AND node=$5")
            .bind(uid).bind(session).bind(i64::from(packet)).bind(i64::from(tree)).bind(i64::from(node)).fetch_optional(&mut *tx).await?;
        if let Some(bytes) = cached {
            tx.commit().await?;
            return Ok(vec![(2588, packet, bytes)]);
        }
    }
    let (status, rewards, mut frames) = unlock(&mut tx, uid, tree, node, period, now).await?;
    let bytes = pb::BlessTreeUnlockRsp {
        status,
        def_id: tree,
        tree_id: node,
        rewards,
    }
    .encode_to_vec();
    if status == 1 && packet != 0 {
        sqlx::query("INSERT INTO of_native_bless_receipts VALUES($1,$2,$3,$4,$5,$6)")
            .bind(uid)
            .bind(session)
            .bind(i64::from(packet))
            .bind(i64::from(tree))
            .bind(i64::from(node))
            .bind(&bytes)
            .execute(&mut *tx)
            .await?;
    }
    frames.push((2588, packet, bytes));
    tx.commit().await?;
    Ok(frames)
}
