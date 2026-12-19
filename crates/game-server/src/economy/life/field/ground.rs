use super::*;
use crate::dungeon::{field::gift, loot};
use base64::{engine::general_purpose::STANDARD, Engine};
use rand::Rng;

type Signature = (u32, u32);
struct Sources {
    flags: Map<u32, Set<Signature>>,
    encounters: Map<u32, Set<Signature>>,
    timers: Map<u32, (i64, i64)>,
    scenes: Map<u32, u32>,
}
static SOURCES: OnceLock<Sources> = OnceLock::new();
pub(super) fn load(dir: &Path) -> Result<(), sqlx::Error> {
    let nodes = |file, sheet: &str| -> Result<Map<u32, Set<Signature>>, sqlx::Error> {
        serde_json::from_value(catalog::sheet(dir, file)?[sheet].clone())
            .map_err(|_| invalid("invalid monster spawn bindings"))
    };
    SOURCES
        .set(Sources {
            flags: nodes("NormalMonsterNodes", "normal_battles")?,
            encounters: nodes("EncounterMonsterNodes", "encounters")?,
            timers: catalog::table(&catalog::sheet(dir, "BattleEncounter")?, "battle_encounter")
                .into_iter()
                .map(|(id, r)| {
                    (
                        id,
                        (
                            i64::from(num(&r, "live_timer", 0)),
                            i64::from(num(&r, "c_d", 0)),
                        ),
                    )
                })
                .collect(),
            scenes: catalog::table(&catalog::sheet(dir, "Scene")?, "scene")
                .into_iter()
                .map(|(id, r)| (id, num(&r, "new_scene_type", 0)))
                .collect(),
        })
        .map_err(|_| invalid("duplicate ground loot rules"))
}
pub(super) type Drops = Map<(u32, u32, u32), pb::DropItem>;
pub(super) async fn read(pool: &PgPool, uid: i64) -> Result<Drops> {
    let rows = sqlx::query_as::<_, (i64, i64, i64, Vec<u8>)>(
        "SELECT scene,channel,idx,payload FROM of_native_ground_items WHERE uid=$1",
    )
    .bind(uid)
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|(s, c, i, b)| {
            Ok((
                (s as u32, c as u32, i as u32),
                pb::DropItem::decode(b.as_slice())?,
            ))
        })
        .collect()
}
pub(in crate::economy::life) async fn import(
    tx: &mut Tx<'_>,
    uid: i64,
    v: &Value,
) -> Result<(), sqlx::Error> {
    let mut high = v["ground_sequence"].as_i64().unwrap_or(0);
    for row in v["ground_items"].as_array().into_iter().flatten() {
        let (map, chan, id, s): (i64, i64, i64, String) =
            serde_json::from_value(row.clone()).map_err(|_| invalid("invalid ground item"))?;
        let raw = STANDARD
            .decode(s)
            .map_err(|_| invalid("invalid ground item bytes"))?;
        let d = decode::<pb::DropItem>(&raw)?;
        if i64::from(d.index) != id {
            return Err(invalid("ground item index mismatch"));
        }
        sqlx::query("INSERT INTO of_native_ground_items VALUES($1,$2,$3,$4,$5)")
            .bind(uid)
            .bind(map)
            .bind(chan)
            .bind(id)
            .bind(raw)
            .execute(&mut **tx)
            .await?;
        high = high.max(id);
    }
    if high > 0 {
        sqlx::query("INSERT INTO of_native_ground_sequence VALUES($1,$2)")
            .bind(uid)
            .bind(high)
            .execute(&mut **tx)
            .await?;
    }
    for row in v["ground_kills"].as_array().into_iter().flatten() {
        let (map, enc, unit, idx, next): (i64, i64, i64, i64, i64) =
            serde_json::from_value(row.clone())
                .map_err(|_| invalid("invalid monster settlement"))?;
        sqlx::query("INSERT INTO of_native_ground_kills VALUES($1,$2,$3,$4,$5,$6)")
            .bind(uid)
            .bind(map)
            .bind(enc)
            .bind(unit)
            .bind(idx)
            .bind(next)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}
async fn origin(
    tx: &mut Tx<'_>,
    p: &Peer,
    key: (u32, u32),
    hit: Signature,
    c: &Sources,
) -> Result<Option<(u32, i64, i64, Option<i64>)>> {
    let uid = i64::from(p.player.uid);
    let flag = *p.active_flag.lock().unwrap();
    if let Some((_, _, id)) = flag.filter(|&(map, ch, id)| {
        (map, ch) == key && c.flags.get(&id).is_some_and(|s| s.contains(&hit))
    }) {
        let wins:Option<i64>=sqlx::query_scalar("SELECT count FROM of_native_field_counters WHERE uid=$1 AND scene=$2 AND kind='flag_wins' AND point=$3").bind(uid).bind(i64::from(key.0)).bind(i64::from(id)).fetch_optional(&mut **tx).await?;
        return Ok(Some((id, wins.unwrap_or(0) + 1, 1, None)));
    }
    let rows:Vec<(i64,i64,i64,i64)>=sqlx::query_as("SELECT point,started,available,floor(extract(epoch FROM now()))::bigint-started FROM of_native_field_activity WHERE uid=$1 AND scene=$2 AND kind=2 AND state=0 AND started>0").bind(uid).bind(i64::from(key.0)).fetch_all(&mut **tx).await?;
    let mut sources = rows
        .into_iter()
        .filter_map(|(id, started, cycle, elapsed)| {
            let id = id as u32;
            let &(ttl, cd) = c.timers.get(&id)?;
            ((0..=ttl).contains(&elapsed) && c.encounters.get(&id)?.contains(&hit)).then_some((
                id,
                started,
                cd,
                Some(cycle),
            ))
        });
    let one = sources.next();
    Ok(if sources.next().is_none() { one } else { None })
}
pub(super) async fn kill(
    tx: &mut Tx<'_>,
    p: &Peer,
    key: (u32, u32),
    q: pb::MonsterDeadReq,
    r: &mut pb::MonsterDeadRsp,
    out: &mut Frames,
) -> Result<i32> {
    let c = SOURCES
        .get()
        .ok_or_else(|| invalid("ground drop catalogue missing"))?;
    let uid = i64::from(p.player.uid);
    let Some((id, start, cooldown, cycle)) =
        origin(tx, p, key, (q.monster_id, q.monster_index), c).await?
    else {
        return Ok(if matches!(c.scenes.get(&key.0), Some(1 | 3)) {
            3
        } else {
            305
        });
    };
    r.monster_index = q.monster_index;
    let changed=sqlx::query("INSERT INTO of_native_ground_kills VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(uid,scene,source,unit,idx) DO UPDATE SET next_roll=excluded.next_roll WHERE of_native_ground_kills.next_roll<=$7").bind(uid).bind(i64::from(key.0)).bind(i64::from(id)).bind(i64::from(q.monster_id)).bind(i64::from(q.monster_index)).bind(start+cooldown.max(1)).bind(start).execute(&mut **tx).await?.rows_affected();
    if changed == 0 {
        return Ok(OK);
    }
    out.extend(
        crate::economy::regular_record(
            tx,
            uid,
            1,
            1,
            Some(q.monster_id),
            crate::economy::steam(&p.resource_version, &p.client_version),
        )
        .await?,
    );
    crate::story::directory::fact(tx, p, 1, Some(q.monster_id), out).await?;
    out.extend(crate::dungeon::part_time::record(tx, uid, 86, 1).await?);
    out.extend(
        crate::economy::prayer::record(tx, uid, 86, &[], 1)
            .await?
            .into_iter()
            .map(|(id, b)| (id, 0, b)),
    );
    fishing::catch::fragments(tx, uid, 1101, out).await?;
    let pct = crate::management::rules::active().ordinary_ground_drop_percent;
    if pct == 0 {
        return Ok(OK);
    }
    if let Some(cycle) = cycle {
        if gift(tx, uid, key.0, id, cycle, start > 0).await? != 0 {
            return Ok(OK);
        }
    }
    if !rand::thread_rng().gen_ratio(pct, 100) {
        return Ok(OK);
    }
    let (level, selected, party, base): (i32, Option<i32>, Option<Vec<u8>>, Option<Vec<u8>>) =
        sqlx::query_as("SELECT level,world_selected,party,
            CASE WHEN world_selected IS NULL OR party IS NULL THEN main_snapshot END
            FROM of_native_players WHERE uid=$1")
            .bind(uid).fetch_one(&mut **tx).await?;
    let snapshot = base.as_deref().map(decode::<pb::PlayerMainDataRsp>).transpose()?;
    let world = selected.map_or_else(|| snapshot.as_ref().map_or(0, |s| s.world_level), |w| w as u32);
    let affinity = loot::WeaponAffinity::from_saved(party.as_deref(), snapshot.and_then(|s| s.team))?;
    let items = loot::get()?
        .ground(tx, uid, level as u32, world, cycle.is_some(), affinity)
        .await?;
    if !items.is_empty() {
        let high:i64=sqlx::query_scalar("INSERT INTO of_native_ground_sequence VALUES($1,1) ON CONFLICT(uid) DO UPDATE SET high=of_native_ground_sequence.high+1 RETURNING high").bind(uid).fetch_one(&mut **tx).await?;
        let d = pb::DropItem {
            index: u32::try_from(high)?,
            items,
        };
        sqlx::query("INSERT INTO of_native_ground_items VALUES($1,$2,$3,$4,$5)")
            .bind(uid)
            .bind(i64::from(key.0))
            .bind(i64::from(key.1))
            .bind(high)
            .bind(d.encode_to_vec())
            .execute(&mut **tx)
            .await?;
        r.drop_item = Some(d);
    }
    Ok(OK)
}
async fn pickup(
    tx: &mut Tx<'_>,
    uid: i64,
    key: (u32, u32),
    q: pb::PickupReq,
    r: &mut pb::PickupRsp,
    out: &mut Frames,
) -> Result<(i32, Option<pb::DropItem>)> {
    let raw:Option<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_ground_items WHERE uid=$1 AND scene=$2 AND channel=$3 AND idx=$4").bind(uid).bind(i64::from(key.0)).bind(i64::from(key.1)).bind(i64::from(q.drop_item_index)).fetch_optional(&mut **tx).await?;
    let Some(raw) = raw else { return Ok((3, None)) };
    let mut gift = decode::<pb::DropItem>(&raw)?;
    let picks = if q.pick_index == -1 {
        std::mem::take(&mut gift.items)
    } else if q.pick_index > 0 && q.pick_index as usize <= gift.items.len() {
        vec![gift.items.remove(q.pick_index as usize - 1)]
    } else {
        return Ok((3, None));
    };
    match crate::dungeon::receive(tx, uid, &picks).await? {
        Ok((items, frames)) => {
            out.extend(frames);
            r.items = items;
        }
        Err(s) => return Ok((s, None)),
    }
    if gift.items.is_empty() {
        sqlx::query("DELETE FROM of_native_ground_items WHERE uid=$1 AND scene=$2 AND channel=$3 AND idx=$4").bind(uid).bind(i64::from(key.0)).bind(i64::from(key.1)).bind(i64::from(gift.index)).execute(&mut **tx).await?;
    } else {
        sqlx::query("UPDATE of_native_ground_items SET payload=$5 WHERE uid=$1 AND scene=$2 AND channel=$3 AND idx=$4").bind(uid).bind(i64::from(key.0)).bind(i64::from(key.1)).bind(i64::from(gift.index)).bind(gift.encode_to_vec()).execute(&mut **tx).await?;
    }
    Ok((OK, Some(gift)))
}
pub(crate) async fn request(db: &PgPool, scene: &Scene, p: &Peer, q: &Packet) -> Result<Frames> {
    let uid = i64::from(p.player.uid);
    let key = scene.location(p).unwrap_or_default();
    let d = scene.dungeon(p);
    let mut tx = db.begin().await?;
    let session = operation_session(&mut tx, uid, p.player.epoch).await?;
    let receipt = Receipt::scoped(uid, session, q, &[key.0, key.1, d.unwrap_or(0)]);
    if let Some(raw) = receipt.prior(&mut tx).await? {
        tx.commit().await?;
        return Ok(vec![(q.msg_id + 1, q.packet_id, raw)]);
    }
    let mut delta = None;
    let mut out = vec![];
    let (s, b) = if q.msg_id == 1749 {
        let mut r = pb::PickupRsp::default();
        if d.is_none() {
            (r.status, delta) =
                pickup(&mut tx, uid, key, decode(&q.body)?, &mut r, &mut out).await?;
        } else {
            r.status = 3;
        }
        (r.status, r.encode_to_vec())
    } else {
        let mut r = pb::MonsterDeadRsp::default();
        r.status = kill(&mut tx, p, key, decode(&q.body)?, &mut r, &mut out).await?;
        let b = r.encode_to_vec();
        delta = r.drop_item;
        (r.status, b)
    };
    if s == OK {
        receipt.save(&mut tx, &b).await?;
        tx.commit().await?;
        if let Some(d) = delta {
            let k = (key.0, key.1, d.index);
            let mut saved = p.field_data.lock().unwrap();
            if d.items.is_empty() {
                saved.drops.remove(&k);
            } else {
                saved.drops.insert(k, d);
            }
        }
    } else {
        tx.rollback().await?;
        out.clear();
    }
    out.push((q.msg_id + 1, q.packet_id, b));
    Ok(out)
}
