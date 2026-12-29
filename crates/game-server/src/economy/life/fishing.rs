use super::*;
use crate::{
    economy::{catalog as items, prayer, shop},
    scene::Scene,
};
use rand::{
    distributions::{Distribution, WeightedIndex},
    rngs::OsRng,
    seq::SliceRandom,
    Rng,
};
use std::time::{Duration, Instant};

pub(super) struct Resources {
    events: Map<u32, Value>,
    pub(super) weapons: Map<u32, Value>,
    visit: Set<u32>,
    ponds: Set<u32>,
    scene_names: Map<u32, String>,
    seasonal: Vec<Value>,
    published: Set<u32>,
}
pub(super) fn resources(dir: &Path, goals: &Map<u32, Value>) -> Result<Resources, sqlx::Error> {
    use catalog::{sheet, table};
    let external = sheet(dir, "ScenesConfigAsset")?;
    let visit = list(&external, "Scenes")
        .iter()
        .map(|v| num(v, "ID", 0))
        .collect();
    let published = table(&sheet(dir, "AchieveQuest")?, "achieve_quest_group")
        .values()
        .flat_map(|v| list(v, "achieve_quest_group_info"))
        .map(|v| num(v, "achieve_condition_i_d", 0))
        .filter(|id| {
            goals.get(id).is_some_and(|g| {
                matches!(num(g, "new_achieve_condition", 0), 26 | 27 | 28 | 30 | 31)
            })
        })
        .collect();
    Ok(Resources {
        events: table(&sheet(dir, "Fishing")?, "fishing_event"),
        weapons: table(&sheet(dir, "Weapon")?, "weapon"),
        visit,
        ponds: table(&sheet(dir, "FishPond")?, "fish_pond")
            .into_keys()
            .collect(),
        published,
        scene_names: table(&sheet(dir, "Scene")?, "scene")
            .into_iter()
            .map(|(id, r)| {
                (
                    id,
                    r["scene_name"].as_str().unwrap_or_default().to_lowercase(),
                )
            })
            .collect(),
        seasonal: table(&sheet(dir, "Shop")?, "info")
            .into_iter()
            .filter(|(i, _)| matches!(i, 19200 | 20400))
            .map(|(_, v)| v)
            .collect(),
    })
}
type Place = (u32, u32, Option<u32>, u32);
fn place(scene: &Scene, p: &Peer) -> Option<Place> {
    scene
        .location(p)
        .map(|(map, ch)| (map, ch, scene.dungeon(p), p.room_team()))
}
#[derive(Clone)]
pub(crate) struct Cast {
    place: Place,
    lead: u32,
    pond: u32,
    rod: u32,
    instance: u32,
    bait: u32,
    energy: (u32, i64),
    day: bool,
    due: Instant,
    preview: pb::FishingEventResult,
}
// An out-of-date client may still show the pre-spend BP or bait count.
// Send the actual stack (including zero) before the failure, only to its owner.
fn sync_stack(trade: &Trade, id: u32, out: &mut Frames) -> Result<(), sqlx::Error> {
    let row = items::get()?.items.get(&id).ok_or_else(|| invalid("missing fishing cost"))?;
    let item = trade.current(id).cloned().unwrap_or_else(|| {
        crate::economy::grants::delta(id, 0, row.tag, row.quality)
    });
    let pack = pb::PackNotice { status: OK, items: vec![item], ..Default::default() };
    out.push((1400, 0, pack.encode_to_vec()));
    Ok(())
}

fn note_empty() -> (u32, u32, Vec<u8>) {
    let msg = pb::ChatMsgData {
        name: "系统".into(),
        text: "鱼竿耐久度已耗尽，请更换鱼竿。".into(),
        send_time: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64,
        ..Default::default()
    };
    (
        1936,
        0,
        pb::ChatMsgNotice {
            status: OK,
            r#type: 3,
            msg: Some(msg),
        }
        .encode_to_vec(),
    )
}
fn daylight(cfg: &Resources, scene: &Scene, place: Place, p: &Peer) -> bool {
    let name = cfg
        .scene_names
        .get(&place.0)
        .map(|v| v.as_str())
        .unwrap_or_default();
    if name.contains("白天") || name.contains("_day") && place.0 != 9999 {
        return true;
    }
    if name.contains("夜晚") || name.contains("_night") {
        return false;
    }
    let (_, time) = crate::management::fireworks::snapshot(
        p,
        (place.0, place.1),
        scene.dungeon(p).is_some(),
        crate::scene::tod(),
    );
    (21600..64800).contains(&(time % 86400))
}
mod replacement;
mod rod;
pub(in crate::economy) use rod::owned_instance;

