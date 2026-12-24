use super::super::Key;
use crate::{network::{Broadcast, Peer}, profile::roster, proto as pb};
use anyhow::{ensure, Result};
use prost::Message;
use serde::{Deserialize, Serialize, Serializer};
use std::collections::BTreeMap;

pub(super) type View = BTreeMap<u32, Actor>;
type Vector = [i32; 4];
type Row = (u32, u32, u32, String, u32, u32, u32, Vector, Vector);

/// The WORLD/1 public avatar row. Only these fields cross the home node boundary.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(from = "Row")]
pub(super) struct Actor {
    pub uid: u32,
    pub room: Key,
    name: String,
    character: u32,
    level: u32,
    weapon: u32,
    position: Vector,
    rotation: Vector,
}

impl From<Row> for Actor {
    fn from(
        (uid, scene, channel, name, character, level, weapon, position, rotation): Row,
    ) -> Self {
        Self {
            uid,
            room: (scene, channel),
            name,
            character,
            level,
            weapon,
            position,
            rotation,
        }
    }
}

impl Serialize for Actor {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (
            self.uid,
            self.room.0,
            self.room.1,
            &self.name,
            self.character,
            self.level,
            self.weapon,
            self.position,
            self.rotation,
        )
            .serialize(serializer)
    }
}

fn coords(vector: Option<pb::Vector3>) -> Vector {
    let v = vector.unwrap_or_default();
    if v.decimal_places > 9 {
        [0; 4]
    } else {
        [v.x, v.y, v.z, v.decimal_places as i32]
    }
}

fn native([x, y, z, scale]: Vector) -> Option<pb::Vector3> {
    Some(pb::Vector3 {
        x,
        y,
        z,
        decimal_places: scale as u32,
    })
}

impl Actor {
    fn name(name: &str, uid: u32) -> String {
        let mut name: String = name.chars().take(64).filter(|c| *c >= ' ').collect();
        if name.is_empty() {
            name = uid.to_string();
        }
        name
    }

    pub fn capture(uid: u32, room: Key, name: &str, lead: &pb::SceneCharacter) -> Self {
        Self {
            uid,
            room,
            name: Self::name(name, uid),
            character: lead.char_id,
            level: lead.char_lv,
            weapon: lead.weapon_id,
            position: coords(lead.pos),
            rotation: coords(lead.rot),
        }
    }

    pub fn refresh(&mut self, room: Key, name: &str, lead: &pb::SceneCharacter) -> bool {
        let position = coords(lead.pos);
        let rotation = coords(lead.rot);
        let mut changed = self.room != room
            || self.character != lead.char_id
            || self.level != lead.char_lv
            || self.weapon != lead.weapon_id
            || self.position != position
            || self.rotation != rotation;
        if self.name != name {
            let normalized = Self::name(name, self.uid);
            if self.name != normalized {
                self.name = normalized;
                changed = true;
            }
        }
        if changed {
            self.room = room;
            self.character = lead.char_id;
            self.level = lead.char_lv;
            self.weapon = lead.weapon_id;
            self.position = position;
            self.rotation = rotation;
        }
        changed
    }

    pub fn validate(&self, range: (u32, u32)) -> Result<()> {
        ensure!(
            (range.0..=range.1).contains(&self.uid)
                && self.character != 0
                && !self.name.is_empty()
                && self.name.chars().count() <= 64
                && self.name.chars().all(|c| c >= ' ')
                && (0..=9).contains(&self.position[3])
                && (0..=9).contains(&self.rotation[3]),
            "invalid public actor"
        );
        Ok(())
    }

    fn same_appearance(&self, other: &Self) -> bool {
        self.name == other.name
            && self.character == other.character
            && self.level == other.level
            && self.weapon == other.weapon
    }

