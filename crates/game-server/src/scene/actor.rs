//! Publish actor changes without exposing mutable room members to domain services.
use super::*;

impl Scene {
    pub fn remember_challenge(&self, p: &Peer, scene: u32, v: pb::ChallengeData) {
        p.field_bests
            .lock()
            .unwrap()
            .entry(scene)
            .or_default()
            .insert(v.challenge_id, v);
    }
    pub fn actor_snapshot(&self, p: &Peer) -> Option<pb::ScenePlayer> {
        let e = self.entry(p).ok()?;
        let c = e.cursor.lock().unwrap();
        let (_, room) = c.location.as_ref()?;
        let r = room.lock().unwrap();
        Some(r.members.get(&p.player.uid)?.view.clone())
    }

    pub(crate) fn consumable_change(
        &self,
        p: &Peer,
        kind: i32,
        ids: &[u32],
        added: bool,
    ) -> io::Result<()> {
        let entry = self.entry(p)?;
        let mut cursor = entry.cursor.lock().unwrap();
        if let Some(v) = &mut cursor.instance {
            let home = if kind == 2 {
                &mut v.home.food_buff_ids
            } else {
                &mut v.home.global_buff_ids
            };
            if added {
                for id in ids {
                    if !home.contains(id) {
                        home.push(*id)
                    }
                }
            } else {
                home.retain(|id| !ids.contains(id))
            }
        }
        let Some((_, room)) = &cursor.location else {
            return Ok(());
        };
        let mut room = room.lock().unwrap();
        let uid = p.player.uid;
        let own = room.members.get_mut(&uid).ok_or_else(gone)?;
        let state = if kind == 2 {
            &mut own.view.food_buff_ids
        } else {
            &mut own.view.global_buff_ids
        };
        if added {
            for id in ids {
                if !state.contains(id) {
                    state.push(*id)
                }
            }
        } else {
            state.retain(|id| !ids.contains(id))
        }
        let mut actor = pb::ScenePlayer::default();
        if kind == 2 {
            actor.food_buff_ids = ids.to_vec()
        } else {
            actor.global_buff_ids = ids.to_vec()
        }
        let action = match (kind, added) {
            (2, true) => 14,
            (2, false) => 15,
            (_, true) => 18,
            (_, false) => 19,
        };
        let notice = crate::network::Broadcast::new(1208, presence(uid, action, Some(actor)))?;
        if cursor.instance.is_some() {
            notice.offer(p);
        } else {
            room.offer_team(p.room_team(), None, &notice);
        }
        Ok(())
    }
    pub fn publish_dyes(
        &self,
        p: &Peer,
        updated: &[(u32, pb::SceneCharacterOutfitPreset)],
    ) -> io::Result<()> {
        if updated.is_empty() {
            return Ok(());
        }
        let apply = |view: &mut pb::ScenePlayer| {
            let Some(t) = view.team.as_mut() else {
                return false;
            };
            let mut changed = false;
            for member in [&mut t.char1, &mut t.char2, &mut t.char3]
                .into_iter()
                .flatten()
            {
                if let Some((_, look)) = updated.iter().find(|(id, _)| *id == member.char_id) {
                    member.outfit_preset = Some(look.clone());
                    changed = true;
                }
            }
            changed
        };
        {
            let connection = self.entry(p)?;
            let mut cursor = connection.cursor.lock().unwrap();
            if let Some(visit) = &mut cursor.instance {
                apply(&mut visit.home);
            }
        }
        self.update_actor_if(p, 4, apply)
    }
    pub fn rename(&self, peer: &Peer, name: &str, birthday: bool) {
        let uid = peer.player.uid;
        let Ok(entry) = self.entry(peer) else {
            // A successful 1511 can precede the first 1005. A replaced
            // session, however, must never update its successor's home.
            if self.online_peer(uid).is_none() {
                self.rename_garden(uid, name);
            }
            return;
        };
        let mut cursor = entry.cursor.lock().unwrap();
        let update = |actor: &mut pb::ScenePlayer| {
            name.clone_into(&mut actor.player_name);
            actor.is_birthday = birthday;
        };
        // Returning from a dungeon restores the saved public actor.
        if let Some(visit) = &mut cursor.instance {
            update(&mut visit.home);
        }
        if let Some((key, room)) = &cursor.location {
            let mut room = room.lock().unwrap();
            if let Some(member) = room
                .members
                .get_mut(&peer.player.uid)
                .filter(|m| m.peer.generation == peer.generation)
            {
                update(&mut member.view);
            }
            // Keep the owner's actor and home name atomic in the same 1016.
            // An instance retains the key but uses a separate private room.
            if *key == (9999, uid) && !public_channel(uid) && cursor.instance.is_none() {
                room.rename_garden(name);
                return;
            }
        }
        drop(cursor);
        self.rename_garden(uid, name);
    }

