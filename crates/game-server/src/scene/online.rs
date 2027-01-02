//! Registry reads. Release each shard before inspecting session or room state.
use super::*;

/// A cheap generation-pinned view of a logged-in connection. Dereferencing
/// borrows the existing peer. Position/location reads still verify ownership.
pub(crate) struct OnlinePeer(Arc<Connection>);

impl std::ops::Deref for OnlinePeer {
    type Target = Peer;

    fn deref(&self) -> &Peer {
        &self.0.peer
    }
}

impl OnlinePeer {
    pub(crate) fn take_checkpoint_dirty(&self) -> bool {
        self.0
            .checkpoint_dirty
            .swap(false, std::sync::atomic::Ordering::AcqRel)
    }
}

impl Scene {
    // Keep the flag on the generation that actually wrote. A late departure
    // must never dirty a replacement session, even if both use the same uid.
    pub(crate) fn invalidate_checkpoint(&self, peer: &Peer) {
        if let Ok(conn) = self.entry(peer) {
            conn.checkpoint_dirty
                .store(true, std::sync::atomic::Ordering::Release);
        }
    }

    pub fn location(&self, peer: &Peer) -> Option<Key> {
        let e = self.entry(peer).ok()?;
        let cursor = e.cursor.lock().unwrap();
        cursor.location.as_ref().map(|(key, _)| *key)
    }

    /// Read the current nickname and room together. The login profile can
    /// predate a rename, and a transfer can replace the member between reads.
    pub(crate) fn online_summary(&self, peer: &Peer) -> Option<(Key, String)> {
        let entry = self.entry(peer).ok()?;
        let cursor = entry.cursor.lock().unwrap();
        let (key, room) = cursor.location.as_ref()?;
        let room = room.lock().unwrap();
        let member = room.members.get(&peer.player.uid)?;
        if member.peer.generation != peer.generation {
            return None;
        }
        Some((*key, member.view.player_name.clone()))
    }

    // A transfer must not interleave its snapshot with notices for the old scene.
    pub(crate) fn with_location(
        &self,
        peer: &Peer,
        publish: impl FnOnce(Key, bool) -> io::Result<()>,
    ) -> io::Result<()> {
        let Ok(entry) = self.entry(peer) else {
            return Ok(());
        };
        let cursor = entry.cursor.lock().unwrap();
        if let Some((key, _)) = cursor.location.as_ref() {
            publish(*key, cursor.instance.is_some())?;
        }
        Ok(())
    }

    /// Like active_peers, this is a rolling sample, not an admission decision.
    /// A count-only query should never clone every peer in the realm.
    pub(crate) fn active_count(&self) -> usize {
        self.players
            .iter()
            .map(|shard| shard.lock().unwrap().len())
            .sum()
    }

    pub(crate) fn active_peers(&self) -> Vec<OnlinePeer> {
        let mut peers = Vec::new();
        for shard in &self.players {
            peers.extend(shard.lock().unwrap().values().cloned().map(OnlinePeer));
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
