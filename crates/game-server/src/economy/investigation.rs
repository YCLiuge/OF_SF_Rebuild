//! Original PC investigations, shared rifts and personal supply timers.
mod catalog;
mod import;
mod intervals;
use super::{settle::Trade, Frames, Tx};
use crate::{network::Peer, proto as pb, scene::Scene, wire::Packet};
use anyhow::{Context, Result};
use catalog::cfg;
pub(crate) use catalog::load;
pub(crate) use import::Imported;
use prost::Message;
use rand::Rng;
use sqlx::PgPool;
use std::{
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};
type Notices = Vec<(u32, Vec<u32>, Vec<u8>)>;
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
async fn pay(tx: &mut Tx<'_>, uid: i64, id: u32, cost: i64, out: &mut Frames) -> Result<bool> {
    let mut wallet = Trade::load(tx, uid, &[i64::from(id)]).await?;
    if wallet.balance(id) < cost {
        return Ok(false);
    }
    wallet
        .change(id, -cost)
        .map_err(|v| anyhow::anyhow!("invalid investigation payment {v}"))?;
    let pack = wallet.save(tx, uid).await?;
    out.push((1400, 0, pack.encode_to_vec()));
    Ok(true)
}
async fn reward(
    tx: &mut Tx<'_>,
    uid: i64,
    items: &BTreeMap<u32, i64>,
    out: &mut Frames,
) -> Result<Vec<pb::ItemDetail>> {
    let ids = items.iter().map(|(&id, &n)| (id, n)).collect::<Vec<_>>();
    let (items, frames) = super::admin_rewards(tx, uid, &ids)
        .await?
        .map_err(|status| anyhow::anyhow!("invalid authored investigation award {status}"))?;
    out.extend(frames);
    Ok(items)
}
type Saved = (i64, i64, bool, bool, Vec<i64>);
fn info(area: u32, s: Saved) -> pb::PlayerExploreInfo {
    pb::PlayerExploreInfo {
        explore_id: area,
        times: s.0 as u32,
        start_time: s.1,
        is_quick_finish: s.2,
        collect_reward: s.3,
        collect_item_id: s.4.into_iter().map(|i| i as u32).collect(),
    }
}
async fn survey(tx: &mut Tx<'_>, uid: i64, r: &Packet, out: &mut Frames) -> Result<Vec<u8>> {
    let stamp = now();
    let cfg = cfg();
    if r.msg_id == 1819 {
        pb::ExploreInitReq::decode(r.body.clone())?;
        let mut view = pb::ExploreInitRsp {
            status: 1,
            ..Default::default()
        };
        let rows:Vec<(bool,i64,i64,i64,bool,bool,Vec<i64>)>=sqlx::query_as("SELECT activity,area,completed,started,quick,claimed,finds FROM of_native_explorations WHERE uid=$1").bind(uid).fetch_all(&mut **tx).await?;
        let mut history: BTreeMap<_, _> = rows
            .into_iter()
            .map(|(a, k, t, s, q, c, f)| ((a, k as u32), (t, s, q, c, f)))
            .collect();
        for (&(act, id), rule) in &cfg.areas {
            let state = history.remove(&(act, id)).unwrap_or_default();
            if !act {
                view.explore.push(info(id, state))
            } else if state.1 != 0 || (rule.opens..=rule.closes).contains(&stamp) {
                view.activity_explore.push(info(id, state));
            }
        }
        return Ok(view.encode_to_vec());
    }
    let q = pb::ExploreReq::decode(r.body.clone())?;
    let key = i64::from(q.explore_id);
    let act = q.is_activity;
    let mut state:Saved=sqlx::query_as("SELECT completed,started,quick,claimed,finds FROM of_native_explorations WHERE uid=$1 AND activity=$2 AND area=$3").bind(uid).bind(act).bind(key).fetch_optional(&mut **tx).await?.unwrap_or_default();
    let mut gains = vec![];
    let mut offer = 0;
    let mut status = 12;
    let known = cfg.areas.get(&(act, q.explore_id));
    if let Some(rule) = known {
        status = match r.msg_id {
            1821 => {
                if state.1 != 0 {
                    693
                } else if act && !(rule.opens..=rule.closes).contains(&stamp) {
                    30
                } else if act && rule.max_times > 0 && state.0 >= i64::from(rule.max_times) {
                    697
                } else if !act
                    && sqlx::query_scalar::<_, i32>(
                        "SELECT level FROM of_native_players WHERE uid=$1",
                    )
                    .bind(uid)
                    .fetch_one(&mut **tx)
                    .await?
                        < rule.need_player_level
                {
                    220
                } else if !act
                    && rule.need_item != 0
                    && Trade::load(tx, uid, &[i64::from(rule.need_item)])
                        .await?
                        .balance(rule.need_item)
                        < rule.need_item_count.max(1)
                {
                    13
                } else if sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM of_native_explorations WHERE uid=$1 AND started>0",
                )
                .bind(uid)
                .fetch_one(&mut **tx)
                .await?
                    >= cfg.max
                {
                    692
                } else {
                    state.1 = stamp;
                    state.2 = false;
                    1
                }
            }
            1823 => {
                if state.1 == 0 {
                    695
                } else if state.2 || stamp >= state.1 + rule.need_time * 1000 {
                    207
                } else if !pay(
                    tx,
                    uid,
                    rule.quick_need_item,
                    rule.quick_need_item_count,
                    out,
                )
                .await?
                {
                    13
                } else {
                    state.2 = true;
                    1
                }
            }
            1827 => {
                if state.1 == 0 {
                    695
                } else if state.2 || stamp >= state.1 + rule.need_time * 1000 {
                    3
                } else {
                    state.1 = 0;
                    state.2 = false;
                    1
                }
            }
            1825 => {
                if state.1 == 0 {
                    695
                } else if !state.2 && stamp < state.1 + rule.need_time * 1000 {
                    698
                } else {
                    let mut goods = rule.rewards.clone();
                    if !act {
                        goods.values_mut().for_each(|v| *v *= 10)
                    } else if rule.special_reward_item_i_d != 0 {
                        *goods.entry(rule.special_reward_item_i_d).or_default() += 1;
                    }
                    if goods.is_empty() {
                        12
                    } else {
                        gains = reward(tx, uid, &goods, out).await?;
                        state.1 = 0;
                        state.2 = false;
                        state.0 += 1;
                        state.4.extend(goods.keys().map(|k| i64::from(*k)));
                        state.4.sort_unstable();
                        state.4.dedup();
                        if !act {
                            offer = intervals::offer(tx, uid, Some(q.explore_id), stamp).await?;
                        }
                        1
                    }
                }
            }
            _ => {
                if state.3 {
                    207
                } else if act {
                    3
                } else if state.0 == 0
                    || rule.rewards.is_empty()
                    || rule
                        .rewards
                        .keys()
                        .any(|id| !state.4.contains(&i64::from(*id)))
                {
                    699
                } else {
                    gains = reward(
                        tx,
                        uid,
                        &rule.rewards.keys().map(|id| (*id, 5)).collect(),
                        out,
                    )
                    .await?;
                    state.3 = true;
                    1
                }
            }
        };
        if status == 1 {
            sqlx::query("INSERT INTO of_native_explorations VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(uid,activity,area) DO UPDATE SET completed=excluded.completed,started=excluded.started,quick=excluded.quick,claimed=excluded.claimed,finds=excluded.finds")
                .bind(uid).bind(act).bind(key).bind(state.0).bind(state.1).bind(state.2).bind(state.3).bind(&state.4).execute(&mut **tx).await?;
        }
    }
    let data = known.map(|_| info(q.explore_id, state));
    Ok(match r.msg_id {
        1821 | 1823 => pb::ExploreRsp {
            status,
            is_activity: act,
            explore: data,
        }
        .encode_to_vec(),
        1827 => pb::ExploreCancelRsp {
            status,
            is_activity: act,
            explore_id: q.explore_id,
            explore: data,
        }
        .encode_to_vec(),
        1825 => pb::ExploreRewardRsp {
            status,
            is_activity: act,
            explore_id: q.explore_id,
            explore: data,
            reward_item: gains,
            interval_id: offer,
        }
        .encode_to_vec(),
        _ => pb::ExploreCollectRewardRsp {
            status,
            is_activity: act,
            explore_id: q.explore_id,
            explore: data,
            reward_item: gains,
        }
        .encode_to_vec(),
    })
}
async fn supply(tx: &mut Tx<'_>, uid: i64, r: &Packet, out: &mut Frames) -> Result<Vec<u8>> {
    let stamp = now() / 1000;
    let (lo, hi) = cfg().supply;
    let (saved, created): (Option<i64>, i64) =
        sqlx::query_as("SELECT supply_next,registered_at FROM of_native_players WHERE uid=$1")
            .bind(uid)
            .fetch_one(&mut **tx)
            .await?;
    let mut when = saved.unwrap_or_else(|| created + rand::thread_rng().gen_range(lo..=hi) * 60);
    let raw = if r.msg_id == 1891 {
        pb::SupplyBoxInfoReq::decode(r.body.clone())?;
        pb::SupplyBoxInfoRsp {
            status: 1,
            next_reward_time: when,
        }
        .encode_to_vec()
    } else {
        pb::SupplyBoxRewardReq::decode(r.body.clone())?;
        let mut items = vec![];
        let mut status = 2;
        if stamp >= when {
            when = stamp + rand::thread_rng().gen_range(lo..=hi) * 60;
            items = reward(tx, uid, &[(101, 1000)].into_iter().collect(), out).await?;
            status = 1
        }
        pb::SupplyBoxRewardRsp {
            status,
            next_reward_time: when,
            items,
        }
        .encode_to_vec()
    };
    if saved != Some(when) {
        sqlx::query("UPDATE of_native_players SET supply_next=$2 WHERE uid=$1")
            .bind(uid)
            .bind(when)
            .execute(&mut **tx)
            .await?;
    }
    Ok(raw)
}
pub(crate) async fn handle(db: &PgPool, scene: &Scene, p: &Peer, r: &Packet) -> Result<()> {
    let uid = i64::from(p.player.uid);
    let mut tx = db.begin().await?;
    let mut out = vec![];
    let mut watchers = vec![];
    // A join or payout touches the captain's run and the participant's inventory.
    // Reserve the two role rows in UID order, including reciprocal joins.
    let owner = match r.msg_id {
        1835 => i64::from(pb::IntervalJoinReq::decode(r.body.clone())?.friend_id),
        1839 => i64::from(pb::IntervalRewardReq::decode(r.body.clone())?.friend_id),
        _ => uid,
    };
    let own: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT uid,epoch FROM of_native_players WHERE uid=ANY($1) ORDER BY uid FOR NO KEY UPDATE",
    )
    .bind(vec![uid, owner])
    .fetch_all(&mut *tx)
    .await?;
    anyhow::ensure!(
        own.contains(&(uid, p.player.epoch)),
        "expired personal investigation owner"
    );
    let body = match r.msg_id {
        1819..=1829 => survey(&mut tx, uid, r, &mut out).await?,
        1891 | 1893 => supply(&mut tx, uid, r, &mut out).await?,
        _ => intervals::apply(&mut tx, uid, r, &mut out, &mut watchers).await?,
    };
    tx.commit().await?;
    for (id, n, b) in out {
        p.send(id, n, b.into())?
    }
    for (id, players, bytes) in watchers {
        let bytes: prost::bytes::Bytes = bytes.into();
        for peer_id in players {
            if let Some(target) = scene.online_peer(peer_id) {
                let _ = target.send(id, 0, bytes.clone());
            }
        }
    }
    p.send(r.msg_id + 1, r.packet_id, body.into())?;
    Ok(())
}
