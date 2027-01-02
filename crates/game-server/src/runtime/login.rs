//! Complete the login sequence before accepting the next request.
use super::Runtime;
use crate::network::Peer;
use std::io;

impl Runtime {
    pub(super) async fn enter_world(&self, peer: &Peer, packet_id: u32) -> io::Result<()> {
        let pool = &self.accounts.pool;
        let plaza = crate::profile::departure_before_entry(pool, &self.scene, peer).await?;
        let peer = plaza.as_ref().unwrap_or(peer);
        self.housing
            .enter(pool, &self.scene, &self.profiles, peer, packet_id)
            .await
            .map_err(io::Error::other)?;
        self.dungeon
            .boss_mail(pool, peer, true)
            .await
            .map_err(io::Error::other)?;
        crate::management::poll_mail(pool, peer, crate::management::MailPoll::Login).await?;
        crate::management::update_notice(peer)?;
        if self.scene.location(peer).is_some_and(|(s, _)| s == 9999) {
            crate::story::entered_plaza(pool, peer)
                .await
                .map_err(io::Error::other)?;
        }
        self.chat
            .sync(&self.scene, peer)
            .await
            .map_err(io::Error::other)
    }
}
