//! Handbook flags keep their discovery and reward history across scene changes.
use super::*;
use std::{collections::BTreeMap, sync::LazyLock};
type Flag = (u32, u32, Option<u32>);
static FLAGS: LazyLock<BTreeMap<u32, Flag>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../story/manual.json")).expect("authored handbook flags")
});

async fn view(
    c: &Catalog,
    tx: &mut Tx<'_>,
    uid: i64,
    flag_id: u32,
    rewarded: bool,
) -> Result<pb::ManualFlag> {
    let mut result = pb::ManualFlag {
        flag_id,
        status: i32::from(rewarded),
        dungeon_task_finish_num: None,
    };
    if let Some((did, stage)) = FLAGS[&flag_id]
        .2
        .and_then(|did| c.stages.get(&did).map(|s| (did, s)))
    {
        let mut d = data(tx, uid, did).await?;
        let n = if d.all_task_finished || d.task_finish_reward == 1 {
            stage.goals.len()
        } else {
            let (snapshot, _) = track(tx, uid, &mut d, stage, false).await?;
            stage
                .goals
                .iter()
                .filter(|g| {
                    snapshot
                        .iter()
                        .any(|a| a.achieve_id == g.id && a.count >= u64::from(g.target))
                })
                .count()
        };
        result.dungeon_task_finish_num = Some(n as u32);
    }
    Ok(result)
}
pub(super) async fn handle(
    c: &Catalog,
    db: &PgPool,
    scene: &Scene,
    p: &Peer,
    req: &Packet,
) -> Result<bool> {
    let uid = i64::from(p.player.uid);
    let mut tx = db.begin().await?;
    if req.msg_id != 1861 {
        sqlx::query(
            "SELECT uid FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE",
        )
        .bind(uid)
        .bind(p.player.epoch)
        .fetch_one(&mut *tx)
        .await?;
    }
    let mut out = Vec::new();
    let saved:Vec<(i64,bool)>=sqlx::query_as("SELECT key,bool_or(system='manual_flag') FROM of_native_goal_claims WHERE uid=$1 AND system IN ('manual_flag','manual_found') GROUP BY key ORDER BY key")
        .bind(uid).fetch_all(&mut *tx).await?;
    let found: BTreeMap<u32, bool> = saved.into_iter().map(|(k, v)| (k as u32, v)).collect();
    let reply = match req.msg_id {
        1861 => {
            pb::ManualListReq::decode(req.body.clone())?;
            let mut flags = vec![];
            for (&id, &rewarded) in &found {
                if FLAGS.contains_key(&id) {
                    flags.push(view(c, &mut tx, uid, id, rewarded).await?);
                }
            }
            pb::ManualListRsp { status: 1, flags }.encode_to_vec()
        }
        1863 => {
            let id = pb::ManualFlagUnlockReq::decode(req.body.clone())?.flag_id;
            let mut r = pb::ManualFlagUnlockRsp {
                status: 12,
                flag: None,
            };
            if let Some(rule) = FLAGS.get(&id) {
                if found.contains_key(&id)
                    || (scene.dungeon(p).is_none()
                        && scene.location(p).is_some_and(|s| s.0 == rule.0))
                {
                    if !found.contains_key(&id) {
                        sqlx::query("INSERT INTO of_native_goal_claims VALUES($1,'manual_found',$2) ON CONFLICT DO NOTHING").bind(uid).bind(i64::from(id)).execute(&mut *tx).await?;
                    }
                    r.flag = Some(view(c, &mut tx, uid, id, found.get(&id) == Some(&true)).await?);
                    r.status = 1;
                } else {
                    r.status = 1460;
                }
            }
            r.encode_to_vec()
        }
        1865 => {
            let id = pb::ManualFlagRewardReq::decode(req.body.clone())?.flag_id;
            let mut r = pb::ManualFlagRewardRsp {
                status: 12,
                ..Default::default()
            };
            if let Some(rule) = FLAGS.get(&id) {
                match found.get(&id) {
                    None => r.status = 1460,
                    Some(true) => {
                        r.status = 1462;
                        r.flag = Some(view(c, &mut tx, uid, id, true).await?);
                    }
                    Some(false) => {
                        let (items, frames) =
                            crate::story::directory::payout(&mut tx, uid, rule.1, false).await?;
                        if !items.is_empty() {
                            sqlx::query(
                                "INSERT INTO of_native_goal_claims VALUES($1,'manual_flag',$2)",
                            )
                            .bind(uid)
                            .bind(i64::from(id))
                            .execute(&mut *tx)
                            .await?;
                            r.status = 1;
                            r.items = items;
                            r.flag = Some(view(c, &mut tx, uid, id, true).await?);
                            out.extend(frames);
                        }
                    }
                }
            }
            r.encode_to_vec()
        }
        _ => return Ok(false),
    };
    tx.commit().await?;
    out.push((req.msg_id + 1, req.packet_id, reply));
    for (id, pid, b) in out {
        p.send(id, pid, b.into())?;
    }
    Ok(true)
}