async fn levels(tx: &mut Tx<'_>, uid: i64) -> Result<Map<u32, f64>, sqlx::Error> {
    let mut values = Map::new();
    let career = &get()?.careers[&2];
    for (id, lv) in sqlx::query_as::<_, (i64, i64)>(
        "SELECT skill,level FROM of_native_life_study WHERE uid=$1 AND kind=2 AND level>0",
    )
    .bind(uid)
    .fetch_all(&mut **tx)
    .await?
    {
        if let Some(row) = career
            .skills
            .get(&(id as u32))
            .and_then(|r| r.get(lv as usize - 1))
        {
            values.insert(id as u32, row["param1"].as_f64().unwrap_or_default());
        }
    }
    Ok(values)
}
fn plan(
    cfg: &Resources,
    fish: &Map<u32, Value>,
    level: u32,
    bait: u32,
    day: bool,
    skills: &Map<u32, f64>,
    stamp: i64,
) -> Result<pb::FishingEventResult, sqlx::Error> {
    let mut rng = OsRng;
    let bonus = |id| skills.get(&id).copied().unwrap_or_default();
    let phase = |id| {
        cfg.events
            .get(&id)
            .map(|v| list(v, "fishing_event_items"))
            .unwrap_or_default()
    };
    let mut picks = vec![100, 200];
    let middle = [204, 210, 220, 230, 240, 250, 260]
        .into_iter()
        .filter(|id| {
            (*id != 204 || day)
                && (!matches!(id, 210 | 220 | 230)
                    || phase(*id).first().is_some_and(|r| {
                        skills.contains_key(&(r["param1"].as_f64().unwrap_or_default() as u32))
                    }))
        })
        .collect::<Vec<_>>();
    if rng.gen_bool(0.5) {
        if let Some(id) = middle.choose(&mut rng) {
            picks.push(*id);
        }
    }
    picks.push(300);
    let mut v = pb::FishingEventResult {
        cost_time: (f64::from(rng.gen_range(3..=20)) * (1. - bonus(30300)))
            .round_ties_even()
            .max(1.) as u32,
        ..Default::default()
    };
    let mut chance = 0.5 + bonus(30100);
    let mut extra = 0usize;
    let mut classes = Map::<u32, f64>::new();
    let mut sizes = Map::<u32, f64>::new();
    for id in picks {
        let parts = phase(id);
        let part = if matches!(id, 100 | 200 | 300) {
            parts.choose(&mut rng)
        } else {
            parts.first()
        }
        .ok_or_else(|| invalid("missing fishing event phase"))?;
        v.fishing_event_list.push(pb::FishingEventMsg {
            i_d: id,
            index: num(part, "index", 0),
        });
        let param = part["param1"].as_f64().unwrap_or_default();
        match num(part, "new_fish_event_type", 0) {
            0 => v.cost_endurance += (-param).max(0.) as u32,
            1 => {
                *classes.entry(param as u32).or_default() +=
                    part["param2"].as_f64().unwrap_or_default()
            }
            2 => chance += param,
            3 => extra += param.max(0.) as usize,
            4 => {
                *sizes
                    .entry((param as u32).saturating_sub(30400) / 100 + 1)
                    .or_default() += bonus(param as u32)
            }
            _ => {}
        }
    }
    if !rng.gen_bool(chance.clamp(0., 1.)) {
        v.fishing_event_list.pop();
        if v.fishing_event_list[0].index == 1 {
            v.fishing_event_list[0].index = 3;
        }
        v.cost_endurance = 0;
        return Ok(v);
    }
    let time = shop::calendar::format(stamp + 28800);
    let limited = bait == 6021
        && cfg.seasonal.iter().any(|r| {
            r["opening_time"].as_str().unwrap_or("") <= time.as_str()
                && time.as_str()
                    <= r["closing_time"]
                        .as_str()
                        .filter(|v| !v.is_empty())
                        .unwrap_or("9999")
        });
    let quality = items::get()?.items.get(&bait).map(|v| v.quality);
    let mut candidates = vec![];
    let mut weights = vec![];
    for (&id, row) in fish {
        let shown = row["is_show"].as_bool().unwrap_or(false);
        let lv = num(row, "need_level", 1);
        let phase = num(row, "new_day_type", 0);
        if (!shown && !(limited && matches!(id, 6022..=6024)))
            || lv > level
            || phase != 2 && phase != u32::from(!day)
        {
            continue;
        }
        let class = num(row, "new_fish_classify_type", 0);
        let grade = (lv - 1) / 2;
        let weight = if bait != 6021 && shown && class != 3 && quality == Some(grade) {
            1. + f64::from(grade.max(1) * lv.saturating_sub(1).max(1)) / 10.
        } else {
            1.
        };
        weights.push(
            weight
                * (1.
                    + classes.get(&class).copied().unwrap_or_default()
                    + sizes
                        .get(&num(row, "new_size_type", 0))
                        .copied()
                        .unwrap_or_default()),
        );
        candidates.push((id, row));
    }
    let choose = WeightedIndex::new(weights).map_err(|_| invalid("no eligible authored fish"))?;
    for _ in 0..(1 + extra + usize::from(rng.gen_bool(bonus(30200).clamp(0., 1.)))) {
        let (id, row) = candidates[choose.sample(&mut rng)];
        let lo = row["min_size"].as_f64().unwrap_or_default();
        let hi = row["max_size"].as_f64().unwrap_or(lo);
        v.fish_infos.push(pb::FishData {
            i_d: id,
            length: rng.gen_range(lo..=hi) as f32,
        });
    }
    Ok(v)
}
pub(in crate::economy) mod catch;
pub(super) async fn request(
    db: &PgPool,
    scene: &Scene,
    p: &Peer,
    q: &Packet,
) -> Result<Frames, sqlx::Error> {
    let input: pb::FishingReq = decode(&q.body)?;
    let mut rsp = pb::FishingRsp {
        is_cancel: input.is_cancel,
        ..Default::default()
    };
    let mut out = vec![];
    let here = place(scene, p);
    let old = p
        .fishing_cast
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let uid = i64::from(p.player.uid);
    let mut tx = db.begin().await?;
    operation_session(&mut tx, uid, p.player.epoch).await?;
    let mut update = None;
    let cfg = get()?;
    rsp.status = if input.is_cancel {
        update = Some(None);
        OK
    } else if let Some(loc) = here.filter(|l| {
        l.2.is_none()
            && l.3 == 0
            && cfg.angling.visit.contains(&l.0)
            && cfg.angling.ponds.contains(&input.fishing_pond_id)
    }) {
        'cast: {
            let gate = match input.fishing_box_id {
                5021001 | 6021 => 1,
                5021002 => 3,
                5021003 => 5,
                5021004 | 5021005 => 7,
                _ => break 'cast 12,
            };
            let life = base(&mut tx, uid, 2).await?;
            if life.level < gate {
                break 'cast 251;
            }
            let team = scene
                .actor_snapshot(p)
                .and_then(|a| a.team)
                .unwrap_or_default();
            let lead = team.char1.as_ref().map_or(0, |c| c.char_id);
            let Some(selected) =
                rod::equipped(&mut tx, uid, input.fishing_rod_id, &team, &cfg.angling).await?
            else {
                break 'cast if cfg
                    .angling
                    .weapons
                    .get(&input.fishing_rod_id)
                    .is_some_and(|v| {
                        v.get("new_weapon_type").is_some() && num(v, "new_weapon_type", 0) != 18
                    }) {
                    1444
                } else {
                    1443
                };
            };
            let rod::Rod { template: rod, instance, remaining } = replacement::follow(
                &mut tx, uid, lead, input.fishing_rod_id, selected, &cfg.angling,
            ).await?;
            if let Some(active) = old.filter(|v| v.place == loc) {
                // Requests can switch between template and instance notation.
                // Only the same physical cast may reuse an outstanding preview.
                if active.lead != lead
                    || active.pond != input.fishing_pond_id
                    || active.bait != input.fishing_box_id
                    || active.rod != rod
                    || active.instance != instance
                {
                    break 'cast 828;
                }
                rsp.fishing_event_result = Some(active.preview);
                break 'cast OK;
            }
            if remaining == 0 {
                out.push(note_empty());
                break 'cast 2;
            }
            let tier = cfg.careers[&2]
                .levels
                .get(&life.level)
                .ok_or_else(|| invalid("invalid archived fishing level"))?;
            let energy = (
                num(tier, "need_item_i_d", 0),
                i64::from(num(tier, "need_item_count", 0)),
            );
            let trade = Trade::load(
                &mut tx,
                uid,
                &[energy.0.into(), input.fishing_box_id.into()],
            )
            .await?;
            if trade.balance(energy.0) < energy.1 {
                sync_stack(&trade, energy.0, &mut out)?;
                break 'cast if energy.0 == 11 { 827 } else { 13 };
            }
            if trade.balance(input.fishing_box_id) < 1 {
                sync_stack(&trade, input.fishing_box_id, &mut out)?;
                break 'cast 13;
            }
            let stamp: i64 =
                sqlx::query_scalar("SELECT floor(extract(epoch FROM transaction_timestamp()))::bigint")
                    .fetch_one(&mut *tx)
                    .await?;
            let next = skills::refresh(&mut tx, uid, stamp, &mut out).await?;
            let values = levels(&mut tx, uid).await?;
            let day = daylight(&cfg.angling, scene, loc, p);
            let mut preview = plan(
                &cfg.angling,
                &cfg.careers[&2].recipes,
                life.level,
                input.fishing_box_id,
                day,
                &values,
                stamp,
            )?;
            preview.cost_endurance = preview.cost_endurance.min(remaining);
            rsp.fishing_event_result = Some(preview.clone());
            update = Some(Some(Cast {
                place: loc,
                lead,
                pond: input.fishing_pond_id,
                rod,
                instance,
                bait: input.fishing_box_id,
                energy,
                day,
                due: Instant::now() + Duration::from_secs(preview.cost_time.into()),
                preview,
            }));
            p.life_study_due.store(next, Ordering::Release);
            OK
        }
    } else {
        3
    };
    tx.commit().await?;
    if let Some(v) = update {
        *p.fishing_cast.lock().unwrap_or_else(|e| e.into_inner()) = v;
    }
    out.push((1398, q.packet_id, rsp.encode_to_vec()));
    Ok(out)
}
// A player can leave and return to the same channel between two heartbeats.
pub(crate) fn cancel_on_departure(p: &Peer) {
    p.fishing_cast.lock().unwrap_or_else(|e| e.into_inner()).take();
}