    pub fn update_training(&self, p: &Peer, id: u32, level: u32, max_level: u32) {
        let Ok(e) = self.entry(p) else { return };
        let cursor = e.cursor.lock().unwrap();
        let Some((_, room)) = &cursor.location else {
            return;
        };
        let mut room = room.lock().unwrap();
        if let Some(team) = room
            .members
            .get_mut(&p.player.uid)
            .and_then(|m| m.view.team.as_mut())
        {
            for c in [&mut team.char1, &mut team.char2, &mut team.char3]
                .into_iter()
                .flatten()
                .filter(|c| c.char_id == id)
            {
                c.char_lv = level;
                c.char_break_lv = max_level;
            }
        }
    }

    pub fn update_actor(
        &self,
        peer: &Peer,
        kind: i32,
        update: impl FnOnce(&mut pb::ScenePlayer),
    ) -> io::Result<()> {
        self.update_actor_if(peer, kind, |actor| {
            update(actor);
            true
        })
    }
    pub fn update_actor_if(
        &self,
        peer: &Peer,
        kind: i32,
        update: impl FnOnce(&mut pb::ScenePlayer) -> bool,
    ) -> io::Result<()> {
        self.update_equipment_view(peer, kind, false, update)
    }
    pub fn update_equipment_view(
        &self,
        peer: &Peer,
        kind: i32,
        exclude_owner: bool,
        update: impl FnOnce(&mut pb::ScenePlayer) -> bool,
    ) -> io::Result<()> {
        let connection = self.entry(peer)?;
        let cursor = connection.cursor.lock().unwrap();
        let (_, room) = cursor.location.as_ref().ok_or_else(gone)?;
        let mut room = room.lock().unwrap();
        let uid = peer.player.uid;
        let own = room.members.get_mut(&uid).ok_or_else(gone)?;
        let team_change = kind == pb::SceneActionType::UpdateTeam as i32;
        let previous = (team_change && cursor.instance.is_none() && peer.room_team() == 0)
            .then(|| crate::profile::roster::LegacyTeam::ids(own.view.team.as_ref()));
        if !update(&mut own.view) {
            return Ok(());
        }
        // Changing a teammate can change the projected leader on an older
        // client. Keep transport retry detection but send the next pose.
        if team_change {
            if let Some(record) = &mut own.last_record {
                record.reset_audience();
            }
            if let Some(before) = previous {
                use crate::profile::roster::{LegacyTeam, EXPLORER};
                let after = LegacyTeam::ids(own.view.team.as_ref());
                if before != after {
                    let visit = if before.contains(&EXPLORER) || after.contains(&EXPLORER) {
                        room.history.replace_actor(uid)
                    } else {
                        room.history.renew_visit()
                    };
                    room.members.get_mut(&uid).unwrap().public_visit = visit;
                }
            }
        }
        passengers::refresh(&mut room, peer.player.uid);
        publish_actor(&room, peer, kind, exclude_owner)
    }
}
