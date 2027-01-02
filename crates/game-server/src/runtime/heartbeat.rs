//! Ordered work after the pong. Do not delay the pong behind a database poll.
use super::Runtime;
use crate::network::Peer;
use std::io;

impl Runtime {
    pub(super) async fn after_pong(&self, peer: &Peer) -> io::Result<()> {
        use crate::network::{Heartbeat, HeartbeatStep};
        let mut work = Heartbeat::new();
        self.profiles
            .ping_hud(&self.accounts.pool, &self.scene, peer)
            .await?;
        work.mark(HeartbeatStep::Hud);
        crate::management::fireworks::tick(peer, &self.scene)?;
        work.mark(HeartbeatStep::Fireworks);
        if self.scene.location(peer).is_some() {
            self.dungeon
                .boss_mail(&self.accounts.pool, peer, true)
                .await
                .map_err(io::Error::other)?;
        }
        work.mark(HeartbeatStep::BossMail);
        crate::management::poll_mail(
            &self.accounts.pool,
            peer,
            crate::management::MailPoll::Heartbeat,
        )
        .await?;
        work.mark(HeartbeatStep::Mail);
        self.profiles
            .after_ping(&self.accounts.pool, &self.scene, peer, &mut work)
            .await?;
        Ok(())
    }
}