pub(crate) async fn tick(db: &PgPool, scene: &Scene, p: &Peer) -> Result<(), sqlx::Error> {
    super::field::gather::tick(scene, p)?;
    let cast = {
        let mut slot = p.fishing_cast.lock().unwrap_or_else(|e| e.into_inner());
        let Some(v) = slot.as_ref() else {
            return Ok(());
        };
        if Instant::now() < v.due {
            return Ok(());
        }
        slot.take().unwrap()
    };
    // Scene transitions also retire casts. Never lock the scene under the cast lock.
    if Some(cast.place) != place(scene, p) {
        return Ok(());
    }
    let uid = i64::from(p.player.uid);
    let mut tx = db.begin().await?;
    operation_session(&mut tx, uid, p.player.epoch).await?;
    let mut save = tx.begin().await?;
    let mut frames = vec![];
    let mut result = pb::FishingResultNotice::default();
    let mut replacement = None;
    result.status = catch::settle(&mut save, uid, &cast, &mut result, &mut frames).await?;
    if result.status == OK {
        replacement = replacement::on_break(&mut save, uid, &cast, &result, &mut frames).await?;
        save.commit().await?;
    } else {
        save.rollback().await?;
        result.items.clear();
        frames.clear();
        match result.status {
            2 => frames.push(note_empty()),
            827 | 13 => {
                // The failed savepoint may have staged deductions. Only the
                // post-rollback balance is authoritative.
                let cost = if result.status == 827 { cast.energy.0 } else { cast.bait };
                let inventory = Trade::load_raw(&mut tx, uid, &[cost.into()]).await?;
                sync_stack(&inventory, cost, &mut frames)?;
            }
            _ => {}
        }
    }
    frames.push((1374, 0, result.encode_to_vec()));
    if result.status == OK && !cast.preview.fish_infos.is_empty() {
        catch::fragments(&mut tx, uid, 1111, &mut frames).await?;
    }
    tx.commit().await?;
    for (id, no, body) in frames {
        p.send(id, no, body.into())?;
    }
    if let Some(change) = replacement {
        change.publish(scene, p)?;
    }
    Ok(())
}
