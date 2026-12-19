//! Character-owned overworld flags, puzzle and encounter prizes.
use super::*;
use crate::story::directory::prologue;
use catalog::num;
use rand::Rng;
use serde_json::Value;
use std::sync::OnceLock;
mod activity;
pub(crate) use activity::depart;
mod chests;
#[derive(Default)]
pub(crate) struct Views {
    flags: HashMap<u32, BTreeMap<u32, pb::FlagBattleData>>,
    riddles: HashMap<u32, BTreeMap<u32, pb::RiddleData>>,
    encounters: HashMap<u32, BTreeMap<u32, (pb::BattleEncounterData, i64)>>,
    markers: HashMap<(u32, u32), (u32, u32, i64, u32)>,
    voices: HashSet<(u32, u32, u32)>,
    boxes: HashMap<u32, BTreeMap<u32, pb::TreasureBoxData>>,
}
struct Flag {
    kind: i32,
    id: u32,
    voice: u32,
    reward: u32,
}
struct Config {
    flags: HashMap<(u32, u32), Flag>,
    activities: activity::Activities,
    boxes: chests::Boxes,
}
static CONFIG: OnceLock<Config> = OnceLock::new();
fn cfg() -> Result<&'static Config> {
    CONFIG
        .get()
        .context("overworld activity catalogue unavailable")
}
pub(super) fn init(root: &Path) -> Result<()> {
    if CONFIG.get().is_some() {
        return Ok(());
    }
    let data: Value =
        serde_json::from_slice(&std::fs::read(root.join("data/NormalMonsterNodes.json"))?)?;
    let scenic: HashMap<_, _> = catalog::rows(root, "Scenic", "scenic")?
        .into_iter()
        .map(|v| (num(&v, "i_d"), v))
        .collect();
    let mut flags = HashMap::new();
    for f in catalog::rows(root, "Flag", "flag")? {
        let scene = num(&f, "scene_i_d");
        let id = num(&f, "i_d");
        for g in f["flag_group_info"].as_array().into_iter().flatten() {
            let kind = num(g, "new_mission_type") as i32;
            let point = num(g, "relation_i_d");
            if kind == 1 && num(&f, "icon_i_d") == 3 {
                let v = scenic.get(&point);
                flags.insert(
                    (scene, point),
                    Flag {
                        kind,
                        id,
                        voice: v.map(|v| num(v, "guide_voice")).unwrap_or(0),
                        reward: v.map(|v| num(v, "first_reward_i_d")).unwrap_or(0),
                    },
                );
            } else if matches!(kind, 0 | 2 | 3 | 6)
                && point > 0
                && num(g, "index") == 1
                && (g["is_item_unlock"] == true || num(g, "is_item_unlock") != 0)
                && (kind != 0 || data["normal_battles"].get(point.to_string()).is_some())
            {
                flags.insert(
                    (scene, point),
                    Flag {
                        kind,
                        id,
                        voice: 0,
                        reward: 0,
                    },
                );
            }
        }
    }
    let _ = CONFIG.set(Config {
        flags,
        activities: activity::Activities::load(root)?,
        boxes: chests::Boxes::load(root)?,
    });
    Ok(())
}
pub(crate) async fn gift(
    tx: &mut Tx<'_>,
    uid: i64,
    scene: u32,
    key: u32,
    cycle: i64,
    legacy_started: bool,
) -> Result<u32> {
    if let Some(saved)=sqlx::query_scalar::<_,i64>("SELECT template FROM of_native_encounter_gifts WHERE uid=$1 AND scene=$2 AND point=$3 AND cycle=$4")
        .bind(uid).bind(i64::from(scene)).bind(i64::from(key)).bind(cycle).fetch_optional(&mut **tx).await?{return Ok(saved as u32)}
    let t = if legacy_started
        || rand::thread_rng().gen_range(0..100)
            < crate::management::rules::active().monster_gift_percent
    {
        300000
    } else {
        0
    };
    sqlx::query("INSERT INTO of_native_encounter_gifts VALUES($1,$2,$3,$4,$5) ON CONFLICT(uid,scene,point) DO UPDATE SET cycle=excluded.cycle,template=excluded.template").bind(uid).bind(i64::from(scene)).bind(i64::from(key)).bind(cycle).bind(i64::from(t)).execute(&mut **tx).await?;
    Ok(t)
}
pub(crate) async fn restore(db: &PgPool, p: &Peer) -> Result<()> {
    let rows:Vec<(i64,String,i64,i64)>=sqlx::query_as("SELECT scene,kind,point,count FROM of_native_field_counters WHERE uid=$1 AND kind IN('flag_wins','scenic_spots') ORDER BY scene,point").bind(i64::from(p.player.uid)).fetch_all(db).await?;
    let cfg = cfg()?;
    let mut view = Views::default();
    for (s, k, key, n) in rows {
        let c = cfg.flags.get(&(s as u32, key as u32));
        let kind = if k == "scenic_spots" {
            1
        } else {
            c.map_or(0, |x| x.kind)
        };
        view.flags.entry(s as u32).or_default().insert(
            key as u32,
            pb::FlagBattleData {
                battle_id: key as u32,
                r#type: kind,
                state: 1,
                finish_times: n as u32,
                voice_id: c.map_or(0, |x| x.voice),
            },
        );
    }
    activity::restore(db, p, &mut view).await?;
    *p.field_view.lock().unwrap() = view;
    Ok(())
}
pub(crate) fn fill(p: &Peer, (scene, ch): (u32, u32), base: &mut pb::SceneData) {
    let v = p.field_view.lock().unwrap();
    if let Some(r) = v.riddles.get(&scene) {
        base.riddles.retain(|item| !r.contains_key(&item.riddle_id));
        base.riddles.extend(r.values().copied());
    }
    let now = stamp();
    if let Some(e) = v.encounters.get(&scene) {
        base.encounter_data
            .retain(|item| !e.contains_key(&item.battle_id));
        base.encounter_data
            .extend(e.values().map(|&(mut d, until)| {
                if until != 0 && until <= now {
                    d.state = 0;
                    d.box_id = 0;
                }
                if d.state == 1 {
                    if let Some(&(_, owner, expires, template)) =
                        v.markers.get(&(scene, d.battle_id))
                    {
                        d.box_id = if owner == ch && (expires == 0 || now < expires) {
                            template
                        } else {
                            0
                        };
                    }
                }
                d
            }));
    }
    if let Some(boxes) = v.boxes.get(&scene) {
        base.treasure_boxes
            .retain(|item| !boxes.contains_key(&item.index));
        base.treasure_boxes.extend(
            boxes
                .values()
                .filter(|b| b.next_refresh_time == 0 || b.next_refresh_time > now)
                .map(|b| {
                    let mut b = b.clone();
                    b.next_refresh_time *= 1000;
                    b
                }),
        );
    }
    if scene == 100 {
        for &(_, _, id) in v.voices.iter().filter(|v| v.0 == scene && v.1 == ch) {
            if !base.region_voices.contains(&id) {
                base.region_voices.push(id)
            }
        }
    }
    if let Some(flags) = v.flags.get(&scene) {
        base.flags.retain(|f| !flags.contains_key(&f.battle_id));
        base.flags.extend(flags.values().copied());
    }
    drop(v);
    p.story_battle.event_flags(scene, &mut base.flag_ids);
}
async fn make_prize(
    tx: &mut Tx<'_>,
    uid: i64,
    sid: u32,
    template: u32,
    kind: i32,
    items: Vec<pb::ItemDetail>,
) -> Result<pb::DynamicTreasureBoxBaseData> {
    let index: i64 = sqlx::query_scalar(
        "SELECT coalesce(max(idx),0)+1 FROM of_native_field_prizes WHERE uid=$1",
    )
    .bind(uid)
    .fetch_one(&mut **tx)
    .await?;
    let index = u32::try_from(index)?;
    let max_quality = items.iter().map(|i| i.extra_quality).max().unwrap_or(0);
    let data = pb::TreasureBoxData {
        index,
        box_id: template,
        r#type: kind,
        state: 1,
        rewards: items,
        ..Default::default()
    };
    sqlx::query("INSERT INTO of_native_field_prizes VALUES($1,$2,$3,$4,$5,false,0)")
        .bind(uid)
        .bind(i64::from(sid))
        .bind(i64::from(index))
        .bind(i64::from(template))
        .bind(data.encode_to_vec())
        .execute(&mut **tx)
        .await?;
    Ok(pb::DynamicTreasureBoxBaseData {
        index,
        box_id: template,
        max_quality,
    })
}
impl Catalog {
    pub(super) async fn flag(&self, db: &PgPool, s: &Scene, p: &Peer, q: &Packet) -> Result<bool> {
        let r = pb::FlagBattleStateUpdateReq::decode(q.body.clone())?;
        let Some((map, ch)) = s.location(p) else {
            fail(p, q, 3)?;
            return Ok(true);
        };
        if !matches!(r.mission_type, 0 | 1 | 2 | 3 | 6) {
            fail(p, q, 30)?;
            return Ok(true);
        }
        let Some(c) = cfg()?
            .flags
            .get(&(map, r.battle_id))
            .filter(|c| c.kind == r.mission_type && s.dungeon(p).is_none())
        else {
            fail(p, q, 3)?;
            return Ok(true);
        };
        let (uid, point) = (i64::from(p.player.uid), r.battle_id);
        let mut tx = db.begin().await?;
        let(level,world,epoch):(i32,i32,i64)=sqlx::query_as("SELECT level,coalesce(world_selected,0),coalesce(economic_session,epoch) FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE").bind(uid).bind(p.player.epoch).fetch_one(&mut *tx).await?;
        let rec = crate::economy::payments::Receipt::scoped(uid, epoch, q, &[map, ch]);
        if let Some(b) = rec.prior(&mut tx).await? {
            p.send(1326, q.packet_id, b.into())?;
            return Ok(true);
        }
        let mut frames = Vec::new();
        let key = (map, ch, point);
        let mut next = None;
        let mut info = pb::FlagBattleData {
            battle_id: point,
            state: r.battle_state,
            r#type: c.kind,
            voice_id: c.voice,
            ..Default::default()
        };
        let mut prize = None;
        if c.kind == 1 {
            if r.battle_state != 0 {
                fail(p, q, 3)?;
                return Ok(true);
            }
            if c.reward == 0 {
                fail(p, q, 12)?;
                return Ok(true);
            }
            let first=sqlx::query("INSERT INTO of_native_field_counters VALUES($1,$2,'scenic_spots',$3,1) ON CONFLICT DO NOTHING").bind(uid).bind(i64::from(map)).bind(i64::from(point)).execute(&mut *tx).await?.rows_affected()==1;
            if first {
                let amounts = self.rewards(c.reward, world as u32, level as u32);
                if !amounts.is_empty() {
                    match crate::economy::code_rewards(&mut tx, uid, &amounts).await? {
                        Ok((_, f)) => frames.extend(f),
                        Err(code) => {
                            fail(p, q, code)?;
                            return Ok(true);
                        }
                    }
                }
                crate::story::directory::regions::changed(&mut tx, p, map, 11, point, &mut frames)
                    .await?;
            }
            info.state = 1;
            info.finish_times = 1;
        } else {
            let active = *p.active_flag.lock().unwrap();
            if r.battle_state == 0 {
                if active.is_some_and(|v| v != key)
                    || (point == prologue::BATTLE && active.is_none()
                        && !p.story_battle.can_start(s, p))
                {
                    fail(p, q, 3)?;
                    return Ok(true);
                }
                next = Some(Some(key));
            } else if (1..=4).contains(&r.battle_state) && active == Some(key) {
                next = Some(None)
            } else {
                fail(p, q, 3)?;
                return Ok(true);
            }
            if info.state == 1 {
                let wins:i64=sqlx::query_scalar("INSERT INTO of_native_field_counters AS f VALUES($1,$2,'flag_wins',$3,1) ON CONFLICT(uid,scene,kind,point) DO UPDATE SET count=f.count+1 RETURNING count").bind(uid).bind(i64::from(map)).bind(i64::from(point)).fetch_one(&mut *tx).await?;
                info.finish_times = wins as u32;
                if wins == 1 && matches!(c.kind, 2 | 6) {
                    let items = cfg()?
                        .boxes
                        .roll(&mut tx, uid, map, 300000, true, level as u32, world as u32)
                        .await?;
                    prize = Some(make_prize(&mut tx, uid, map, 300000, 2, items).await?);
                    frames.push((
                        1582,
                        0,
                        pb::FlagUnLockRemoveNotice {
                            status: 1,
                            flag_ids: vec![c.id],
                        }
                        .encode_to_vec(),
                    ));
                }
            } else {
                info.finish_times=sqlx::query_scalar::<_,i64>("SELECT count FROM of_native_field_counters WHERE uid=$1 AND scene=$2 AND kind='flag_wins' AND point=$3").bind(uid).bind(i64::from(map)).bind(i64::from(point)).fetch_optional(&mut *tx).await?.unwrap_or(0) as u32;
            }
        }
        if info.state == 1 {
            crate::story::directory::fact(&mut tx, p, 4, Some(point), &mut frames).await?;
        }
        let out = pb::FlagBattleStateUpdateRsp {
            status: 1,
            battle_data: Some(info),
            dynamic_treasure_box_base_info: prize,
        }
        .encode_to_vec();
        rec.save(&mut tx, &out).await?;
        tx.commit().await?;
        if let Some(next) = next {
            *p.active_flag.lock().unwrap() = next;
        }
        if info.state == 1 {
            p.story_battle.event_won(map, point);
            if point == prologue::BATTLE {
                p.story_battle.finish(p)?;
            }
            p.field_view
                .lock()
                .unwrap()
                .flags
                .entry(map)
                .or_default()
                .insert(point, info);
        }
        for (id, pid, b) in frames {
            p.send(id, pid, b.into())?;
        }
        p.send(1326, q.packet_id, out.into())?;
        Ok(true)
    }
}
