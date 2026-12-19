use super::*;
use crate::economy::payments::Receipt;
use crate::{network::Peer, scene::Scene, wire::Packet};
use anyhow::Result;
use sqlx::PgPool;

const OK: i32 = pb::StatusCode::Ok as i32;
const MOON_FRAGMENT: u32 = 124;
const FRAGMENTS_PER_PICKUP: i64 = 5;
mod rotation;
use crate::economy::game_day;
use rotation::active_emotion_ids;
const EMOTION_INTERACTION: &str = "emotion_moon_daily";

fn moon_area(scene: u32) -> Option<u32> {
    match scene {
        1..=5 => Some(scene),
        1000..=1003 => Some(scene - 950),
        _ => None,
    }
}

pub(crate) fn moon_scene_has_collectibles(scene: u32) -> bool {
    moon_area(scene).is_some()
}

pub(crate) fn moon_refresh_notice() -> (u32, u32, Vec<u8>) {
    (
        2580,
        0,
        pb::CollectMoonInfoUpdateNotice { status: OK }.encode_to_vec(),
    )
}

fn moon_scene(id: u32, kind: i32) -> Option<u32> {
    let catalog = &world::DIRECTORY.collections;
    let ix = catalog.binary_search_by_key(&id, |r| r.0).ok()?;
    if catalog[ix].1 != kind {
        return None;
    }
    scene_from_moon_id(id)
}

fn scene_from_moon_id(id: u32) -> Option<u32> {
    match id / 1000 % 100 {
        n @ 1..=5 => Some(n),
        n @ 50..=53 => Some(950 + n),
        _ => None,
    }
}

// The catalog defines a contiguous ID block per map. Use the (uid,system,key)
// index directly; never lock the player's mutation lane to refresh a scene.
async fn moon_info(db: &PgPool, p: &Peer, scene_id: u32) -> Result<pb::GetCollectMoonInfoRsp> {
    let mut response = pb::GetCollectMoonInfoRsp {
        status: OK,
        scene_id,
        ..Default::default()
    };
    let Some(area) = moon_area(scene_id) else {
        return Ok(response);
    };
    let first = 11_000_000 + i64::from(area) * 1000;
    let day = game_day::today();
    let active = active_emotion_ids(scene_id, day);
    let keys: Vec<_> = active.iter().map(u32::to_string).collect();
    let (owned, interacted): (Vec<i64>, Vec<String>) = sqlx::query_as(
        "SELECT ARRAY(SELECT key FROM of_native_goal_claims
                       WHERE uid=$1 AND system='collected_moons'
                         AND key >= $3 AND key < $4 ORDER BY key),
                ARRAY(SELECT key FROM of_native_recovery
                       WHERE uid=$1 AND kind=$5 AND key=ANY($6) AND value=$7)
           FROM of_native_players WHERE uid=$1 AND epoch=$2",
    )
    .bind(i64::from(p.player.uid))
    .bind(p.player.epoch)
    .bind(first)
    .bind(first + 1000)
    .bind(EMOTION_INTERACTION)
    .bind(&keys)
    .bind(day.to_string())
    .fetch_one(db)
    .await?;
    response.collected_moon_ids = owned
        .into_iter()
        .filter_map(|id| u32::try_from(id).ok())
        .filter(|&id| moon_scene(id, 10) == Some(scene_id))
        .collect();
    response.emotion_moons = active
        .into_iter()
        .zip(keys)
        .map(|(moon_id, key)| pb::EmotionMoonInfo {
            moon_id,
            interacted: interacted.contains(&key),
        })
        .collect();
    Ok(response)
}

async fn collect_moon(
    tx: &mut Tx<'_>,
    map: Option<u32>,
    uid: i64,
    r: &Packet,
) -> Result<(i32, Frames)> {
    let mut frames = vec![];
    let id = pb::CollectMoonReq::decode(r.body.clone())?.moon_id;
    let mut resp = pb::CollectMoonRsp {
        status: pb::StatusCode::CollectMoonNotMatch as i32,
        moon_id: id,
        ..Default::default()
    };
    if map.is_some() && moon_scene(id, 10) == map {
        resp.status = OK;
        let changed=sqlx::query("INSERT INTO of_native_goal_claims VALUES($1,'collected_moons',$2) ON CONFLICT DO NOTHING").bind(uid).bind(i64::from(id)).execute(&mut **tx).await?;
        if changed.rows_affected() > 0 {
            match crate::economy::admin_rewards(tx, uid, &[(MOON_FRAGMENT, FRAGMENTS_PER_PICKUP)])
                .await?
            {
                Ok((items, notices)) => {
                    resp.rewards = items;
                    frames = notices;
                }
                Err(code) => resp.status = code,
            }
        }
    }
    frames.push((2576, r.packet_id, resp.encode_to_vec()));
    Ok((resp.status, frames))
}

