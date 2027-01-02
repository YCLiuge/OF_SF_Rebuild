//! Join, detach and switch rooms while the session cursor pins the visit.
use super::*;

// First authored Born entry from 1.1.12 ScenesConfigAsset, scaled in native units.
pub(super) fn spawn(scene: u32) -> Option<(pb::Vector3, pb::Vector3)> {
    let (x, y, z, rot) = match scene {
        100 => (-22, 916, 982, 18630),
        9999 => (2415, -1, 959, 4435),
        1 => (638, 98, 4821, 27000),
        2 => (-1275, 16708, 6381, 14842),
        3 => (-676, 5815, -64, 9190),
        4 => (5846, 42729, 628, 32762),
        5 => (-3110, 20844, 700, 11489),
        1000 => (605, 1387, 2765, 18000),
        1001 => (-3929, 1435, -2518, 1675),
        1002 => (709, 2620, 502, 4036),
        1003 => (2942, 140, -4363, 27000),
        _ => return None,
    };
    Some((
        pb::Vector3 {
            x,
            y,
            z,
            ..Default::default()
        },
        pb::Vector3 {
            y: rot,
            ..Default::default()
        },
    ))
}

fn place(
    peer: &Peer,
    mut actor: pb::ScenePlayer,
    scene: u32,
    pose: Option<(Bytes, Bytes)>,
) -> io::Result<pb::ScenePlayer> {
    let (mut pos, mut rot) = spawn(scene).ok_or_else(gone)?;
    if let Some((p, r)) = pose {
        pos = pb::Vector3::decode(p).map_err(bad)?;
        rot = pb::Vector3::decode(r).map_err(bad)?;
    }
    actor.player_id = peer.player.uid;
    if actor.player_name.is_empty() {
        actor.player_name.clone_from(&peer.player.name)
    }
    let team = actor.team.as_mut().ok_or_else(gone)?;
    for member in [&mut team.char1, &mut team.char2, &mut team.char3]
        .into_iter()
        .flatten()
    {
        member.pos = Some(pos);
        member.rot = Some(rot);
    }
    Ok(actor)
}

