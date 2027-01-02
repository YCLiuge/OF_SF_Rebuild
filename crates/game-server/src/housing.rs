//! Native homes share a room-local publication gate. PostgreSQL owns admission, inventory and layout.
//! No membership mutex or socket write is held while PostgreSQL is awaited.
use crate::{network::{FurnitureStep, Peer}, profile::Profiles, proto as pb, scene::Scene, wire::Packet};
use anyhow::{Context, Result};
use prost::{bytes::Bytes, Message};
use sqlx::{PgPool, Postgres, Row, Transaction};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
mod anchors;
mod arcade;
mod capacity;
pub(crate) use arcade::award_arcade;
mod decor;
mod furniture;
pub(crate) use furniture::{absent as missing_model,adjust as adjust_inventory,next as next_furniture};
mod import;
mod layout;
mod likes;
pub use import::import;
mod recovery;
mod residents;
mod schemes;
mod travel;
pub use recovery::{add_reserved, reserved};
type Tx<'a> = Transaction<'a, Postgres>;
type Key = (u32, u32);
const PLAZA: u32 = 9999;
const LIVE_STAGE: u32 = 1000;

pub(crate) fn furniture_scene(scene: u32) -> bool {
    matches!(scene, PLAZA | LIVE_STAGE)
}

// Original plaza and private-home rows use the channel alone. Live-stage rows
// put their map ID in the upper 32 bits of the same PostgreSQL bigint.
pub(crate) fn furniture_room((scene, channel): Key) -> i64 {
    let prefix = if scene == LIVE_STAGE { i64::from(scene) << 32 } else { 0 };
    prefix | i64::from(channel)
}
fn private(ch: u32) -> bool {
    !crate::scene::public_channel(ch)
}
fn id(v: &serde_json::Value, key: &str) -> u32 {
    v[key]
        .as_u64()
        .and_then(|n| n.try_into().ok())
        .unwrap_or_default()
}
fn send(p: &Peer, id: u32, pid: u32, msg: impl Message) -> Result<()> {
    Ok(p.send(id, pid, msg.encode_to_vec().into())?)
}
fn config(root: &Path, name: &str) -> Result<serde_json::Value> {
    Ok(serde_json::from_slice(&std::fs::read(
        root.join("data").join(format!("{name}.json")),
    )?)?)
}
pub struct Housing {
    gates: [Mutex<HashMap<i64, Weak<AsyncMutex<()>>>>; 64],
    public_rooms: Mutex<HashSet<Key>>,
    seats: residents::Catalog,
    social_scenes: HashSet<u32>,
    fashion: HashSet<u32>,
    // The live cursor can already be in the next room when its snapshot
    // fails. Keep the room that actually owns this player's temporary items.
    activity: Mutex<HashMap<u32, Key>>,
    slots: HashMap<u32, HashSet<u32>>,
    furniture: HashMap<u32, i32>,
    arcade: Arc<arcade::Arcade>,
    turn_ms: u64,
    home_base_points: u32,
    daily_likes: i32,
    refresh_hour: i32,
}

// An operator can rename an offline owner whose home still has visitors.
// Take the same publication gate as a visit before acquiring any SQL locks.
pub(crate) struct HomeNames<'a>(pub(crate) &'a Housing, pub(crate) &'a Scene);

pub(crate) struct NameChange<'a> {
    _gate: OwnedMutexGuard<()>,
    scene: &'a Scene,
    owner: u32,
}

impl<'a> HomeNames<'a> {
    pub(crate) async fn lock(self, owner: u32) -> NameChange<'a> {
        NameChange {
            _gate: self.0.resident_gate(owner).await,
            scene: self.1,
            owner,
        }
    }
}

impl NameChange<'_> {
    pub(crate) fn publish(self, name: &str) {
        self.scene.rename_garden(self.owner, name);
    }
}

