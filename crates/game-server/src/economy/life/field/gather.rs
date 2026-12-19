use super::*;
mod quota;
pub(crate) use crate::economy::game_day::today as day;
use crate::economy::{catalog as inventory, prayer};
const TYPES: [&str; 6] = ["flower", "wood", "stone", "butterfly", "water", "pick"];
type Limit = (u32, u32);
#[derive(Default)]
struct Gathering {
    points: Map<(bool, u32, u32), u32>,
    groups: Map<(u32, u32), (u32, u32)>,
    rewards: Map<(u32, bool), Vec<(u32, u32)>>,
    caps: Map<(u32, u32), Limit>,
    group: [Limit; 6],
    scenes: Map<u32, u32>,
    dungeons: Map<u32, u32>,
}
static RULES: OnceLock<Gathering> = OnceLock::new();
fn rules() -> Result<&'static Gathering, sqlx::Error> {
    RULES
        .get()
        .ok_or_else(|| invalid("gathering resources missing"))
}
pub(super) fn load(dir: &Path) -> Result<(), sqlx::Error> {
    let mut g = Gathering::default();
    let scenes = catalog::sheet(dir, "ScenesConfigAsset")?;
    for (d, name) in [(false, "Scenes"), (true, "Dungeons")] {
        for s in list(&scenes, name) {
            let id = num(s, "ID", 0);
            for p in list(s, "GatherPointSetInfo")
                .iter()
                .flat_map(|v| list(v, "GatherPointSets"))
                .flat_map(|v| list(v, "LifeGatherPointers"))
            {
                if let Some(group) = p["GatherID"].as_u64() {
                    g.points.insert((d, id, num(p, "Index", 0)), group as u32);
                }
            }
        }
    }
    let definitions = catalog::sheet(dir, "Gather")?;
    for (id, r) in catalog::table(&definitions, "gather") {
        for e in list(&r, "gather_group_info") {
            g.groups.insert(
                (id, num(e, "reward", 0)),
                (num(e, "new_gather_type", 0), num(e, "new_weapon_type", 0)),
            );
        }
    }
    for (id, r) in catalog::table(&definitions, "gather_reward") {
        for e in list(&r, "gather_reward_group_info") {
            g.rewards
                .entry((id, e["lucky"] == true || e["lucky"] == 1))
                .or_default()
                .push((num(e, "item_i_d", 0), num(e, "count", 0)));
        }
    }
    let cap = |v: &Value, k: usize| {
        let name = format!("{}_num", TYPES[k]);
        (num(v, &name, 0), num(v, &format!("lucky_finish{name}"), 0))
    };
    let group = list(&definitions["gather_rule"], "datas")
        .iter()
        .find(|r| num(r, "i_d", 0) == 0)
        .ok_or_else(|| invalid("gather group zero missing"))?;
    for k in 0..6 {
        g.group[k] = cap(group, k);
    }
    let scenes = catalog::sheet(dir, "Scene")?;
    let caps = catalog::table(&scenes, "gather_number");
    for (map, r) in catalog::table(&scenes, "scene") {
        g.scenes.insert(map, num(&r, "new_scene_type", 0));
        if let Some(s) = caps.get(&num(&r, "gather_rule_i_d", map)) {
            for k in 0..6 {
                g.caps.insert((map, k as u32), cap(s, k));
            }
        }
    }
    g.dungeons = catalog::table(&catalog::sheet(dir, "Dungeon")?, "dungeon")
        .into_iter()
        .map(|(id, r)| (id, num(&r, "scene_i_d", 0)))
        .collect();
    RULES
        .set(g)
        .map_err(|_| invalid("duplicate gathering resources"))
}
pub(crate) async fn chest_fragments(
    tx: &mut Tx<'_>,
    uid: i64,
    map: u32,
    dynamic: bool,
    index: u32,
    cycle: i64,
    out: &mut Frames,
) -> Result<(), sqlx::Error> {
    if map == 100 || rules()?.scenes.get(&map) != Some(&1) {
        return Ok(());
    }
    let first=sqlx::query("INSERT INTO of_native_chest_fragment_checks(uid,scene,dynamic,idx,cycle) VALUES($1,$2,$3,$4,$5) ON CONFLICT(uid,scene,dynamic,idx) DO UPDATE SET cycle=excluded.cycle WHERE of_native_chest_fragment_checks.cycle<>excluded.cycle")
        .bind(uid).bind(i64::from(map)).bind(dynamic).bind(i64::from(index)).bind(cycle).execute(&mut **tx).await?.rows_affected();
    if first == 1 {
        super::super::fishing::catch::fragments(tx, uid, 1120, out).await?;
    }
    Ok(())
}
#[derive(Clone, Debug)]
pub(super) struct Count {
    day: i64,
    value: pb::GatherLimit,
}
impl Count {
    fn on(&self, day: i64) -> pb::GatherLimit {
        let mut v = self.value;
        if self.day != day {
            v.gather_limit_num = 0;
            v.lucky_gather_limit_num = 0;
        }
        v
    }
}
pub(super) type Saved = Map<(u32, u32), Count>;
pub(super) async fn read(pool: &PgPool, uid: i64) -> Result<Saved> {
    let rows=sqlx::query_as::<_,(i64,i32,i64,i64,i64,i64)>("SELECT place,kind,total,day,used,lucky FROM of_native_gather_counts WHERE uid=$1 AND scope=0").bind(uid).fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .map(|(p, k, n, day, used, lucky)| {
            (
                (p as u32, k as u32),
                Count {
                    day,
                    value: pb::GatherLimit {
                        gather_type: k as u32,
                        gather_num: n as u32,
                        gather_limit_num: used as u32,
                        lucky_gather_limit_num: lucky as u32,
                    },
                },
            )
        })
        .collect())
}
pub(super) fn overlay(
    saved: &Saved,
    day: i64,
    map: u32,
    instance: Option<u32>,
    scene: &mut pb::SceneData,
) {
    let map = instance
        .and_then(|i| RULES.get()?.dungeons.get(&i))
        .copied()
        .unwrap_or(map);
    scene.gather_limits = saved
        .range((map, 0)..=(map, u32::MAX))
        .map(|(_, s)| s.on(day))
        .collect();
    scene.current_gather_group_id = 0;
}
pub(crate) fn tick(scene: &Scene, p: &Peer) -> Result<(), sqlx::Error> {
    let now = day();
    if p.field_data.lock().unwrap().gather_day == now {
        return Ok(());
    }
    let map = scene.location(p).map_or(0, |k| k.0);
    let d = scene.dungeon(p);
    let saved = {
        let mut s = p.field_data.lock().unwrap();
        if now == s.gather_day {
            return Ok(());
        }
        s.gather_day = now;
        let sid = d
            .and_then(|id| rules().ok()?.dungeons.get(&id).copied())
            .unwrap_or(map);
        pb::SceneGatherLimit {
            scene_id: sid,
            gather_limits: s
                .gather
                .range((sid, 0)..=(sid, u32::MAX))
                .map(|(_, c)| c.on(now))
                .collect(),
        }
    };
    if !saved.gather_limits.is_empty() {
        p.send(
            1754,
            0,
            pb::GatherSceneLimitRecoveryNotice {
                status: OK,
                scene_gather_limits: vec![saved],
            }
            .encode_to_vec()
            .into(),
        )?;
    }
    Ok(())
}
async fn tool(tx: &mut Tx<'_>, uid: i64, actor: Option<pb::SceneCharacter>) -> Result<u32> {
    let Some(actor) = actor.filter(|a| a.char_id != 0 && !a.is_dead) else {
        return Ok(0);
    };
    let key = crate::economy::gear::saved_actor(tx, uid, actor.char_id)
        .await?
        .map_or(0, |c| i64::from(c.gather_weapon));
    if key == 0 {
        return Ok(0);
    }
    let raw: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND instance AND item_key=$2",
    )
    .bind(uid)
    .bind(key)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(item) = raw
        .as_deref()
        .map(decode::<pb::ItemDetail>)
        .transpose()?
        .and_then(|d| d.main_item)
        .and_then(|m| m.item)
    else {
        return Ok(0);
    };
    Ok(if let pb::item_info::Item::Weapon(w) = item {
        get()?
            .angling
            .weapons
            .get(&w.weapon_id)
            .map_or(0, |r| num(r, "new_weapon_type", 0))
    } else {
        0
    })
}
async fn perform(
    tx: &mut Tx<'_>,
    scene: &Scene,
    p: &Peer,
    point: pb::GatherItem,
    r: &mut pb::GatherRsp,
    out: &mut Frames,
    now: i64,
) -> Result<i32> {
    let g = rules()?;
    let uid = i64::from(p.player.uid);
    let world = scene.location(p).map_or(0, |k| k.0);
    let d = scene.dungeon(p);
    let sid = d.and_then(|d| g.dungeons.get(&d).copied()).unwrap_or(world);
    let Some(&(kind, required)) = g
        .points
        .get(&(d.is_some(), d.unwrap_or(world), point.index))
        .and_then(|group| g.groups.get(&(*group, point.reward as u32)))
    else {
        return Ok(3);
    };
    if kind != 5 {
        let actor = if d.is_some() {
            scene.dungeon_lead(p)
        } else {
            scene
                .actor_snapshot(p)
                .and_then(|a| a.team)
                .and_then(|t| t.char1)
        };
        let actual = tool(tx, uid, actor).await?;
        if actual == 0 {
            return Ok(1443);
        }
        if actual != required {
            return Ok(1444);
        }
    }
    let (Some(&cap), Some(&global)) = (g.caps.get(&(sid, kind)), g.group.get(kind as usize)) else {
        return Ok(12);
    };
    let mut counts = quota::Quota::load(tx, uid, sid, kind, now).await?;
    // The client rolls the bonus. Normal-only points never spend a lucky use.
    let reward = point.reward as u32;
    let bonus = point.is_lucky && g.rewards.contains_key(&(reward, true));
    let Some(lucky) = counts.try_gather(cap, global, bonus) else {
        return Ok(1445);
    };
    let Some(entries) = g.rewards.get(&(reward, lucky)) else {
        return Ok(3);
    };
    let picks = entries
        .iter()
        .map(|&(id, n)| {
            let template = inventory::get()?
                .items
                .get(&id)
                .filter(|v| v.tag == 8)
                .ok_or_else(|| invalid("invalid authored gather material"))?;
            Ok(grants::delta(
                id,
                i64::from(n),
                template.tag,
                template.quality,
            ))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    match crate::dungeon::receive(tx, uid, &picks).await? {
        Ok((items, frames)) => {
            r.items = items;
            out.extend(frames);
        }
        Err(s) => return Ok(s),
    }
    let [local, group] = counts.save(tx).await?;
    r.item_level = 1;
    r.scene_gather_limit = Some(pb::SceneGatherLimit {
        scene_id: sid,
        gather_limits: vec![local],
    });
    r.group_gather_limit = Some(pb::GroupGatherLimit {
        gather_group_id: 0,
        gather_limit: Some(group),
    });
    let changed = pictorial::gather_progress(tx, uid, entries).await?;
    if !changed.is_empty() {
        out.push((
            1378,
            0,
            pb::LifeAchieveNotice {
                status: OK,
                life_achieves: vec![pb::LifeAchieve {
                    life_type: 6,
                    life_achieve: changed,
                    ..Default::default()
                }],
            }
            .encode_to_vec(),
        ));
    }
    if d.is_none() && world != 100 && g.scenes.get(&world) == Some(&1) {
        fishing::catch::fragments(tx, uid, 1105 + kind, out).await?;
    }
    if kind < 4 {
        out.extend(
            crate::economy::regular_record(
                tx,
                uid,
                61 + kind,
                1,
                None,
                crate::economy::steam(&p.resource_version, &p.client_version),
            )
            .await?,
        );
    }
    if matches!(kind, 0 | 2) {
        out.extend(crate::dungeon::part_time::record(tx, uid, 61 + kind, 1).await?);
    }
    if kind == 5 && required == 15 {
        out.extend(
            prayer::record(tx, uid, 76, &[], 1)
                .await?
                .into_iter()
                .map(|(id, b)| (id, 0, b)),
        );
    }
    Ok(OK)
}
pub(crate) async fn request(pool: &PgPool, scene: &Scene, p: &Peer, q: &Packet) -> Result<Frames> {
    let uid = i64::from(p.player.uid);
    let point = decode::<pb::GatherReq>(&q.body)?
        .gather_item
        .unwrap_or_default();
    let mut tx = pool.begin().await?;
    let session = operation_session(&mut tx, uid, p.player.epoch).await?;
    let key = scene.location(p).unwrap_or_default();
    let receipt = Receipt::scoped(
        uid,
        session,
        q,
        &[key.0, key.1, scene.dungeon(p).unwrap_or(0)],
    );
    if let Some(raw) = receipt.prior(&mut tx).await? {
        tx.commit().await?;
        return Ok(vec![(1752, q.packet_id, raw)]);
    }
    let mut out = vec![];
    let mut r = pb::GatherRsp {
        index: point.index,
        ..Default::default()
    };
    let now = day();
    r.status = perform(&mut tx, scene, p, point, &mut r, &mut out, now).await?;
    let raw = r.encode_to_vec();
    if r.status == OK {
        receipt.save(&mut tx, &raw).await?;
        tx.commit().await?;
        if let Some(v) = r.scene_gather_limit {
            let mut saved = p.field_data.lock().unwrap();
            saved.gather.insert(
                (v.scene_id, v.gather_limits[0].gather_type),
                Count {
                    day: now,
                    value: v.gather_limits[0],
                },
            );
        }
    } else {
        tx.rollback().await?;
        out.clear();
    }
    out.push((1752, q.packet_id, raw));
    Ok(out)
}
