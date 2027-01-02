//! A transfer first sends the destination, then finishes the old room's
//! work in the same session lane. Keep the order visible in diagnostics.
use super::Runtime;
use crate::{
    network::{Peer, Transfer, TransferStep},
    wire::Packet,
};

impl Runtime {
    pub(super) async fn change_channel(&self, peer: &Peer, req: &Packet) -> anyhow::Result<()> {
        let pool = &self.accounts.pool;
        let mut work = Transfer::new();
        let source = self.scene.location(peer);
        if !self.housing.transfer(pool, &self.scene, peer, req).await? {
            self.scene.handle(peer, req)?;
        }
        work.mark(TransferStep::Destination);
        let destination = self.scene.location(peer);
        if let Some(old) = source.filter(|old| Some(*old) != destination) {
            *peer.field_challenge.lock().unwrap() = None;
            crate::dungeon::field::depart(pool, peer, old.0).await?;
            crate::multiplayer::service()?
                .departed(pool, &self.scene, peer, old, false)
                .await?;
            self.housing
                .leave(pool, &self.scene, peer, old, false)
                .await?;
        }
        work.mark(TransferStep::Departure);
        self.checkpoint(peer, self.scene.pose_sample(peer), false).await?;
        work.mark(TransferStep::Checkpoint);
        if source.is_some_and(|(s, _)| s != 9999) && destination.is_some_and(|(s, _)| s == 9999) {
            crate::story::entered_plaza(pool, peer).await?;
            self.scene.plaza_hud(peer);
        }
        work.mark(TransferStep::Plaza);
        self.chat.sync_public(&self.scene, peer, 0).await?;
        work.mark(TransferStep::Chat);
        let entered_plaza = self.scene.take_plaza_deposit(peer);
        if let (Some((before, _)), Some((after, _))) = (source, destination) {
            if before != after || entered_plaza {
                crate::story::directory::entered(pool, &self.scene, peer, before, after).await?;
            }
        }
        work.mark(TransferStep::Story);
        if entered_plaza {
            crate::dungeon::bag::on_plaza(pool, peer).await?;
        }
        work.mark(TransferStep::Deposit);
        Ok(())
    }
}