impl Scene {
    pub(super) fn detach(
        &self,
        room: &RoomRef,
        peer: &Peer,
        same_scene: bool,
    ) -> Option<pb::ScenePlayer> {
        let mut members = room.lock().unwrap();
        let own = members.members.get(&peer.player.uid)?;
        if own.peer.generation != peer.generation {
            return None;
        }
        if same_scene {
            furniture_view::clear(&members, peer);
        }
        crate::economy::life::fishing::cancel_on_departure(peer);
        gomoku::depart(&mut members, peer.player.uid);
        actions::depart(&mut members, peer.player.uid);
        chairs::depart(&mut members, peer.player.uid);
        passengers::depart(&mut members, peer.player.uid);
        let old = members.members.remove(&peer.player.uid).unwrap();
        if peer.room_team() == 0 {
            members.history.record(peer.player.uid, false);
            self.mod_member_changed(&mut members, peer.player.uid, old.mod_generation, false);
        }
        publish_departure(&members, peer);
        Some(old.view)
    }
    pub(super) fn attach(
        &self,
        peer: &Peer,
        cursor: &mut Cursor,
        key: Key,
        view: pb::ScenePlayer,
        reply: Option<(u32, Bytes)>,
    ) -> io::Result<()> {
        let (room, left) = self.rooms.enter(key, peer);
        if let Some(left) = left {
            cursor.like_budget = left;
        } else if cursor.location.as_ref().is_none_or(|(old, _)| *old != key) {
            cursor.like_budget = 0;
        }
        cursor.boss_return = None;
        cursor.room_access = self.mod_revision();
        cursor.location = Some((key, room.clone()));
        let mut members = crate::network::perf::ATTACH.lock(&room, true);
        let public_visit = if peer.room_team() == 0 {
            members.history.record(peer.player.uid, true)
        } else {
            0
        };
        members.members.insert(
            peer.player.uid,
            Member {
                peer: peer.clone(),
                public_visit,
                mod_generation: cursor.room_access,
                restored: crate::profile::roster::restored(&peer.resource_version),
                view,
                seat: None,
                mount: None,
                last_record: None,
            },
        );
        if peer.room_team() == 0 {
            self.mod_member_changed(&mut members, peer.player.uid, cursor.room_access, true);
        }
        if cursor.mod_consent.is_some() {
            self.mod_access_changed();
        }
        if let Some((packet, body)) = reply {
            peer.send(1202, packet, body)?;
        }
        send_snapshot(&members, key, peer, cursor)?;
        if peer.room_team() == 0
            && cursor.instance.is_none()
            && crate::economy::permanent::moon_scene_has_collectibles(key.0)
        {
            // Retail applies SceneData before dispatching queued notices during a scene load.
            cursor.refresh_moons(peer, crate::economy::game_day::today())?;
        }
        actions::enter_pairs(&members, peer)?;
        publish_actor(&members, peer, pb::SceneActionType::Enter as i32, true)
    }
    pub fn join_actor_with_device(
        &self,
        peer: &Peer,
        actor: pb::ScenePlayer,
        pose: Option<(Bytes, Bytes)>,
        packet_id: u32,
        world: u32,
        saved: impl Into<IntroSource>,
    ) -> io::Result<()> {
        let saved = saved.into();
        let mut dungeons = BTreeMap::new();
        for raw in saved.2 {
            let d = pb::DungeonData::decode(raw.as_slice()).map_err(bad)?;
            dungeons.insert(d.dungeon_id, d);
        }
        let overlay = pb::SceneData::decode(saved.1.as_deref().unwrap_or_default()).map_err(bad)?;
        let key = (peer.player.scene, peer.player.channel);
        let view = place(peer, actor, key.0, pose)?;
        let entry = self.players[peer.player.uid as usize % 64]
            .lock()
            .unwrap()
            .entry(peer.player.uid)
            .or_insert_with(|| {
                Arc::new(Connection {
                    generation: peer.generation,
                    checkpoint_dirty: std::sync::atomic::AtomicBool::new(true),
                    peer: peer.clone(),
                    cursor: Mutex::new(Cursor {
                        loading: Default::default(),
                        snapshot_tod: Default::default(),
                        paused_public: Default::default(),
                        like_budget: 0,
                        hud: Hud::default(),
                        instance: None,
                        boss_return: None,
                        dungeons,
                        deposit_after_transfer: false,
                        location: None,
                        intro_device: saved.0,
                        intro_overlay: overlay,
                        moon_notice_day: None,
                        room_access: 0,
                        world_access: self.mod_revision(),
                        mod_consent: None,
                        world: if world_channel(world) {
                            world
                        } else {
                            crate::management::rules::active().world_min
                        },
                    }),
                })
            })
            .clone();
        if entry.generation != peer.generation {
            return Err(gone());
        }
        let mut cursor = entry.cursor.lock().unwrap();
        if let Some((current, room)) = &cursor.location {
            send_snapshot(&room.lock().unwrap(), *current, peer, &cursor)?;
        } else {
            self.attach(peer, &mut cursor, key, view, None)?;
        }
        self.chat_join(peer, &cursor, packet_id)
    }
    pub fn finish_login(&self, peer: &Peer) -> io::Result<()> {
        let entry = self.entry(peer)?;
        let cursor = entry.cursor.lock().unwrap();
        let (_, room) = cursor.location.as_ref().ok_or_else(gone)?;
        let room = room.lock().unwrap();
        let member = room.members.get(&peer.player.uid).ok_or_else(gone)?;
        let mut actor = member.view.clone();
        if !crate::profile::roster::explorer_enabled(&peer.resource_version) {
            crate::profile::roster::project_player(&mut actor, member.restored);
        }
        peer.send(1208, 0, presence(peer.player.uid, 1, Some(actor)))?;
        // An in-progress show supplies its own clock in 1016. Sending the
        // ordinary world clock here would undo it until the show ends.
        let mut clock = presence_data(0, 20, None);
        clock.server_data[0].tod_time = cursor.snapshot_tod.get();
        peer.send(
            1208,
            0,
            wire(pb::ServerSceneSyncDataNotice {
                status: 1,
                data: vec![clock],
            }),
        )
    }

