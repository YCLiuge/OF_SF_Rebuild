use super::*;
use anyhow::Result;
use base64::{engine::general_purpose::STANDARD, Engine};
use std::collections::BTreeMap;
use std::collections::HashMap;

type Devices = BTreeMap<(u32, u32), pb::AreaData>;
type Challenges = HashMap<u32, BTreeMap<u32, pb::ChallengeData>>;
pub(super) async fn scene_cache(tx: &mut Tx<'_>, uid: i64) -> Result<(Devices, Challenges)> {
    let rows: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT scene,payload FROM of_native_region_devices WHERE uid=$1")
            .bind(uid)
            .fetch_all(&mut **tx)
            .await?;
    let mut devices = Devices::new();
    for (scene, bytes) in rows {
        let area = pb::AreaData::decode(bytes.as_slice())?;
        devices.insert((scene as u32, area.area_id), area);
    }
    let rows: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT scene,payload FROM of_native_challenges WHERE uid=$1")
            .bind(uid)
            .fetch_all(&mut **tx)
            .await?;
    let mut challenges = Challenges::new();
    for (scene, bytes) in rows {
        let state = pb::ChallengeData::decode(bytes.as_slice())?;
        challenges
            .entry(scene as u32)
            .or_default()
            .insert(state.challenge_id, state);
    }
    Ok((devices, challenges))
}

#[derive(Deserialize)]
pub(super) struct Directory {
    pub functions: Vec<u32>,
    pub unlock_items: Vec<i64>,
    pub tiers: Vec<i32>,
    pub phases: Vec<i32>,
    first_area: i64,
    map_points: Vec<(i64, i64)>,
    markers: Vec<(i64, i64, i64)>,
    devices: Vec<(i64, u32, u32)>,
    pub(super) collections: Vec<(u32, i32)>,
    boxes: Vec<(i64, u32, u32, i32)>,
    scenic: Vec<(i64, i64)>,
    flags: Vec<(i64, i64)>,
    riddles: Vec<(i64, i64)>,
    challenges: Vec<(i64, u32)>,
    stages: Vec<(u32, String)>,
    facts: Vec<(i64, String, i64, i64)>,
    pub(super) actor_tracks: BTreeMap<u32, super::medals::Track>,
    pub(super) actors: BTreeMap<u32, (Vec<u32>, Vec<u32>)>,
    exhibits: Vec<(i64, i64, i64)>,
    claims: BTreeMap<String, Vec<i64>>,
    counts: Vec<(i64, i64)>,
}
pub(super) fn explorer_goal(id: u32) -> u32 {
    assert!((41010010..=41010017).contains(&id), "unexpected Fei achievement");
    id - 41010010 + 41010990
}