async fn interact_emotion_moon(
    tx: &mut Tx<'_>,
    map: Option<u32>,
    uid: i64,
    r: &Packet,
    day: i64,
) -> Result<Frames> {
    let id = pb::EmotionMoonInteractReq::decode(r.body.clone())?.emotion_moon_id;
    let mut response = pb::EmotionMoonInteractRsp {
        status: pb::StatusCode::BadReq as i32,
        info: None,
    };
    if map.is_some_and(|scene| active_emotion_ids(scene, day).contains(&id)) {
        // A replay in the same day has the same result and leaves the row alone. Check
        // the current day's points on every packet, including one seen on an earlier day.
        crate::economy::recovery::put(
            tx,
            uid,
            EMOTION_INTERACTION,
            &id.to_string(),
            day.to_string(),
        )
        .await?;
        response.status = OK;
        response.info = Some(pb::EmotionMoonInfo {
            moon_id: id,
            interacted: true,
        });
    }
    Ok(vec![(2582, r.packet_id, response.encode_to_vec())])
}

pub(crate) async fn field_request(
    db: &PgPool,
    scene: &Scene,
    p: &Peer,
    r: &Packet,
) -> Result<Frames> {
    let uid = i64::from(p.player.uid);
    if r.msg_id == 2577 {
        let q = pb::GetCollectMoonInfoReq::decode(r.body.clone())?;
        let response = moon_info(db, p, q.scene_id).await?;
        return Ok(vec![(2578, r.packet_id, response.encode_to_vec())]);
    }
    let mut tx = db.begin().await?;
    let session = crate::economy::operation_session(&mut tx, uid, p.player.epoch).await?;
    let medal = matches!(r.msg_id, 1479 | 1481 | 1483 | 1485);
    let map = if medal || p.room_team() != 0 || scene.dungeon(p).is_some() {
        None
    } else {
        scene.location(p).map(|key| key.0)
    };
    if r.msg_id == 2581 {
        let out = interact_emotion_moon(&mut tx, map, uid, r, game_day::today()).await?;
        tx.commit().await?;
        return Ok(out);
    }
    let receipt = (r.msg_id != 1479).then(|| Receipt::new(uid, session, r));
    if let Some(receipt) = &receipt {
        if let Some(saved) = receipt.prior(&mut tx).await? {
            // The body identifies a single authored moon. Validate the scene even when a
            // client resends a successful packet, including receipts from older servers.
            let valid = match r.msg_id {
                2575 => {
                    let reply = pb::CollectMoonRsp::decode(saved.as_slice())?;
                    map.is_some() && moon_scene(reply.moon_id, 10) == map
                }
                _ => true,
            };
            if valid {
                tx.commit().await?;
                return Ok(vec![(r.msg_id + 1, r.packet_id, saved)]);
            }
        }
    }
    let (status, out) = if medal {
        super::medals::apply(&mut tx, uid, r).await?
    } else {
        collect_moon(&mut tx, map, uid, r).await?
    };
    if status != OK {
        tx.rollback().await?;
        return Ok(out);
    }
    if let Some(receipt) = receipt {
        receipt
            .save(&mut tx, &out.last().expect("native response").2)
            .await?;
    }
    tx.commit().await?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragment_query_covers_every_authored_id() {
        for &(id, kind) in &world::DIRECTORY.collections {
            if kind != 10 {
                continue;
            }
            let scene = moon_scene(id, kind).unwrap();
            let start = 11_000_000 + moon_area(scene).unwrap() * 1000;
            assert!((start..start + 1000).contains(&id));
        }
    }

    #[test]
    fn one_scene_rotates_while_fixed_emotion_points_stay_available() {
        let scenes = [1, 2, 3, 4, 5, 1000, 1001, 1002];
        let mut rotations = BTreeSet::new();
        for day in 20_800..20_832 {
            let present: Vec<_> = scenes
                .iter()
                .map(|&scene| (scene, active_emotion_ids(scene, day)))
                .filter(|(_, ids)| !ids.is_empty())
                .collect();
            let [(scene, ids)] = present.as_slice() else {
                panic!("expected a single rotating scene: {present:?}");
            };
            assert_eq!(ids.len(), 6);
            assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
            assert!(ids.iter().all(|&id| moon_scene(id, 11) == Some(*scene)));
            assert_eq!(&active_emotion_ids(*scene, day), ids);
            assert_eq!(
                active_emotion_ids(1003, day),
                [11153001, 11153002, 11153003]
            );
            assert!(active_emotion_ids(100, day).is_empty());
            rotations.insert(*scene);
        }
        assert!(rotations.len() > 1);
    }
}
