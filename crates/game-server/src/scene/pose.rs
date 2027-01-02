//! The room owns the pose. Copy the small value while locked, encode only
//! when a protocol or persistence boundary actually requires bytes.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Pose {
    pub(crate) scene: u32,
    pub(crate) channel: u32,
    pub(crate) position: pb::Vector3,
    pub(crate) rotation: pb::Vector3,
}

impl Pose {
    /// Database only. Empty bytea means "use map spawn". Protobuf normally
    /// encodes the origin as empty too. Explicit x=0 preserves that position.
    pub(crate) fn stored_position(value: pb::Vector3) -> Vec<u8> {
        if value == pb::Vector3::default() {
            vec![0x08, 0]
        } else {
            value.encode_to_vec()
        }
    }

    fn read((scene, channel): Key, actor: &pb::ScenePlayer) -> Option<Self> {
        let lead = actor.team.as_ref()?.char1.as_ref()?;
        Some(Self {
            scene,
            channel,
            position: lead.pos.unwrap_or_default(),
            rotation: lead.rot.unwrap_or_default(),
        })
    }
}

impl Scene {
    pub(crate) fn pose_sample(&self, peer: &Peer) -> Option<Pose> {
        let entry = self.entry(peer).ok()?;
        let cursor = entry.cursor.lock().unwrap();
        let (key, room) = cursor.location.as_ref()?;
        if let Some(visit) = &cursor.instance {
            return Pose::read(*key, &visit.home);
        }
        let room = room.lock().unwrap();
        let member = room.members.get(&peer.player.uid)?;
        if member.peer.generation != peer.generation {
            return None;
        }
        Pose::read(*key, &member.view)
    }

    pub fn pose(&self, peer: &Peer) -> Option<(u32, u32, Bytes, Bytes)> {
        let p = self.pose_sample(peer)?;
        Some((p.scene, p.channel, wire(p.position), wire(p.rotation)))
    }
}
