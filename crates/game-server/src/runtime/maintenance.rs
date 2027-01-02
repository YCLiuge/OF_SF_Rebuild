//! Periodic maintenance and ordered durable position checkpoints.
mod checkpoints;
use super::Runtime;
use crate::scene::Pose;
use crate::{economy, network::Peer};
use checkpoints::Checkpoints;
use std::{
    sync::{atomic::Ordering, Arc},
    time::Duration,
};

impl Runtime {
    pub async fn maintain(self: Arc<Self>, shutdown: tokio::sync::watch::Receiver<bool>) {
        tokio::join!(
            self.maintain_periodic(shutdown.clone()),
            crate::management::banners::run(&self, shutdown.clone()),
            crate::identities::watch_changes(&self.accounts.pool, shutdown.clone()),
            crate::scene::actions::run_timers(&self.accounts.pool, &self.scene, shutdown)
        );
    }
    async fn maintain_periodic(&self, mut shutdown: tokio::sync::watch::Receiver<bool>) {
        let mut poses = Checkpoints::default();
        loop {
            tokio::select! {_=shutdown.changed()=>return,_=tokio::time::sleep(Duration::from_secs(15))=>{}}
            self.accounts.prune_releases();
            if let Err(e) = self.refresh_abyss().await {
                eprintln!("abyss title refresh failed: {e}")
            }
            poses.checkpoint_changed(self).await;
            if let Err(e)=sqlx::query("DELETE FROM of_native_tickets WHERE digest IN (SELECT digest FROM of_native_tickets WHERE expires<=now() LIMIT 4096 FOR UPDATE SKIP LOCKED)").execute(&self.accounts.pool).await{
                eprintln!("expired ticket cleanup failed: {e}");
            }
            if let Err(e)=sqlx::query("DELETE FROM of_native_import_previews WHERE uid IN (SELECT uid FROM of_native_import_previews WHERE expires<=now() ORDER BY expires LIMIT 256 FOR UPDATE SKIP LOCKED)").execute(&self.accounts.pool).await{eprintln!("expired personal import preview cleanup failed: {e}");}
            if let Err(e) = economy::payments::prune(&self.accounts.pool).await {
                eprintln!("retired receipt cleanup failed: {e}");
            }
            if let Err(e) =
                crate::management::moonspots::expire(&self.accounts.pool, &self.scene).await
            {
                eprintln!("wish beacon cleanup failed: {e}");
            }
        }
    }
    pub(super) async fn checkpoint(
        &self,
        peer: &Peer,
        pose: Option<Pose>,
        final_save: bool,
    ) -> Result<(), sqlx::Error> {
        let Some(pose) = pose else { return Ok(()) };
        let seq = self.pose_seq.fetch_add(1, Ordering::Relaxed) as i64;
        let session = (i64::from(peer.player.uid), peer.player.epoch);
        let write = || checkpoints::write_single(&self.accounts.pool, session, seq, pose);
        if final_save {
            return checkpoints::write_final(write).await;
        }
        // Dropping a SQL future does not prove its transaction rolled back.
        // Invalidate on every transfer exit, including timeout and error.
        let _invalidate = InvalidatePose(self, peer);
        write().await
    }
}

struct InvalidatePose<'a>(&'a Runtime, &'a Peer);

impl Drop for InvalidatePose<'_> {
    fn drop(&mut self) {
        self.0.scene.invalidate_checkpoint(self.1);
    }
}
