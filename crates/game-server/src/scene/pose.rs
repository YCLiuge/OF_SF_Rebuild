//! Read the authoritative position for the current visit or a private instance return.
use super::*;

impl Scene {
    pub fn pose(&self, peer: &Peer) -> Option<(u32, u32, Bytes, Bytes)> {
        let e = self.entry(peer).ok()?;
        let cursor = e.cursor.lock().unwrap();
        let (key, room) = cursor.location.as_ref()?;
        if let Some(v) = &cursor.instance {
            let l = v.home.team.as_ref()?.char1.as_ref()?;
            return Some((
                key.0,
                key.1,
                wire(l.pos.unwrap_or_default()),
                wire(l.rot.unwrap_or_default()),
            ));
        }
        let room = room.lock().unwrap();
        let lead = room
            .members
            .get(&peer.player.uid)?
            .view
            .team
            .as_ref()?
            .char1
            .as_ref()?;
        Some((
            key.0,
            key.1,
            wire(lead.pos.unwrap_or_default()),
            wire(lead.rot.unwrap_or_default()),
        ))
    }
}