pub(super) static DIRECTORY: LazyLock<Directory> = LazyLock::new(|| {
    use crate::profile::roster::{EXPLORER, EXPLORER_FALLBACK as FEI};
    let mut directory: Directory = serde_json::from_str(include_str!("../../../content/permanent-progress.json"))
        .expect("national progression directory");
    let (goals, tiers) = &directory.actors[&FEI];
    let goals = goals.iter().copied().map(explorer_goal).collect();
    let track = directory.actor_tracks[&FEI].explorer();
    assert!(directory.actors.insert(EXPLORER, (goals, tiers.clone())).is_none());
    assert!(directory.actor_tracks.insert(EXPLORER, track).is_none());
    directory
});
pub(super) async fn save(tx: &mut Tx<'_>, uid: i64, frames: &mut Frames) -> Result<()> {
    let c = &*DIRECTORY;
    let (scenes, points): (Vec<_>, Vec<_>) = c.map_points.iter().copied().unzip();
    sqlx::query("INSERT INTO of_native_map_progress AS m SELECT $1,* FROM unnest($2::bigint[],$3::bigint[]) ON CONFLICT(uid,scene) DO UPDATE SET points=greatest(m.points,excluded.points)")
        .bind(uid).bind(scenes).bind(points).execute(&mut **tx).await?;
    let mut scenes = vec![];
    let mut kinds = vec![];
    let mut points = vec![];
    for &(s, k, p) in &c.markers {
        scenes.push(s);
        kinds.push(k);
        points.push(p);
    }
    sqlx::query("INSERT INTO of_native_map_markers SELECT $1,* FROM unnest($2::bigint[],$3::bigint[],$4::bigint[]) ON CONFLICT DO NOTHING").bind(uid).bind(scenes).bind(kinds).bind(points).execute(&mut **tx).await?;
    let mut areas: BTreeMap<(i64, i64), Vec<u8>> = sqlx::query_as::<_, (i64, i64, Vec<u8>)>(
        "SELECT scene,area,payload FROM of_native_region_devices WHERE uid=$1",
    )
    .bind(uid)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .map(|(s, id, v)| ((s, id), v))
    .collect();
    let mut scenes = vec![];
    let mut keys = vec![];
    let mut data = vec![];
    for &(scene, id, level) in &c.devices {
        let mut a = pb::AreaData::decode(
            areas
                .remove(&(scene, i64::from(id)))
                .unwrap_or_default()
                .as_slice(),
        )?;
        a.area_id = id;
        a.area_state = 1;
        a.level = a.level.max(level);
        a.items.clear();
        scenes.push(scene);
        keys.push(i64::from(id));
        data.push(a.encode_to_vec());
    }
    sqlx::query("INSERT INTO of_native_region_devices SELECT $1,* FROM unnest($2::bigint[],$3::bigint[],$4::bytea[]) ON CONFLICT(uid,scene,area) DO UPDATE SET payload=excluded.payload").bind(uid).bind(scenes).bind(keys).bind(data).execute(&mut **tx).await?;
    let mut systems = vec![];
    let mut ids = vec![];
    let mut owned = vec![];
    for (system, values) in &c.claims {
        for &id in values {
            systems.push(system.clone());
            ids.push(id);
        }
    }
    systems.push("area_first_unlock".into());
    ids.push(c.first_area);
    let mut kinds = vec![];
    let mut keys = vec![];
    for &(id, kind) in &c.collections {
        if kind < 8 {
            systems.push("collection".into());
            ids.push(i64::from(id));
        }
        if matches!(kind, 10 | 11) {
            systems.push(
                if kind == 10 {
                    "collected_moons"
                } else {
                    "emotion_moons"
                }
                .into(),
            );
            ids.push(i64::from(id));
        } else {
            kinds.push(kind);
            keys.push(i64::from(id));
        }
    }
    sqlx::query("INSERT INTO of_native_world_collections SELECT $1,* FROM unnest($2::bigint[],$3::int[],$4::bytea[]) ON CONFLICT(uid,item) DO UPDATE SET kind=excluded.kind,payload=excluded.payload")
        .bind(uid).bind(&keys).bind(kinds).bind(keys.iter().map(|i|pb::PbCollectionRewardData{item_id:*i as u32,status:1}.encode_to_vec()).collect::<Vec<_>>()).execute(&mut **tx).await?;
    let mut receipt_kind = vec![];
    let mut receipt_keys = vec![];
    for &(kind, i, item) in &c.exhibits {
        owned.push(item);
        receipt_kind.push("treasure_illustration".to_owned());
        receipt_keys.push(format!("{kind}:{i}"));
    }
    sqlx::query(
        "INSERT INTO of_native_econ_owned SELECT $1,unnest($2::bigint[]) ON CONFLICT DO NOTHING",
    )
    .bind(uid)
    .bind(owned)
    .execute(&mut **tx)
    .await?;
    for (kind, entries) in [("scenic_spots", &c.scenic), ("flag_wins", &c.flags)] {
        let (scenes, points): (Vec<_>, Vec<_>) = entries.iter().copied().unzip();
        sqlx::query("INSERT INTO of_native_field_counters AS c SELECT $1,s,$2,p,1 FROM unnest($3::bigint[],$4::bigint[]) a(s,p) ON CONFLICT(uid,scene,kind,point) DO UPDATE SET count=excluded.count WHERE c.count<excluded.count")
            .bind(uid).bind(kind).bind(scenes).bind(points).execute(&mut **tx).await?;
    }
    let fresh: bool =
        sqlx::query_scalar("SELECT main_snapshot IS NULL FROM of_native_players WHERE uid=$1")
            .bind(uid)
            .fetch_one(&mut **tx)
            .await?;
    let mut actors = vec![];
    let mut payload = vec![];
    for (id, mut a) in crate::economy::gear::roster(tx, uid, fresh).await? {
        if let Some((badges, tiers)) = c.actors.get(&id) {
            for (kind, values, saved) in [
                ("chr_badge", badges, &mut a.rewarded_achievement_id_lst),
                ("chr_achieve", tiers, &mut a.reward_index_lst),
            ] {
                let mut done: BTreeSet<_> = saved.iter().copied().collect();
                for &key in values {
                    if done.insert(key) {
                        saved.push(key);
                    }
                    receipt_kind.push(kind.to_owned());
                    receipt_keys.push(format!("{id}:{key}"));
                }
            }
            actors.push(i64::from(id));
            payload.push(a.encode_to_vec());
        }
    }
    sqlx::query("INSERT INTO of_native_econ_characters SELECT $1,* FROM unnest($2::bigint[],$3::bytea[]) ON CONFLICT(uid,character_id) DO UPDATE SET payload=excluded.payload").bind(uid).bind(actors).bind(payload).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO of_native_world_receipts SELECT $1,* FROM unnest($2::text[],$3::text[]) ON CONFLICT DO NOTHING").bind(uid).bind(receipt_kind).bind(receipt_keys).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO of_native_goal_claims SELECT $1,* FROM unnest($2::text[],$3::bigint[]) ON CONFLICT DO NOTHING").bind(uid).bind(systems).bind(ids).execute(&mut **tx).await?;
    sqlx::query(
        "INSERT INTO of_native_life_claims SELECT $1,unnest($2::bigint[]) ON CONFLICT DO NOTHING",
    )
    .bind(uid)
    .bind(&c.claims["life_achieve"])
    .execute(&mut **tx)
    .await?;
    let (keys, counts): (Vec<_>, Vec<_>) = c.counts.iter().copied().unzip();
    let changed:Vec<(i64,i64)>=sqlx::query_as("INSERT INTO of_native_econ_achievements AS a SELECT $1,* FROM unnest($2::bigint[],$3::bigint[]) ON CONFLICT(uid,achievement) DO UPDATE SET count=excluded.count WHERE a.count<excluded.count RETURNING achievement,count")
        .bind(uid).bind(keys).bind(counts).fetch_all(&mut **tx).await?;
    sqlx::query("INSERT INTO of_native_achievement_dates AS a(uid,achievement,observed) SELECT $1,unnest($2::bigint[]),floor(extract(epoch FROM transaction_timestamp()))::bigint ON CONFLICT(uid,achievement) DO UPDATE SET observed=excluded.observed WHERE a.finished IS NULL AND a.observed IS NULL")
        .bind(uid).bind(&c.claims["achieve_one"]).execute(&mut **tx).await?;
    if !changed.is_empty() {
        let notice = pb::AchieveNotice {
            status: 1,
            achieves: changed
                .iter()
                .map(|&(id, n)| pb::Achieve {
                    achieve_id: id as u32,
                    count: n as u64,
                })
                .collect(),
        };
        frames.push((1720, 0, notice.encode_to_vec()));
    }
    dungeons(tx, uid, c).await?;
    Ok(())
}
async fn dungeons(tx: &mut Tx<'_>, uid: i64, c: &Directory) -> Result<()> {
    let mut stored: BTreeMap<_, _> =
        sqlx::query_as::<_, (i64, Vec<u8>)>("SELECT did,data FROM of_native_dungeons WHERE uid=$1")
            .bind(uid)
            .fetch_all(&mut **tx)
            .await?
            .into_iter()
            .collect();
    let mut keys = vec![];
    let mut vals = vec![];
    for (did, blob) in &c.stages {
        let d = pb::DungeonData::decode(STANDARD.decode(blob)?.as_slice())?;
        let mut old = pb::DungeonData::decode(
            stored
                .remove(&i64::from(*did))
                .unwrap_or_default()
                .as_slice(),
        )?;
        old.dungeon_id = *did;
        old.enter_times = old.enter_times.max(1);
        old.finish_times = old.finish_times.max(1);
        old.all_task_finished |= d.all_task_finished;
        if d.task_finish_reward != 0 {
            old.task_finish_reward = d.task_finish_reward;
        }
        old.is_open_secret_box |= d.is_open_secret_box;
        for (saved, ids) in [(&mut old.coins, &d.coins), (&mut old.monsters, &d.monsters)] {
            let mut existing: BTreeSet<_> = saved.iter().copied().collect();
            saved.extend(ids.iter().copied().filter(|id| existing.insert(*id)));
        }
        keys.push(i64::from(*did));
        vals.push(old.encode_to_vec());
    }
    sqlx::query("INSERT INTO of_native_dungeons SELECT $1,* FROM unnest($2::bigint[],$3::bytea[]) ON CONFLICT(uid,did) DO UPDATE SET data=excluded.data").bind(uid).bind(keys).bind(vals).execute(&mut **tx).await?;
    let mut ds = vec![];
    let mut kinds = vec![];
    let mut idx = vec![];
    let mut templates = vec![];
    for (did, k, i, t) in &c.facts {
        ds.push(*did);
        kinds.push(k.clone());
        idx.push(*i);
        templates.push(*t);
    }
    sqlx::query("INSERT INTO of_native_dungeon_facts SELECT $1,* FROM unnest($2::bigint[],$3::text[],$4::bigint[],$5::bigint[]) ON CONFLICT DO NOTHING").bind(uid).bind(ds).bind(kinds).bind(idx).bind(templates).execute(&mut **tx).await?;
    for dungeon in [false, true] {
        let mut scenes = vec![];
        let mut idx = vec![];
        let mut ids = vec![];
        let mut data = vec![];
        for &(z, k, template, kind) in &c.boxes {
            if (z < 0) != dungeon {
                continue;
            }
            scenes.push(z.abs());
            idx.push(i64::from(k));
            ids.push(i64::from(template));
            data.push(
                pb::TreasureBoxData {
                    index: k,
                    box_id: template,
                    r#type: kind,
                    state: 1,
                    ..Default::default()
                }
                .encode_to_vec(),
            );
        }
        if dungeon {
            sqlx::query("INSERT INTO of_native_dungeon_chests(uid,did,idx,data,refresh) SELECT $1,s,i,d,0 FROM unnest($2::bigint[],$3::bigint[],$4::bytea[]) a(s,i,d) ON CONFLICT DO NOTHING")
                .bind(uid).bind(scenes).bind(idx).bind(data).execute(&mut **tx).await?;
        } else {
            sqlx::query("INSERT INTO of_native_field_boxes(uid,scene,idx,template,payload,claimed) SELECT $1,s,i,t,d,true FROM unnest($2::bigint[],$3::bigint[],$4::bigint[],$5::bytea[]) a(s,i,t,d) ON CONFLICT(uid,scene,idx) DO UPDATE SET template=excluded.template,payload=excluded.payload,claimed=true WHERE of_native_field_boxes.payload IS NULL")
                .bind(uid).bind(scenes).bind(idx).bind(ids).bind(data).execute(&mut **tx).await?;
        }
    }
    let (scenes, points): (Vec<_>, Vec<_>) = c.riddles.iter().copied().unzip();
    sqlx::query("INSERT INTO of_native_field_activity AS a(uid,scene,kind,point,state,wins) SELECT $1,s,1,p,1,1 FROM unnest($2::bigint[],$3::bigint[]) v(s,p) ON CONFLICT(uid,scene,kind,point) DO UPDATE SET wins=greatest(a.wins,1),state=CASE WHEN a.started=0 THEN excluded.state ELSE a.state END").bind(uid).bind(scenes).bind(points).execute(&mut **tx).await?;
    let (scenes, points): (Vec<_>, Vec<_>) = c
        .challenges
        .iter()
        .map(|(s, id)| (*s, i64::from(*id)))
        .unzip();
    let data = points
        .iter()
        .map(|id| {
            pb::ChallengeData {
                challenge_id: *id as u32,
                state: pb::BattleState::Finish as i32,
                ..Default::default()
            }
            .encode_to_vec()
        })
        .collect::<Vec<_>>();
    sqlx::query("INSERT INTO of_native_challenges SELECT $1,* FROM unnest($2::bigint[],$3::bigint[],$4::bytea[]) ON CONFLICT DO NOTHING").bind(uid).bind(scenes).bind(points).bind(data).execute(&mut **tx).await?;
    Ok(())
}
