use super::*;
use rand::seq::IteratorRandom;
// owner, creation token, interval template, finish time, source area, captain claim.
type Run = (i64, i64, i64, i64, i64, bool);
async fn current(tx: &mut Tx<'_>, uid: i64) -> Result<Option<Run>> {
    Ok(sqlx::query_as("SELECT owner,created,kind,finish,area,claimed FROM of_native_interval_runs WHERE owner=$1 AND NOT claimed").bind(uid).fetch_optional(&mut **tx).await?)
}
async fn entry(tx: &mut Tx<'_>, owner: i64, key: &str) -> Result<Option<Run>> {
    if key.is_empty() || key.len() > 18 || !key.bytes().all(|c| c.is_ascii_digit()) {
        return Ok(None);
    }
    Ok(sqlx::query_as("SELECT owner,created,kind,finish,area,claimed FROM of_native_interval_runs WHERE owner=$1 AND created=$2").bind(owner).bind(key.parse::<i64>()?).fetch_optional(&mut **tx).await?)
}
async fn open_offer(tx: &mut Tx<'_>, uid: i64, stamp: i64) -> Result<Option<(i64, i64, i64)>> {
    Ok(sqlx::query_as(
        "SELECT kind,expires,area FROM of_native_interval_offers WHERE uid=$1 AND expires>$2",
    )
    .bind(uid)
    .bind(stamp)
    .fetch_optional(&mut **tx)
    .await?)
}
pub(super) async fn offer(tx: &mut Tx<'_>, uid: i64, area: Option<u32>, stamp: i64) -> Result<u32> {
    if current(tx, uid).await?.is_some() || open_offer(tx, uid, stamp).await?.is_some() {
        return Ok(0);
    }
    let id = if area.is_some() {
        *cfg()
            .intervals
            .keys()
            .choose(&mut rand::thread_rng())
            .context("empty rift catalog")?
    } else {
        101
    };
    let rule = cfg()
        .intervals
        .get(&id)
        .context("unknown national intro rift")?;
    let area = area
        .or_else(|| cfg().areas.keys().find_map(|(a, k)| (!a).then_some(*k)))
        .context("empty investigation areas")?;
    sqlx::query("INSERT INTO of_native_interval_offers VALUES($1,$2,$3,$4) ON CONFLICT(uid) DO UPDATE SET kind=excluded.kind,expires=excluded.expires,area=excluded.area")
        .bind(uid).bind(i64::from(id)).bind(stamp+rule.retention_time*1000).bind(i64::from(area)).execute(&mut **tx).await?;
    sqlx::query(
        "UPDATE of_native_players SET interval_offered=true WHERE uid=$1 AND NOT interval_offered",
    )
    .bind(uid)
    .execute(&mut **tx)
    .await?;
    Ok(id)
}
async fn views(tx: &mut Tx<'_>, rows: &[Run]) -> Result<Vec<pb::IntervalInfo>> {
    if rows.is_empty() {
        return Ok(vec![]);
    }
    let owners: Vec<i64> = rows.iter().map(|r| r.0).collect();
    let tokens: Vec<i64> = rows.iter().map(|r| r.1).collect();
    let indexes: BTreeMap<_, _> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| ((r.0, r.1), i))
        .collect();
    let mut result: Vec<_> = rows
        .iter()
        .map(|&(uid, created, k, finish, _, _)| pb::IntervalInfo {
            player_id: uid as u32,
            create_time: created,
            interval_id: k as u32,
            finish_time: finish,
            member: vec![],
        })
        .collect();
    let members:Vec<(i64,i64,i64,i64,bool,String,i64)>=sqlx::query_as("WITH keys AS (SELECT * FROM unnest($1::bigint[],$2::bigint[]) AS k(o,c)), members AS (
        SELECT r.owner,r.created,r.owner AS uid,r.created AS joined,r.claimed,true AS captain FROM keys k JOIN of_native_interval_runs r ON (r.owner,r.created)=(k.o,k.c)
        UNION ALL SELECT m.owner,m.created,m.uid,m.joined,m.claimed,false FROM keys k JOIN of_native_interval_members m ON (m.owner,m.created)=(k.o,k.c))
        SELECT m.owner,m.created,m.uid,m.joined,m.claimed,p.name,p.head::bigint FROM members m JOIN of_native_players p ON p.uid=m.uid ORDER BY m.captain DESC,m.joined,m.uid")
        .bind(owners).bind(tokens).fetch_all(&mut **tx).await?;
    for (owner, c, uid, joined, claimed, name, head) in members {
        result[indexes[&(owner, c)]]
            .member
            .push(pb::FriendIntervalInfo {
                player_id: uid as u32,
                nick_name: name,
                head: head as u32,
                join_time: joined,
                is_reward: claimed,
            });
    }
    Ok(result)
}
async fn changed(tx: &mut Tx<'_>, r: &Run, finish: i64, notify: &mut Notices) -> Result<()> {
    sqlx::query("UPDATE of_native_interval_runs SET finish=$3 WHERE owner=$1 AND created=$2")
        .bind(r.0)
        .bind(r.1)
        .bind(finish)
        .execute(&mut **tx)
        .await?;
    let owners: Vec<i64> = sqlx::query_scalar(
        "SELECT uid FROM of_native_interval_members WHERE owner=$1 AND created=$2",
    )
    .bind(r.0)
    .bind(r.1)
    .fetch_all(&mut **tx)
    .await?;
    let body = pb::IntervalChangeNotice {
        status: 1,
        player_id: r.0 as u32,
        interval_id: r.2 as u32,
        finish_time: finish,
    };
    notify.push((
        1832,
        std::iter::once(r.0 as u32)
            .chain(owners.into_iter().map(|u| u as u32))
            .collect(),
        body.encode_to_vec(),
    ));
    Ok(())
}
pub(super) async fn apply(
    tx: &mut Tx<'_>,
    uid: i64,
    r: &Packet,
    out: &mut Frames,
    notify: &mut Notices,
) -> Result<Vec<u8>> {
    let at = now();
    let body = match r.msg_id {
        1843 => {
            pb::SelfIntervalInitReq::decode(r.body.clone())?;
            let mut v = pb::SelfIntervalInitRsp {
                status: 1,
                ..Default::default()
            };
            if let Some(run) = current(tx, uid).await? {
                v.is_start = true;
                v.interval_id = run.2 as u32;
                v.end_time = run.3;
                v.interval = views(tx, &[run]).await?.pop();
            } else {
                let seen: bool = sqlx::query_scalar(
                    "SELECT interval_offered FROM of_native_players WHERE uid=$1",
                )
                .bind(uid)
                .fetch_one(&mut **tx)
                .await?;
                if !seen {
                    offer(tx, uid, None, at).await?;
                }
                if let Some((k, e, _)) = open_offer(tx, uid, at).await? {
                    v.interval_id = k as u32;
                    v.end_time = e;
                }
            }
            v.encode_to_vec()
        }
        1841 => {
            pb::FriendIntervalInitReq::decode(r.body.clone())?;
            let joined:Vec<Run>=sqlx::query_as("SELECT r.owner,r.created,r.kind,r.finish,r.area,r.claimed FROM of_native_interval_members m JOIN of_native_interval_runs r USING(owner,created) WHERE m.uid=$1 AND NOT m.claimed ORDER BY r.created DESC,r.owner").bind(uid).fetch_all(&mut **tx).await?;
            let friends:Vec<Run>=sqlx::query_as("SELECT r.owner,r.created,r.kind,r.finish,r.area,r.claimed FROM of_native_friends f JOIN of_native_interval_runs r ON r.owner=f.other_uid AND NOT r.claimed WHERE f.owner=$1 AND f.status=2 AND r.finish>$2 AND NOT EXISTS(SELECT FROM of_native_interval_members m WHERE m.uid=$1 AND (m.owner,m.created)=(r.owner,r.created) AND NOT m.claimed) ORDER BY r.owner").bind(uid).bind(at).fetch_all(&mut **tx).await?;
            let n = joined.len();
            let mut all = joined;
            all.extend(friends);
            let mut join_infos = views(tx, &all).await?;
            let friend_infos = join_infos.split_off(n);
            pb::FriendIntervalInitRsp {
                status: 1,
                join_infos,
                friend_infos,
            }
            .encode_to_vec()
        }
        1833 => {
            pb::IntervalStartReq::decode(r.body.clone())?;
            let mut v = pb::IntervalStartRsp {
                status: 717,
                ..Default::default()
            };
            if let Some(existing) = current(tx, uid).await? {
                v.status = 1;
                v.explore_id = existing.2 as u32;
                v.finish_time = existing.3;
            } else if let Some((k, _, area)) = open_offer(tx, uid, at).await? {
                let rule = cfg()
                    .intervals
                    .get(&(k as u32))
                    .context("stored rift model")?;
                if !pay(tx, uid, rule.need_item_i_d, rule.captain_count, out).await? {
                    v.status = 13
                } else {
                    let latest:i64=sqlx::query_scalar("SELECT coalesce(max(created),0) FROM of_native_interval_runs WHERE owner=$1").bind(uid).fetch_one(&mut **tx).await?;
                    let created = at.max(latest + 1);
                    v.status = 1;
                    v.explore_id = k as u32;
                    v.finish_time = created + rule.time * 1000;
                    sqlx::query("INSERT INTO of_native_interval_runs VALUES($1,$2,$3,$4,$5,false)")
                        .bind(uid)
                        .bind(created)
                        .bind(k)
                        .bind(v.finish_time)
                        .bind(area)
                        .execute(&mut **tx)
                        .await?;
                    sqlx::query("DELETE FROM of_native_interval_offers WHERE uid=$1")
                        .bind(uid)
                        .execute(&mut **tx)
                        .await?;
                }
            }
            v.encode_to_vec()
        }
        1835 => {
            let q = pb::IntervalJoinReq::decode(r.body.clone())?;
            let owner = i64::from(q.friend_id);
            let mut v = pb::IntervalJoinRsp {
                status: 780,
                friend_id: owner.to_string(),
                ..Default::default()
            };
            let friends=uid!=owner&&sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM of_native_friends WHERE owner=$1 AND other_uid=$2 AND status=2)").bind(uid).bind(owner).fetch_one(&mut **tx).await?;
            if friends {
                v.status = 717;
                if let Some(run) = entry(tx, owner, &q.interval_param).await? {
                    v.explore_id = run.2 as u32;
                    v.finish_time = run.3;
                    let joined:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_interval_members WHERE owner=$1 AND created=$2 AND uid=$3)").bind(owner).bind(run.1).bind(uid).fetch_one(&mut **tx).await?;
                    let rule = cfg()
                        .intervals
                        .get(&v.explore_id)
                        .context("stored rift template")?;
                    v.status = if joined {
                        1
                    } else if run.5 || run.3 <= at {
                        718
                    } else if !pay(tx, uid, rule.need_item_i_d, rule.member_count, out).await? {
                        13
                    } else {
                        sqlx::query(
                            "INSERT INTO of_native_interval_members VALUES($1,$2,$3,$4,false)",
                        )
                        .bind(owner)
                        .bind(run.1)
                        .bind(uid)
                        .bind(at)
                        .execute(&mut **tx)
                        .await?;
                        v.finish_time = at.max(run.3 - cfg().reduction);
                        changed(tx, &run, v.finish_time, notify).await?;
                        1
                    };
                }
            }
            v.encode_to_vec()
        }
        1837 => {
            pb::IntervalQuickReq::decode(r.body.clone())?;
            let mut v = pb::IntervalQuickRsp {
                status: 717,
                ..Default::default()
            };
            if let Some(run) = current(tx, uid).await? {
                v.explore_id = run.2 as u32;
                v.finish_time = run.3;
                let remaining = run.3 - at;
                let rule = cfg()
                    .intervals
                    .get(&v.explore_id)
                    .context("stored rift template")?;
                let cost = ((remaining.max(0) / 1000 + 59) / 60) * rule.quick_need_item_count;
                v.status = if remaining <= 0 {
                    718
                } else if cost > 0 && !pay(tx, uid, rule.quick_need_item, cost, out).await? {
                    13
                } else {
                    v.finish_time = at;
                    changed(tx, &run, at, notify).await?;
                    1
                };
            }
            v.encode_to_vec()
        }
        _ => {
            let q = pb::IntervalRewardReq::decode(r.body.clone())?;
            let owner = i64::from(q.friend_id);
            let mut v = pb::IntervalRewardRsp {
                status: 717,
                friend_id: q.friend_id,
                ..Default::default()
            };
            if let Some(run) = entry(tx, owner, &q.interval_param).await? {
                v.explore_id = run.2 as u32;
                let received = if owner == uid {
                    Some(run.5)
                } else {
                    sqlx::query_scalar("SELECT claimed FROM of_native_interval_members WHERE owner=$1 AND created=$2 AND uid=$3").bind(owner).bind(run.1).bind(uid).fetch_optional(&mut **tx).await?
                };
                v.status = match received {
                    None => 3,
                    Some(true) => 207,
                    Some(false) if run.3 > at => 719,
                    Some(false) => {
                        let area = cfg()
                            .areas
                            .get(&(false, run.4 as u32))
                            .context("stored investigation area")?;
                        let n = if owner == uid { 2 } else { 1 };
                        v.rewards = reward(
                            tx,
                            uid,
                            &area.rewards.iter().map(|(k, v)| (*k, *v * n)).collect(),
                            out,
                        )
                        .await?;
                        if owner == uid {
                            sqlx::query("UPDATE of_native_interval_runs SET claimed=true WHERE owner=$1 AND created=$2").bind(uid).bind(run.1).execute(&mut **tx).await?;
                        } else {
                            sqlx::query("UPDATE of_native_interval_members SET claimed=true WHERE owner=$1 AND created=$2 AND uid=$3").bind(owner).bind(run.1).bind(uid).execute(&mut **tx).await?;
                        }
                        1
                    }
                };
            }
            v.encode_to_vec()
        }
    };
    Ok(body)
}