    fn player(&self) -> pb::ScenePlayer {
        pb::ScenePlayer {
            player_id: self.uid,
            player_name: self.name.clone(),
            team: Some(pb::SceneTeam {
                char1: Some(pb::SceneCharacter {
                    char_id: self.character,
                    // WORLD/1 carries no inventory. Build the same base model
                    // as a local actor with no saved wardrobe.
                    outfit_preset: Some(roster::issued_outfit(self.character)),
                    character_appearance: Some(pb::CharacterAppearance::default()),
                    char_lv: self.level,
                    weapon_id: self.weapon,
                    pos: native(self.position),
                    rot: native(self.rotation),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        }
    }
}

fn change(uid: u32, player: Option<pb::ScenePlayer>) -> pb::ServerSceneSyncData {
    pb::ServerSceneSyncData {
        player_id: uid,
        server_data: vec![pb::SceneServerData {
            action_type: if player.is_some() { 1 } else { 2 },
            player,
            ..Default::default()
        }],
    }
}

#[derive(Default)]
pub(super) struct Updates {
    changes: Vec<pb::ServerSceneSyncData>,
    movement: Vec<pb::SceneSyncData>,
}

pub(super) struct Frames {
    original: Vec<Broadcast>,
    ordinary: Option<Vec<Broadcast>>,
    legacy: Option<Vec<Broadcast>>,
}

impl Frames {
    pub(super) fn offer(&self, peer: &Peer, restored: bool) {
        let frames = super::super::fanout::select(
            peer, restored, &self.original, self.ordinary.as_ref(), self.legacy.as_ref(),
        );
        for frame in frames {
            frame.offer(peer);
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.original.len()
    }
}

impl Updates {
    pub fn before_restore(&mut self, previous: &View, next: &View) {
        for (uid, actor) in previous {
            if !next.get(uid).is_some_and(|current| actor.same_appearance(current)) {
                self.changes.push(change(*uid, None));
            }
        }
    }

    pub fn compare(&mut self, previous: &View, next: &View) {
        let Self { changes, movement } = self;
        for uid in previous.keys().filter(|uid| !next.contains_key(uid)) {
            changes.push(change(*uid, None));
        }
        for (uid, actor) in next {
            match previous.get(uid) {
                Some(old) if old == actor => {}
                Some(old) if old.same_appearance(actor) => movement.push(pb::SceneSyncData {
                    player_id: *uid,
                    data: vec![pb::PlayerRecorderData {
                        char_recorder_data_lst: vec![pb::CharacterRecorderData {
                            char_id: actor.character,
                            pos: native(actor.position),
                            rot: native(actor.rotation),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                }),
                old => {
                    if old.is_some() {
                        changes.push(change(*uid, None));
                    }
                    changes.push(change(*uid, Some(actor.player())));
                }
            }
        }
    }

    pub fn frames(mut self) -> Frames {
        let original = self.encode();
        // Federation carries only the lead. Project its ENTER and position
        // records together before applying the nine older retail fallbacks.
        let mut optional = false;
        for change in self.changes.iter_mut().flat_map(|row| &mut row.server_data) {
            if let Some(player) = &mut change.player {
                optional |= roster::project_player(player, true);
            }
        }
        for character in self.movement.iter_mut().flat_map(|actor| &mut actor.data)
            .flat_map(|record| &mut record.char_recorder_data_lst)
        {
            if character.char_id == roster::EXPLORER {
                character.char_id = roster::EXPLORER_FALLBACK;
                optional = true;
            }
        }
        let ordinary = optional.then(|| self.encode());
        let mut changed = false;
        for change in self.changes.iter_mut().flat_map(|row| &mut row.server_data) {
            if let Some(player) = &mut change.player {
                changed |= roster::scene_player(player);
            }
        }
        for character in self.movement.iter_mut().flat_map(|actor| &mut actor.data)
            .flat_map(|record| &mut record.char_recorder_data_lst)
        {
            let retail = roster::retail_id(character.char_id);
            changed |= retail != character.char_id;
            character.char_id = retail;
        }
        let legacy = changed.then(|| self.encode());
        Frames { original, ordinary, legacy }
    }

    fn encode(&self) -> Vec<Broadcast> {
        let mut out = Vec::new();
        for chunk in self.changes.chunks(128) {
            let body = pb::ServerSceneSyncDataNotice {
                status: 1,
                data: chunk.to_vec(),
            }
            .encode_to_vec();
            out.push(Broadcast::from_wire_ids(1208, body.into()));
        }
        for chunk in self.movement.chunks(128) {
            let body = pb::PlayerSceneSyncDataNotice {
                status: 1,
                data: chunk.to_vec(),
            }
            .encode_to_vec();
            out.push(Broadcast::from_wire_ids(1206, body.into()));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::Player;

    #[test]
    fn explorer_federated_model_and_positions_follow_the_receiver() {
        let uid = 2000001;
        let lead = pb::SceneCharacter { char_id: roster::EXPLORER, ..Default::default() };
        let actor = Actor::capture(uid, (9999, 1), "remote", &lead);
        let previous: View = [(uid, actor)].into();
        let mut next = previous.clone();
        next.get_mut(&uid).unwrap().position[0] = 818;
        let mut entered = Updates::default();
        entered.compare(&View::default(), &previous);
        let arrivals = entered.frames();
        let mut moved = Updates::default();
        moved.compare(&previous, &next);
        let poses = moved.frames();
        for (label, expected) in [
            ("", roster::EXPLORER_FALLBACK),
            ("5000-01-01-00-00-00", roster::EXPLORER_FALLBACK),
            ("5099-03-01-06-20-13", roster::EXPLORER),
        ] {
            let (mut viewer, mut out) = crate::scene::tests::peer(1000001, 1, 1);
            viewer.resource_version = std::sync::Arc::from(label);
            arrivals.offer(&viewer, roster::restored(label));
            poses.offer(&viewer, roster::restored(label));
            let entered = pb::ServerSceneSyncDataNotice::decode(out.try_recv().unwrap().body).unwrap();
            let actor = entered.data[0].server_data[0].player.as_ref().unwrap();
            let model = actor.team.as_ref().unwrap().char1.as_ref().unwrap();
            assert_eq!(model.char_id, expected);
            let outfit = model.outfit_preset.as_ref().unwrap();
            assert!(outfit.hair != 0 && outfit.clothes != 0);
            assert_eq!(*outfit, roster::issued_outfit(roster::EXPLORER_FALLBACK));
            let moved = pb::PlayerSceneSyncDataNotice::decode(out.try_recv().unwrap().body).unwrap();
            let record = &moved.data[0].data[0].char_recorder_data_lst[0];
            assert_eq!((record.char_id, record.pos.unwrap().x), (expected, 818));
            assert!(out.try_recv().is_err());
        }
    }

    #[test]
    fn explorer_federation_keeps_all_uids_and_slot_variants_across_frame_boundaries() {
        use crate::scene::tests::{drain, peer};
        let uid = 35000001;
        let previous: View = (0..129).map(|i| {
            let char_id = if i % 2 == 0 { roster::EXPLORER } else { 202003 };
            let lead = pb::SceneCharacter { char_id, ..Default::default() };
            (uid + i, Actor::capture(uid + i, (9999, 1), "remote", &lead))
        }).collect();
        let mut entered = Updates::default();
        entered.compare(&View::default(), &previous);
        let arrivals = entered.frames();
        let mut next = previous.clone();
        for (&id, actor) in &mut next {
            actor.position[0] = id as i32;
        }
        let mut movement = Updates::default();
        movement.compare(&previous, &next);
        let positions = movement.frames();
        for (label, models) in [
            ("", [roster::EXPLORER_FALLBACK, 202001]),
            ("5000-01-01-00-00-00", [roster::EXPLORER_FALLBACK, 202003]),
            ("5099-03-01-06-20-13", [roster::EXPLORER, 202003]),
        ] {
            let (mut viewer, mut out) = peer(1000001, 1, 1);
            viewer.resource_version = std::sync::Arc::from(label);
            arrivals.offer(&viewer, roster::restored(label));
            positions.offer(&viewer, roster::restored(label));
            let packets = drain(&mut out);
            assert_eq!(packets.iter().map(|p| p.msg_id).collect::<Vec<_>>(), [1208, 1208, 1206, 1206]);
            let entered: Vec<_> = packets[..2].iter().flat_map(|p| {
                pb::ServerSceneSyncDataNotice::decode(p.body.clone()).unwrap().data
            }).collect();
            let moved: Vec<_> = packets[2..].iter().flat_map(|p| {
                pb::PlayerSceneSyncDataNotice::decode(p.body.clone()).unwrap().data
            }).collect();
            assert_eq!((entered.len(), moved.len()), (129, 129));
            for (i, (arrival, position)) in entered.iter().zip(moved).enumerate() {
                let id = uid + i as u32;
                let model = models[i % 2];
                let actor = arrival.server_data[0].player.as_ref().unwrap();
                let lead = actor.team.as_ref().unwrap().char1.as_ref().unwrap();
                let pose = &position.data[0].char_recorder_data_lst[0];
                assert_eq!((arrival.player_id, actor.player_id, position.player_id), (id, id, id));
                assert_eq!((lead.char_id, pose.char_id, pose.pos.unwrap().x), (model, model, id as i32));
            }
        }
    }

    #[test]
    fn world_presence_and_motion_use_the_same_recipient_model() {
        let player = |uid| Player {
            uid,
            slot: uid.to_string(),
            name: format!("viewer-{uid}"),
            registered_at: 1,
            epoch: 1,
            explorer: false,
            timezone: 0,
            scene: 9999,
            channel: 1,
        };
        let (legacy, mut old) = Peer::for_test(player(1000001), 1);
        let (restored, mut current) = Peer::for_test(player(1000002), 2);
        let uid = 2000001;
        let lead = pb::SceneCharacter { char_id: 202004, ..Default::default() };
        let actor = Actor::capture(uid, (9999, 1), "arriving", &lead);
        let previous = [(uid, actor)].into();
        let mut entered = Updates::default();
        entered.compare(&View::default(), &previous);
        let entered = entered.frames();
        entered.offer(&legacy, false);
        entered.offer(&restored, true);
        let costume = |packet: crate::wire::Packet| {
            let msg = pb::ServerSceneSyncDataNotice::decode(packet.body).unwrap();
            msg.data[0].server_data[0].player.as_ref().unwrap().team.as_ref().unwrap().char1.clone().unwrap()
        };
        let old_model = costume(old.try_recv().unwrap());
        assert_eq!(old_model.char_id, 202001);
        assert_eq!(old_model.outfit_preset.unwrap().clothes, 4022013);
        let current_model = costume(current.try_recv().unwrap());
        assert_eq!(current_model.char_id, 202004);
        let outfit = current_model.outfit_preset.unwrap();
        assert_eq!((outfit.hat, outfit.hair, outfit.clothes), (4022041, 4022042, 4022043));
        assert!(current_model.character_appearance.is_some());

        let mut next = previous.clone();
        next.get_mut(&uid).unwrap().position[0] = 405;
        let mut moved = Updates::default();
        moved.compare(&previous, &next);
        let moved = moved.frames();
        moved.offer(&legacy, false);
        moved.offer(&restored, true);
        for (out, expected) in [(&mut old, 202001), (&mut current, 202004)] {
            let notice = pb::PlayerSceneSyncDataNotice::decode(out.try_recv().unwrap().body).unwrap();
            let record = &notice.data[0].data[0].char_recorder_data_lst[0];
            assert_eq!((record.char_id, record.pos.unwrap().x), (expected, 405));
        }
    }
}
