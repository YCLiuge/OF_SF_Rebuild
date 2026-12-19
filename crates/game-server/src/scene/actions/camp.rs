use super::*;
use std::sync::{
    atomic::{AtomicI64, Ordering},
    LazyLock,
};

type Fires = BTreeMap<u32, (i64, pb::CampFire)>;
static CACHE: LazyLock<Shards<Key, Fires>> =
    LazyLock::new(|| std::array::from_fn(|_| Mutex::default()));
static NEXT: AtomicI64 = AtomicI64::new(i64::MAX);
static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static RESCHEDULE: tokio::sync::Notify = tokio::sync::Notify::const_new();
fn insert(key: Key, ends: i64, fire: pb::CampFire) {
    let mut rooms = CACHE[shard(key)].lock().unwrap();
    if rooms
        .entry(key)
        .or_default()
        .insert(fire.id, (ends, fire))
        .is_none()
    {
        COUNT.fetch_add(1, Ordering::Release);
    }
    drop(rooms);
    if NEXT.fetch_min(ends, Ordering::AcqRel) > ends {
        RESCHEDULE.notify_one();
    }
}
fn remove(key: Key, id: u32) {
    let mut rooms = CACHE[shard(key)].lock().unwrap();
    if let Some(f) = rooms.get_mut(&key) {
        if f.remove(&id).is_some() {
            COUNT.fetch_sub(1, Ordering::Release);
        }
        if f.is_empty() {
            rooms.remove(&key);
        }
    }
}
pub(crate) fn snapshot(key: Key) -> Vec<pb::CampFire> {
    if COUNT.load(Ordering::Acquire) == 0 {
        return vec![];
    }
    let at = stamp();
    CACHE[shard(key)]
        .lock()
        .unwrap()
        .get(&key)
        .into_iter()
        .flat_map(|f| f.values())
        .filter(|(e, _)| *e > at)
        .map(|(_, f)| *f)
        .collect()
}
pub(super) async fn load(db: &PgPool) -> Result<()> {
    sqlx::query("DELETE FROM of_native_campfires WHERE expires<=$1")
        .bind(stamp())
        .execute(db)
        .await?;
    let rows: Vec<(i64, i64, i64, Vec<u8>)> =
        sqlx::query_as("SELECT scene,channel,expires,payload FROM of_native_campfires")
            .fetch_all(db)
            .await?;
    for (s, c, ends, b) in rows {
        insert(
            (s as u32, c as u32),
            ends,
            pb::CampFire::decode(b.as_slice())?,
        )
    }
    Ok(())
}
pub(crate) async fn run_timers(
    db: &PgPool,
    s: &Scene,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    loop {
        let when = NEXT.load(Ordering::Acquire);
        if when <= stamp() {
            if let Err(e) = expire(db, s).await {
                eprintln!("campfire cleanup failed: {e}");
                tokio::select! {_=shutdown.changed()=>return,_=tokio::time::sleep(std::time::Duration::from_secs(1))=>{}}
            }
            if *shutdown.borrow() {
                return;
            }
            tokio::task::yield_now().await;
            continue;
        }
        if when == i64::MAX {
            tokio::select! {_=shutdown.changed()=>return,_=RESCHEDULE.notified()=>{}}
        } else {
            let delay =
                std::time::Duration::from_millis(when.saturating_sub(stamp()).max(0) as u64);
            tokio::select! {_=shutdown.changed()=>return,_=RESCHEDULE.notified()=>{},_=tokio::time::sleep(delay)=>{}}
        }
    }
}
async fn expire(db: &PgPool, s: &Scene) -> Result<()> {
    let prior = NEXT.load(Ordering::Acquire);
    let at = stamp();
    if at < prior {
        return Ok(());
    }
    // Reset before querying. New fires use fetch_min so a concurrently committed earlier deadline wins.
    if NEXT
        .compare_exchange(prior, 0, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Ok(());
    }
    let rows:Vec<(i64,i64,i64)>=sqlx::query_as("DELETE FROM of_native_campfires WHERE id IN(SELECT id FROM of_native_campfires WHERE expires<=$1 ORDER BY expires,id LIMIT 512) RETURNING scene,channel,id").bind(at).fetch_all(db).await?;
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for (m, c, id) in rows {
        let key = (m as u32, c as u32);
        remove(key, id as u32);
        groups.entry(key).or_default().push(id as u32);
    }
    for (key, mut ids) in groups {
        ids.sort_unstable();
        if let Some(r) = s.existing_room(key) {
            emit(
                &r.lock().unwrap(),
                0,
                1926,
                pb::RemoveCampFireNotice {
                    status: 1,
                    camp_fire_id: ids,
                },
            );
        }
    }
    // Work against the cache as well as DB. An insert in the PG-to-cache handoff calls fetch_min after insertion.
    NEXT.store(i64::MAX, Ordering::Release);
    for bucket in CACHE.iter() {
        let earliest = bucket
            .lock()
            .unwrap()
            .values()
            .flat_map(|f| f.values().map(|(e, _)| *e))
            .min();
        if let Some(e) = earliest {
            NEXT.fetch_min(e, Ordering::Release);
        }
    }
    Ok(())
}
pub(super) async fn handle(db: &PgPool, p: &Peer, q: &Packet, h: &Here) -> Result<()> {
    let uid = i64::from(p.player.uid);
    let mut tx = db.begin().await?;
    let session = crate::economy::operation_session(&mut tx, uid, p.player.epoch).await?;
    let receipt = Receipt::new(uid, session, q);
    if let Some(raw) = receipt.prior(&mut tx).await? {
        p.send(q.msg_id + 1, q.packet_id, raw.into())?;
        return Ok(());
    }
    let (map, ch) = (i64::from(h.key.0), i64::from(h.key.1));
    let at = stamp();
    let mut debit = None;
    let mut placed = None;
    let mut deleted = None;
    let body = if q.msg_id == 1913 {
        let v = pb::PlaceCampFireReq::decode(q.body.clone())?;
        let Some(&(id, n, duration)) = rules().fires.get(&v.action_id) else {
            return reply(p, q, status(12));
        };
        let Some(pos) = v.pos.filter(|_| h.regular) else {
            return reply(p, q, status(3));
        };
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('fire:'||$1::bigint::text||':'||$2::bigint::text,0))").bind(map).bind(ch).execute(&mut *tx).await?;
        let dist = rules().fire_distance.sqrt() as i64;
        let x = i64::from(pos.x);
        let near:Vec<(i64,i64,i64)>=sqlx::query_as("SELECT x,y,z FROM of_native_campfires WHERE scene=$1 AND channel=$2 AND expires>$3 AND x BETWEEN $4 AND $5").bind(map).bind(ch).bind(at).bind(x-dist).bind(x+dist).fetch_all(&mut *tx).await?;
        if near.iter().any(|&(x, y, z)| {
            distance(
                pos,
                pb::Vector3 {
                    x: x as i32,
                    y: y as i32,
                    z: z as i32,
                    ..Default::default()
                },
            ) < rules().fire_distance
        }) {
            return reply(p, q, status(1470));
        }
        match pay(&mut tx, uid, &[(id, n)].into()).await? {
            Ok(pack) => debit = Some(pack),
            Err(e) => return reply(p, q, status(e)),
        }
        let fid: i64 = sqlx::query_scalar(
            "SELECT nextval(pg_get_serial_sequence('of_native_campfires','id'))",
        )
        .fetch_one(&mut *tx)
        .await?;
        let f = pb::CampFire {
            id: u32::try_from(fid)?,
            player_id: p.player.uid,
            pos: Some(pos),
            rot: Some(v.rot.unwrap_or_default()),
            place_time: at,
            action_id: v.action_id,
        };
        let ends = at + duration * 1000;
        sqlx::query("INSERT INTO of_native_campfires VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
            .bind(fid)
            .bind(uid)
            .bind(map)
            .bind(ch)
            .bind(ends)
            .bind(x)
            .bind(i64::from(pos.y))
            .bind(i64::from(pos.z))
            .bind(f.encode_to_vec())
            .execute(&mut *tx)
            .await?;
        placed = Some((f, ends));
        wire(pb::PlaceCampFireRsp {
            status: 1,
            camp_fire: Some(f),
        })
    } else {
        let id = pb::RemoveCampFireReq::decode(q.body.clone())?.camp_fire_id;
        if !h.regular || id == 0 {
            return reply(p, q, status(3));
        }
        let gone=sqlx::query("DELETE FROM of_native_campfires WHERE id=$1 AND owner=$2 AND scene=$3 AND channel=$4 AND expires>$5").bind(i64::from(id)).bind(uid).bind(map).bind(ch).bind(at).execute(&mut *tx).await?.rows_affected();
        if gone == 0 {
            return reply(p, q, status(3));
        }
        deleted = Some(id);
        wire(status(1))
    };
    receipt.save(&mut tx, &body).await?;
    tx.commit().await?;
    // Persist/publication order is independent of whether the initiator disconnected during commit.
    if let Some((f, e)) = placed {
        insert(h.key, e, f)
    }
    if let Some(id) = deleted {
        remove(h.key, id)
    }
    if let Some(pack) = debit {
        let _ = p.send(1400, 0, wire(pack));
    }
    let sent = p.send(q.msg_id + 1, q.packet_id, body);
    let room = h.room.lock().unwrap();
    if let Some((f, _)) = placed {
        emit(
            &room,
            0,
            1916,
            pb::PlaceCampFireNotice {
                status: 1,
                camp_fires: vec![f],
            },
        );
    }
    if let Some(id) = deleted {
        emit(
            &room,
            0,
            1926,
            pb::RemoveCampFireNotice {
                status: 1,
                camp_fire_id: vec![id],
            },
        )
    }
    sent?;
    Ok(())
}
