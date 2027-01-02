//! Registry reads. Release each shard before inspecting session or room state.
use super::*;

impl Scene {
    pub fn location(&self, peer: &Peer) -> Option<Key> {
        let e = self.entry(peer).ok()?;
        let cursor = e.cursor.lock().unwrap();
        cursor.location.as_ref().map(|(key, _)| *key)
    }
    // A transfer must not interleave its snapshot with notices for the old scene.
    pub(crate) fn with_location(
        &self,
        peer: &Peer,
        publish: impl FnOnce(Key, bool) -> io::Result<()>,
    ) -> io::Result<()> {
        let Ok(entry) = self.entry(peer) else { return Ok(()) };
        let cursor = entry.cursor.lock().unwrap();
        if let Some((key, _)) = cursor.location.as_ref() {
            publish(*key, cursor.instance.is_some())?;
        }
        Ok(())
    }

    pub fn active_peers(&self) -> Vec<Peer> {
        let mut peers = Vec::new();
        for shard in &self.players {
            peers.extend(shard.lock().unwrap().values().map(|p| p.peer.clone()));
        }
        peers
    }
    pub fn online_peer(&self, uid: u32) -> Option<Peer> {
        self.players[uid as usize % 64]
            .lock()
            .unwrap()
            .get(&uid)
            .map(|p| p.peer.clone())
    }
}
