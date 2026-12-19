//! Persistent GM wish beacons scoped to their original scene and channel.
use crate::{network::Peer, proto as pb, scene::Scene, wire::Packet};
use anyhow::{Context, Result};
use prost::Message;
use sqlx::{PgPool, Postgres, Transaction};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock, RwLock,
    },
    time::{SystemTime, UNIX_EPOCH},
};
type Key = (u32, u32);
type Bucket = BTreeMap<u32, (i64, pb::MoonSpotData)>;
type Tx<'a> = Transaction<'a, Postgres>;
static ACTIVE: AtomicBool = AtomicBool::new(false);
static SPOTS: RwLock<BTreeMap<Key, Bucket>> = RwLock::new(BTreeMap::new());
static TYPES: OnceLock<BTreeMap<u32, i64>> = OnceLock::new();
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
pub(crate) async fn load(db: &PgPool, resources: &Path) -> Result<()> {
    let raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(resources.join("data/MoonSpot.json"))?)?;
    let rows = raw["moon_spot"]["datas"]
        .as_array()
        .context("missing beacon catalog")?;
    let mut models = BTreeMap::new();
    for v in rows {
        models.insert(
            u32::try_from(v["i_d"].as_u64().context("beacon model")?)?,
            v["recycle_seconds"].as_i64().context("beacon duration")?,
        );
    }
    let _ = TYPES.set(models);
    let cut = now();
    sqlx::query("DELETE FROM of_native_moon_spots WHERE expires<=$1")
        .bind(cut)
        .execute(db)
        .await?;
    let saved: Vec<(i64, i64, i64, Vec<u8>)> = sqlx::query_as(
        "SELECT scene,channel,expires,payload FROM of_native_moon_spots WHERE expires>$1",
    )
    .bind(cut)
    .fetch_all(db)
    .await?;
    let mut spots = BTreeMap::<Key, Bucket>::new();
    for (s, c, e, b) in saved {
        let d = pb::MoonSpotData::decode(b.as_slice())?;
        spots
            .entry((s as u32, c as u32))
            .or_default()
            .insert(d.instance_id, (e, d));
    }
    let mut state = SPOTS.write().unwrap();
    *state = spots;
    ACTIVE.store(!state.is_empty(), Ordering::Release);
    Ok(())
}
pub(crate) fn snapshot(key: Key) -> Vec<pb::MoonSpotData> {
    if !ACTIVE.load(Ordering::Acquire) {
        return vec![];
    }
    let at = now();
    SPOTS
        .read()
        .unwrap()
        .get(&key)
        .into_iter()
        .flat_map(|group| group.values())
        .filter(|(e, _)| *e > at)
        .map(|(_, v)| *v)
        .collect()
}
pub(super) struct Change {
    pub id: u32,
    room: Key,
    owner: u32,
    op: i32,
    expires: i64,
    data: pb::MoonSpotData,
}
impl Change {
    pub(super) fn publish(self, s: &Scene) {
        {
            let mut state = SPOTS.write().unwrap();
            if self.op == 2 {
                if let Some(room) = state.get_mut(&self.room) {
                    room.remove(&self.id);
                    if room.is_empty() {
                        state.remove(&self.room);
                    }
                }
            } else if self.expires > now() {
                state
                    .entry(self.room)
                    .or_default()
                    .insert(self.id, (self.expires, self.data));
            }
            ACTIVE.store(!state.is_empty(), Ordering::Release);
        }
        let notice = pb::PlaceMoonSpotNotice {
            status: 1,
            operate: self.op,
            data: Some(self.data),
            player_id: self.owner,
        };
        s.publish_wish_beacon(self.room, notice);
    }
}
pub(crate) async fn expire(db: &PgPool, s: &Scene) -> Result<()> {
    if !ACTIVE.load(Ordering::Acquire) {
        return Ok(());
    }
    let rows:Vec<(i64,i64,i64,i64,Vec<u8>)>=sqlx::query_as("DELETE FROM of_native_moon_spots WHERE id IN (SELECT id FROM of_native_moon_spots WHERE expires<=$1 ORDER BY expires LIMIT 256) RETURNING owner,scene,channel,expires,payload").bind(now()).fetch_all(db).await?;
    for (uid, map, channel, expires, raw) in rows {
        let data = pb::MoonSpotData::decode(raw.as_slice())?;
        Change {
            id: data.instance_id,
            room: (map as u32, channel as u32),
            op: 2,
            data,
            expires,
            owner: uid as u32,
        }
        .publish(s);
    }
    Ok(())
}
async fn change(
    tx: &mut Tx<'_>,
    s: &Scene,
    p: &Peer,
    op: i32,
    source: pb::MoonSpotData,
) -> Result<Option<Change>> {
    let Some(key) = s
        .location(p)
        .filter(|_| s.dungeon(p).is_none() && p.mp_room.load(Ordering::Acquire) == 0)
    else {
        return Ok(None);
    };
    let uid = i64::from(p.player.uid);
    let at = now();
    if matches!(op, 1 | 3)
        && (!source.pos.is_some_and(|v| v.decimal_places <= 6)
            || !source.rot.is_some_and(|v| v.decimal_places <= 6))
    {
        return Ok(None);
    }
    let map = i64::from(key.0);
    let channel = i64::from(key.1);
    let (mut data, expires) = if op == 1 {
        let Some(duration) = TYPES.get().and_then(|m| m.get(&source.id)) else {
            return Ok(None);
        };
        if source.instance_id != 0 || source.create_time != 0 {
            return Ok(None);
        }
        // Serialize the 50-slot check only within this beacon placement room.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('moonspot:'||$1::bigint::text||':'||$2::bigint::text,0))").bind(map).bind(channel).execute(&mut **tx).await?;
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM of_native_moon_spots WHERE scene=$1 AND channel=$2 AND expires>$3").bind(map).bind(channel).bind(at).fetch_one(&mut **tx).await?;
        if count >= 50 {
            return Ok(None);
        }
        let expires = at + 1000 * duration;
        let instance:i64=sqlx::query_scalar("INSERT INTO of_native_moon_spots(owner,scene,channel,expires,payload) VALUES($1,$2,$3,$4,''::bytea) RETURNING id").bind(uid).bind(map).bind(channel).bind(expires).fetch_one(&mut **tx).await?;
        (
            pb::MoonSpotData {
                id: source.id,
                instance_id: u32::try_from(instance)?,
                create_time: at,
                ..Default::default()
            },
            expires,
        )
    } else if matches!(op, 2 | 3) {
        let saved:Option<(Vec<u8>,i64)>=sqlx::query_as("SELECT payload,expires FROM of_native_moon_spots WHERE id=$1 AND owner=$2 AND scene=$3 AND channel=$4 AND expires>$5 FOR UPDATE")
            .bind(i64::from(source.instance_id)).bind(uid).bind(map).bind(channel).bind(at).fetch_optional(&mut **tx).await?;
        let Some((b, e)) = saved else { return Ok(None) };
        (pb::MoonSpotData::decode(b.as_slice())?, e)
    } else {
        return Ok(None);
    };
    if op == 2 {
        sqlx::query("DELETE FROM of_native_moon_spots WHERE id=$1")
            .bind(i64::from(data.instance_id))
            .execute(&mut **tx)
            .await?;
    } else {
        data.pos = source.pos;
        data.rot = source.rot;
        sqlx::query("UPDATE of_native_moon_spots SET payload=$2 WHERE id=$1")
            .bind(i64::from(data.instance_id))
            .bind(data.encode_to_vec())
            .execute(&mut **tx)
            .await?;
    }
    Ok(Some(Change {
        id: data.instance_id,
        room: key,
        op,
        data,
        expires,
        owner: p.player.uid,
    }))
}
pub(super) async fn command(
    tx: &mut Tx<'_>,
    s: &Scene,
    p: &Peer,
    arg: &str,
) -> Result<Option<Change>> {
    let v: Vec<_> = arg.split_whitespace().collect();
    let (op, mut source) = match v.as_slice() {
        ["place"] => (
            1,
            pb::MoonSpotData {
                id: 1,
                ..Default::default()
            },
        ),
        [action, id] if matches!(*action, "move" | "remove") => {
            let Some(id) = id.parse::<u32>().ok().filter(|n| *n > 0) else {
                return Ok(None);
            };
            (
                if *action == "move" { 3 } else { 2 },
                pb::MoonSpotData {
                    instance_id: id,
                    ..Default::default()
                },
            )
        }
        _ => return Ok(None),
    };
    if op != 2 {
        let Some(actor) = s
            .actor_snapshot(p)
            .and_then(|s| s.team)
            .and_then(|t| t.char1)
        else {
            return Ok(None);
        };
        source.pos = actor.pos;
        source.rot = actor.rot;
    }
    change(tx, s, p, op, source).await
}
pub(super) async fn native(db: &PgPool, s: &Scene, p: &Peer, r: &Packet) -> Result<()> {
    let q = pb::PlaceMoonSpotReq::decode(r.body.clone())?;
    let uid = i64::from(p.player.uid);
    let mut tx = db.begin().await?;
    let epoch:i64=sqlx::query_scalar("SELECT coalesce(economic_session,epoch) FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE").bind(uid).bind(p.player.epoch).fetch_one(&mut *tx).await?;
    let allowed = sqlx::query("SELECT uid FROM of_native_gm WHERE uid=$1 FOR SHARE")
        .bind(uid)
        .fetch_optional(&mut *tx)
        .await?
        .is_some();
    let mut event = None;
    let mut code = 2;
    if allowed {
        let receipt = crate::economy::payments::Receipt::new(uid, epoch, r);
        if let Some(saved) = receipt.prior(&mut tx).await? {
            tx.commit().await?;
            p.send(2744, r.packet_id, saved.into())?;
            return Ok(());
        }
        event = change(&mut tx, s, p, q.operate, q.data.unwrap_or_default()).await?;
        code = if event.is_some() { 1 } else { 3 };
        let detail = event
            .as_ref()
            .map(|v| format!("operation={} instance={}", v.op, v.id))
            .unwrap_or_default();
        sqlx::query("INSERT INTO of_native_management_audit(actor,operation,uid,outcome,detail) VALUES('native','gm.moonspot',$1,$2,$3)").bind(uid).bind(if code==1{"ok"}else{"rejected"}).bind(detail).execute(&mut *tx).await?;
        if code == 1 {
            receipt
                .save(&mut tx, &pb::PlaceMoonSpotRsp { status: 1 }.encode_to_vec())
                .await?;
        }
    }
    tx.commit().await?;
    if let Some(event) = event {
        event.publish(s)
    }
    p.send(
        2744,
        r.packet_id,
        pb::PlaceMoonSpotRsp { status: code }.encode_to_vec().into(),
    )?;
    Ok(())
}