    pub fn leave(&self, peer: &Peer) {
        self.rooms.cancel_stage(peer);
        let mut players = self.players[peer.player.uid as usize % 64].lock().unwrap();
        if !players
            .get(&peer.player.uid)
            .is_some_and(|p| p.generation == peer.generation)
        {
            return;
        }
        let e = players.remove(&peer.player.uid).unwrap();
        drop(players);
        let mut cursor = e.cursor.lock().unwrap();
        if cursor.mod_consent.take().is_some() {
            self.mod_access_changed();
        }
        if let Some((key, room)) = cursor.location.take() {
            self.detach(&room, peer, false);
            // A disconnected deck actor departs only from the private
            // audience. Retire the marker after detach, never before it.
            if peer
                .deck_active
                .swap(false, std::sync::atomic::Ordering::AcqRel)
            {
                peer.mp_room.store(0, std::sync::atomic::Ordering::Release);
            }
            self.rooms.release(key, peer);
            self.unsubscribe_nearby(peer, key);
        }
        self.unsubscribe_world(peer, cursor.world);
    }
    pub(super) fn transfer(&self, peer: &Peer, packet: &Packet) -> io::Result<()> {
        let req = pb::ChangeSceneChannelReq::decode(packet.body.clone()).map_err(bad)?;
        let e = self.entry(peer)?;
        let cursor = e.cursor.lock().unwrap();
        let (oldkey, _) = cursor.location.as_ref().ok_or_else(gone)?;
        let oldkey = *oldkey;
        let channel = if req.channel_label != 0 {
            req.channel_label
        } else if public_channel(oldkey.1) {
            oldkey.1
        } else {
            crate::management::rules::active().public_min
        };
        let channel = if req.scene_id == 9999
            && req.target_player_label != 0
            && (req.channel_label == 0 || req.channel_label == req.target_player_label)
        {
            req.target_player_label
        } else if req.channel_label == 0 && req.scene_id == oldkey.0 {
            oldkey.1
        } else {
            channel
        };
        let key = (req.scene_id, channel);
        let mut status = if spawn(key.0).is_none() { 3 } else { 1 };
        // Private rooms default to owner-only until their PG permission model opens them.
        if !public_channel(key.1) && (key.0 != 9999 || key.1 != peer.player.uid) {
            status = 236;
        }
        if req.target_player_label != 0 && req.target_player_label != peer.player.uid {
            status = 236;
        }
        drop(cursor);
        self.transfer_selected(peer, packet.packet_id, key, status, req.target_player_label)
    }

    pub fn transfer_selected(
        &self,
        peer: &Peer,
        packet_id: u32,
        key: Key,
        status: i32,
        target: u32,
    ) -> io::Result<()> {
        let e = self.entry(peer)?;
        let mut cursor = e.cursor.lock().unwrap();
        let (oldkey, _) = cursor.location.as_ref().ok_or_else(gone)?;
        let oldkey = *oldkey;
        let reply = wire(pb::ChangeSceneChannelRsp {
            status,
            scene_id: if status == 1 { key.0 } else { 0 },
            channel_id: if status == 1 { key.1 } else { 0 },
            channel_label: if status == 1 { key.1 } else { 0 },
            target_player_id: if status == 1 { target } else { 0 },
            ..Default::default()
        });
        if status != 1 {
            return peer.send(1202, packet_id, reply);
        }
        cursor.deposit_after_transfer = key.0 == 9999;
        let old = &cursor.location.as_ref().ok_or_else(gone)?.1;
        if key == oldkey {
            let r = old.lock().unwrap();
            peer.send(1202, packet_id, reply)?;
            send_snapshot(&r, key, peer, &cursor)?;
            drop(r);
            return self.near_history(peer, &cursor);
        }
        let view = self.detach(old, peer, oldkey.0 == key.0).ok_or_else(gone)?;
        self.rooms.release(oldkey, peer);
        *peer.active_flag.lock().unwrap() = None;
        self.unsubscribe_nearby(peer, oldkey);
        let view = place(peer, view, key.0, None)?;
        self.attach(peer, &mut cursor, key, view, Some((packet_id, reply)))?;
        self.near_history(peer, &cursor)
    }
}