impl Housing {
    pub async fn open(pool: &PgPool, root: &Path) -> Result<Self> {
        sqlx::raw_sql(include_str!("housing/schema.sql"))
            .execute(pool)
            .await?;
        Self::recover(pool).await?;
        let home = config(root, "HomeItem")?;
        let glob = config(root, "GlobalConfig")?;
        let values: HashMap<_, _> = glob["config"]["datas"]
            .as_array()
            .context("global config")?
            .iter()
            .filter_map(|r| {
                Some((
                    r["key"].as_str()?,
                    r["values"][0].as_str()?.parse::<i32>().ok()?,
                ))
            })
            .collect();
        let mut slots: HashMap<u32, HashSet<u32>> = HashMap::new();
        for row in home["room_decor"]["datas"]
            .as_array()
            .context("room decor catalog")?
        {
            for pos in row["pos_decor_info"].as_array().into_iter().flatten() {
                slots
                    .entry(id(row, "i_d"))
                    .or_default()
                    .insert(id(pos, "pos_i_d"));
            }
        }
        let furniture = home["home_item"]["datas"]
            .as_array()
            .context("furniture catalog")?
            .iter()
            .filter(|r| r["path"].as_str().is_some_and(|s| !s.is_empty()))
            .map(|r| (id(r, "item_i_d"), id(r, "home_item_point_num") as i32))
            .collect();
        let chairs = config(root, "HomeChairSeats")?;
        let scenes = config(root, "Scene")?;
        let clothes = config(root, "Fashion")?;
        let fashion = clothes["fashion_info"]["datas"]
            .as_array()
            .context("fashion seats")?
            .iter()
            .filter(|r| r["is_can_sit"].as_bool().unwrap_or(false) || id(r, "is_can_sit") > 0)
            .map(|r| id(r, "i_d"))
            .collect();
        let social_scenes = scenes["scene"]["datas"]
            .as_array()
            .context("scene catalog")?
            .iter()
            .filter(|row| id(row, "new_scene_type") == 1 && id(row, "i_d") != 100)
            .map(|row| id(row, "i_d"))
            .collect();
        let seats = residents::Catalog::load(root, &chairs, &values)?;
        Ok(Self {
            gates: std::array::from_fn(|_| Default::default()),
            public_rooms: Default::default(),
            seats,
            social_scenes,
            fashion,
            activity: Default::default(),
            slots,
            furniture,
            arcade: arcade::install(root, &values)?,
            turn_ms: u64::try_from(
                *values
                    .get("Gomoku_OnLine_FailTime")
                    .context("Gomoku turn duration")?,
            )? * 1000,
            home_base_points: u32::try_from(
                *values.get("PrivateHomeItemPointMax").context("home points")?,
            )?,
            daily_likes: *values.get("HomeLikesNum").context("likes cap")?,
            refresh_hour: *values.get("SystemRefreshTime").context("daily refresh")?,
        })
    }
    /// Acquire before taking the player row lock, in the same order as visits
    /// and placement. A visit may stage a full layout while the owner is away.
    pub(crate) async fn resident_gate(&self, owner: u32) -> OwnedMutexGuard<()> {
        self.gate(owner).await
    }
    async fn gate(&self, room: impl Into<i64>) -> OwnedMutexGuard<()> {
        let room = room.into();
        let gate = {
            let mut index = self.gates[((room >> 32) ^ room) as usize % 64].lock().unwrap();
            if let Some(g) = index.get(&room).and_then(Weak::upgrade) {
                g
            } else {
                if index.len() >= 256 {
                    index.retain(|_, g| g.strong_count() > 0)
                }
                let g = Arc::new(AsyncMutex::new(()));
                index.insert(room, Arc::downgrade(&g));
                g
            }
        };
        let started = std::time::Instant::now();
        let guard = gate.lock_owned().await;
        FurnitureStep::Room.record(started.elapsed());
        guard
    }
    async fn begin(db: &PgPool) -> Result<Tx<'static>> {
        let started = std::time::Instant::now();
        let tx = db.begin().await;
        FurnitureStep::Begin.record(started.elapsed());
        Ok(tx?)
    }
    async fn commit(tx: Tx<'_>) -> Result<()> {
        let started = std::time::Instant::now();
        let result = tx.commit().await;
        FurnitureStep::Commit.record(started.elapsed());
        Ok(result?)
    }
    async fn db_gate(tx: &mut Tx<'_>, room: impl Into<i64>) -> Result<()> {
        let room = room.into();
        // Existing plaza locks use class 4850. Stage channels have their own class.
        let class = if room >> 32 == 0 { 4850_i32 } else { 0x4f465354_i32 };
        let started = std::time::Instant::now();
        let result = sqlx::query("SELECT pg_advisory_xact_lock($1,$2)")
            .bind(class).bind(room as i32)
            .execute(&mut **tx)
            .await;
        FurnitureStep::Advisory.record(started.elapsed());
        result?;
        Ok(())
    }
    async fn actor(tx: &mut Tx<'_>, p: &Peer) -> Result<()> {
        sqlx::query_scalar::<_, i64>(
            "SELECT uid FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE",
        )
        .bind(i64::from(p.player.uid))
        .bind(p.player.epoch)
        .fetch_one(&mut **tx)
        .await?;
        Ok(())
    }
    async fn access(tx: &mut Tx<'_>, p: &Peer, ch: u32) -> Result<i32> {
        let uid = i64::from(p.player.uid);
        let ch = i64::from(ch);
        let state:Option<(bool,bool)>=sqlx::query_as("SELECT coalesce(h.opened,true),EXISTS(SELECT FROM of_native_friends WHERE status=3 AND ((owner=$1 AND other_uid=$2) OR (owner=$2 AND other_uid=$1)))
            FROM of_native_players a LEFT JOIN of_native_homes h ON h.uid=a.uid WHERE a.uid=$2")
            .bind(uid).bind(ch).fetch_optional(&mut **tx).await?;
        Ok(match state {
            None => 236,
            Some(_) if uid == ch => 1,
            Some((_, true)) => 790,
            Some((false, false)) => 235,
            _ => 1,
        })
    }
    pub async fn restored(&self, db: &PgPool, p: &Peer, key: Key) -> Result<Key> {
        if !private(key.1) {
            return Ok(key);
        }
        if key.0 != PLAZA {
            return Ok((PLAZA, crate::management::rules::active().public_min));
        }
        let mut tx = Self::begin(db).await?;
        let status = Self::access(&mut tx, p, key.1).await?;
        Self::commit(tx).await?;
        Ok(if status == 1 { key } else { (PLAZA, crate::management::rules::active().public_min) })
    }
    async fn public_active(tx: &mut Tx<'_>, key: Key) -> Result<bool> {
        if !furniture_scene(key.0) || private(key.1) {
            return Ok(false);
        }
        Ok(sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_home_furniture WHERE room=$1) OR EXISTS(SELECT FROM of_native_home_hand WHERE room=$1)").bind(furniture_room(key)).fetch_one(&mut **tx).await?)
    }
    fn mark_room(&self, key: Key, active: bool) {
        if furniture_scene(key.0) && !private(key.1) {
            let mut rooms = self.public_rooms.lock().unwrap();
            if active {
                rooms.insert(key);
            } else {
                rooms.remove(&key);
            }
        }
    }
    async fn snapshot(&self, tx: &mut Tx<'_>, p: &Peer, key: Key) -> Result<(pb::SceneData, u32)> {
        let ch = key.1;
        let room = furniture_room(key);
        let mut garden = pb::SceneGardenData::default();
        let mut data = pb::SceneData::default();
        let mut left = 0;
        if private(ch) {
            let owner = i64::from(ch);
            let (name,likes,visits,open):(String,i64,i64,bool)=sqlx::query_as("SELECT p.name,coalesce(h.likes,0),coalesce(h.visits,0),coalesce(h.opened,true) FROM of_native_players p LEFT JOIN of_native_homes h USING(uid) WHERE p.uid=$1").bind(owner).fetch_one(&mut **tx).await?;
            garden.garden_name = name;
            garden.likes_num = likes;
            garden.access_player_num = visits;
            if ch != p.player.uid && open {
                left = self.remaining(tx, p).await?;
            }
            let residents: Vec<Vec<u8>> = sqlx::query_scalar(
                "SELECT data FROM of_native_home_residents WHERE owner=$1 ORDER BY character",
            )
            .bind(owner)
            .fetch_all(&mut **tx)
            .await?;
            for raw in residents {
                data.placed_characters
                    .push(pb::ScenePlacedCharacter::decode(raw.as_slice())?)
            }
            let dec: Vec<Vec<u8>> = sqlx::query_scalar(
                "SELECT data FROM of_native_home_decor WHERE owner=$1 ORDER BY pos",
            )
            .bind(owner)
            .fetch_all(&mut **tx)
            .await?;
            for raw in dec {
                data.room_decor_list
                    .push(pb::RoomDecorData::decode(raw.as_slice())?)
            }
        }
        // Decode directly from each SQL row into this snapshot. The mapper
        // returns (), so fetch_all never buffers a second copy of the layout.
        sqlx::query("SELECT fid,player,points,data FROM of_native_home_furniture WHERE room=$1 ORDER BY fid")
            .bind(room)
            .try_map(|row: sqlx::postgres::PgRow| {
                let fid: i64 = row.try_get(0)?;
                let owner: i64 = row.try_get(1)?;
                let points: i32 = row.try_get(2)?;
                let detail = pb::FurnitureDetailsInfo::decode(row.try_get::<&[u8], _>(3)?)
                    .map_err(|err| sqlx::Error::Decode(Box::new(err)))?;
                layout::set(&mut garden, ch, fid, owner as u32, detail);
                garden.furniture_current_point_num = garden
                    .furniture_current_point_num
                    .saturating_add(points as u32);
                Ok(())
            })
            .fetch_all(&mut **tx)
            .await?;
        let previews: Vec<(i64, i64, i64)> =
            sqlx::query_as("SELECT fid,player,item FROM of_native_home_hand WHERE room=$1")
                .bind(room)
                .fetch_all(&mut **tx)
                .await?;
        garden.player_handing_furniture_info_map.reserve(previews.len());
        for (fid, player, item) in previews {
            layout::hold(&mut garden, fid, player as u32, item as u32);
        }
        data.scene_garden_data = Some(garden);
        Ok((data, left))
    }
    pub async fn enter(
        &self,
        db: &PgPool,
        s: &Scene,
        profiles: &Profiles,
        p: &Peer,
        pid: u32,
    ) -> Result<()> {
        let prior = s.location(p);
        let key = prior.unwrap_or((p.player.scene, p.player.channel));
        if !furniture_scene(key.0)
            || (!private(key.1) && !self.public_rooms.lock().unwrap().contains(&key))
        {
            return Ok(profiles.enter(db, s, p, pid).await?);
        }
        let _gate = self.gate(furniture_room(key)).await;
        let mut tx = Self::begin(db).await?;
        if private(key.1) && prior.is_none() && Self::access(&mut tx, p, key.1).await? != 1 {
            tx.rollback().await?;
            drop(_gate);
            let fallback_key = (PLAZA, crate::management::rules::active().public_min);
            let _fallback = self.gate(fallback_key.1).await;
            if self.public_rooms.lock().unwrap().contains(&fallback_key) {
                let mut tx = Self::begin(db).await?;
                let (data, left) = self.snapshot(&mut tx, p, fallback_key).await?;
                Self::commit(tx).await?;
                s.stage_house(fallback_key, p, data, left)
            }
            let mut fallback = p.clone();
            let player = Arc::make_mut(&mut fallback.player);
            player.scene = PLAZA;
            player.channel = fallback_key.1;
            return Ok(profiles.enter(db, s, &fallback, pid).await?);
        }
        let (data, left) = self.snapshot(&mut tx, p, key).await?;
        Self::commit(tx).await?;
        s.stage_house(key, p, data, left);
        Ok(profiles.enter(db, s, p, pid).await?)
    }
    pub async fn transfer(
        &self,
        db: &PgPool,
        s: &Scene,
        p: &Peer,
        packet: &Packet,
    ) -> Result<bool> {
        let req = pb::ChangeSceneChannelReq::decode(packet.body.clone())?;
        let old = s.location(p).context("scene not entered")?;
        if s.dungeon(p).is_some(){s.transfer_selected(p,packet.packet_id,old,3,0)?;return Ok(true)}
        let mut ch = if req.channel_label != 0 {
            req.channel_label
        } else if req.scene_id == old.0 || !private(old.1) {
            old.1
        } else {
            crate::management::rules::active().public_min
        };
        if req.target_player_label > 0
            && req.scene_id == PLAZA
            && (req.channel_label == 0 || req.target_player_label == ch)
        {
            ch = req.target_player_label;
        }
        let following = req.target_player_label != 0
            && (req.scene_id != PLAZA
                || (req.channel_label != 0 && req.channel_label != req.target_player_label));
        let key = if following {
            let (dest, mut status) = self
                .destination(db, s, p, req.target_player_label, false)
                .await?;
            if status == 1
                && ((req.scene_id != 0 && req.scene_id != dest.0)
                    || (req.channel_label != 0 && req.channel_label != dest.1))
            {
                status = 229
            }
            if status != 1 {
                s.transfer_selected(p, packet.packet_id, dest, status, 0)?;
                return Ok(true);
            }
            ch = dest.1;
            dest
        } else {
            (req.scene_id, ch)
        };
        if !following && req.target_player_label != 0 && !private(ch) {
            s.transfer_selected(p, packet.packet_id, key, 236, 0)?;
            return Ok(true);
        }
        if !private(ch) && !self.public_rooms.lock().unwrap().contains(&key) {
            if following {
                s.transfer_selected(p, packet.packet_id, key, 1, req.target_player_label)?;
                return Ok(true);
            }
            return Ok(false);
        }
        if !furniture_scene(key.0) || (key.0 != PLAZA && private(ch)) {
            s.transfer_selected(p, packet.packet_id, key, 236, 0)?;
            return Ok(true);
        }
        let _gate = self.gate(furniture_room(key)).await;
        let mut tx = Self::begin(db).await?;
        Self::db_gate(&mut tx, furniture_room(key)).await?;
        let status = if private(ch) {
            Self::access(&mut tx, p, ch).await?
        } else {
            1
        };
        if status == 1 {
            if old != key && private(ch) && ch != p.player.uid {
                sqlx::query("INSERT INTO of_native_homes(uid,visits) VALUES($1,1) ON CONFLICT(uid) DO UPDATE SET visits=of_native_homes.visits+1").bind(i64::from(ch)).execute(&mut *tx).await?;
            }
            let (data, left) = self.snapshot(&mut tx, p, key).await?;
            Self::commit(tx).await?;
            s.stage_house(key, p, data, left);
        } else {
            tx.rollback().await?
        }
        s.transfer_selected(p, packet.packet_id, key, status, req.target_player_label)?;
        Ok(true)
    }
    pub async fn handle(&self, db: &PgPool, s: &Scene, p: &Peer, packet: &Packet) -> Result<bool> {
        let key = s.location(p).context("scene not entered")?;
        let board = matches!(packet.msg_id, 4602 | 4604 | 4609 | 4611 | 4614 | 4617);
        if s.dungeon(p).is_some() || (board && p.room_team() != 0) {
            send(
                p,
                packet.msg_id + 1,
                packet.packet_id,
                pb::GomokuOnlinePlayerReadyRsp { status: 3 },
            )?;
            return Ok(true);
        }
        if matches!(packet.msg_id, 4600 | 2515) {
            self.arcade(db, p, key, packet).await?;
            return Ok(true);
        }
        if packet.msg_id == 1801 {
            self.sit(db, s, p, key, packet).await?;
            return Ok(true);
        }
        if packet.msg_id == 2765 {
            self.vehicle(db, s, p, key, packet).await?;
            return Ok(true);
        }
        if matches!(packet.msg_id, 2315 | 2511) {
            self.travel(db, s, p, packet).await?;
            return Ok(true);
        }
        let room = if matches!(packet.msg_id, 1687 | 2625) {
            i64::from(p.player.uid)
        } else {
            furniture_room(key)
        };
        let _gate = self.gate(room).await;
        match packet.msg_id {
            _ if board => {
                let query = crate::scene::gomoku::Query::read(packet)?;
                let exists=furniture_scene(key.0) && query.id>0 && sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM of_native_home_furniture WHERE room=$1 AND fid=$2 AND item=5044010)").bind(furniture_room(key)).bind(query.id).fetch_one(db).await?;
                match s.board(key, p, query, self.turn_ms, exists) {
                    crate::scene::gomoku::Answer::Frame(bytes) => {
                        p.send(packet.msg_id + 1, packet.packet_id, bytes)?
                    }
                    crate::scene::gomoku::Answer::Board(mut result, players) => {
                        let ids: Vec<_> = players.iter().map(|(id, _)| i64::from(*id)).collect();
                        let mut views = crate::social::public_briefs(db, s, &ids).await?;
                        for (uid, seated) in players {
                            if let Some(view) = views.remove(&uid) {
                                if seated {
                                    result.chest_players.push(view)
                                } else {
                                    result.watch_players.push(view)
                                }
                            }
                        }
                        send(p, 4610, packet.packet_id, result)?;
                    }
                }
            }
            2625 => self.resident(db, s, p, key, packet).await?,
            2611 | 2615 | 2617 | 2619 | 2621 | 2623 => self.schemes(db, s, p, key, packet).await?,
            1685 | 1687 | 1693 | 2205 => self.social(db, s, p, key, packet).await?,
            2747 => self.decor(db, s, p, key, packet).await?,
            1681 | 1683 | 2507 | 2509 => self.furniture_action(db, s, p, key, packet).await?,
            _ => return Ok(false),
        }
        Ok(true)
    }
}
