//! Periodic maintenance and ordered durable position checkpoints.
use super::Runtime;
use crate::{economy, network::Peer};
use prost::bytes::Bytes;
use std::{
    collections::HashMap,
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
        let mut previous = HashMap::new();
        loop {
            tokio::select! {_=shutdown.changed()=>return,_=tokio::time::sleep(Duration::from_secs(15))=>{}}
            self.accounts.prune_releases();
            if let Err(e) = self.refresh_abyss().await {
                eprintln!("abyss title refresh failed: {e}")
            }
            let peers = self.scene.active_peers();
            let mut latest = HashMap::with_capacity(peers.len());
            let mut changed = Vec::new();
            for group in peers.chunks(128) {
                // Reserve ordering before sampling so a later disconnect checkpoint
                // always wins. Yield between groups even when all poses are unchanged.
                let first = self
                    .pose_seq
                    .fetch_add(group.len() as u64, Ordering::Relaxed)
                    as i64;
                for (offset, peer) in group.iter().enumerate() {
                    if let Some(pose) = self.scene.pose(peer) {
                        let key = (i64::from(peer.player.uid), peer.player.epoch);
                        if previous.get(&key) != Some(&pose) {
                            changed.push((key, first + offset as i64, pose.clone()));
                        }
                        latest.insert(key, pose);
                    }
                }
                tokio::task::yield_now().await;
            }
            drop(peers);
            let mut committed = true;
            changed.sort_unstable_by_key(|row| row.0);
            for chunk in changed.chunks(256) {
                let mut uids = Vec::new();
                let mut epochs = Vec::new();
                let mut seqs = Vec::new();
                let mut scenes = Vec::new();
                let mut channels = Vec::new();
                let mut pos = Vec::new();
                let mut rot = Vec::new();
                for ((uid, epoch), seq, (s, c, p, r)) in chunk {
                    uids.push(*uid);
                    epochs.push(*epoch);
                    seqs.push(*seq);
                    scenes.push(*s as i32);
                    channels.push(i64::from(*c));
                    pos.push(p.to_vec());
                    rot.push(r.to_vec());
                }
                let result=sqlx::query("UPDATE of_native_players p SET scene=v.s,channel=v.c,position=v.p,rotation=v.r,pose_epoch=v.e,pose_seq=v.q,full_departure_epoch=NULL
                    FROM unnest($1::bigint[],$2::bigint[],$3::bigint[],$4::int[],$5::bigint[],$6::bytea[],$7::bytea[]) v(id,e,q,s,c,p,r)
                    WHERE p.uid=v.id AND (p.pose_epoch,p.pose_seq)<(v.e,v.q) AND (v.s<>100 OR p.full_departure_epoch IS DISTINCT FROM v.e)")
                    .bind(uids).bind(epochs).bind(seqs).bind(scenes).bind(channels).bind(pos).bind(rot).execute(&self.accounts.pool).await;
                if let Err(e) = result {
                    eprintln!("periodic pose checkpoint failed: {e}");
                    committed = false;
                    break;
                }
            }
            if committed {
                previous = latest
            }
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
        pose: Option<(u32, u32, Bytes, Bytes)>,
    ) -> Result<(), sqlx::Error> {
        if let Some((scene, channel, pos, rot)) = pose {
            let seq = self.pose_seq.fetch_add(1, Ordering::Relaxed) as i64;
            sqlx::query("UPDATE of_native_players SET scene=$3,channel=$4,position=$5,rotation=$6,pose_epoch=$2,pose_seq=$7,full_departure_epoch=NULL,
                treasure_fields=treasure_fields | (CASE WHEN $3::int BETWEEN 2 AND 5 THEN 1 << $3::int ELSE 0 END)
                WHERE uid=$1 AND (pose_epoch,pose_seq)<($2,$7) AND ($3<>100 OR full_departure_epoch IS DISTINCT FROM $2)")
                .bind(i64::from(peer.player.uid)).bind(peer.player.epoch).bind(scene as i32).bind(i64::from(channel))
                .bind(pos.as_ref()).bind(rot.as_ref()).bind(seq).execute(&self.accounts.pool).await?;
        }
        Ok(())
    }
}
