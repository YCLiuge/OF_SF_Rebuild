//! Route one authenticated request in its owner's ordered session lane.
use super::Runtime;
use crate::{economy, message_ids, network::Peer, proto as pb, wire::Packet};
use prost::{bytes::Bytes, Message};
use std::io;

impl Runtime {
    pub(super) async fn handle_packet(&self, peer: &Peer, req: Packet) -> io::Result<()> {
        use crate::routes::{domain, Domain};
        if let Some(extension) = &self.mod_extension {
            if extension.game_control(&self.scene, peer, &req)? {
                self.deck.check_consent(peer);
                return Ok(());
            }
        }
        // Deck admission shares this session's existing ordered dispatch lane.
        // Logout still has to revoke the resume grant and deliver the final 1010.
        if req.msg_id != 1009 && peer.deck_active.load(std::sync::atomic::Ordering::Acquire) {
            return if req.msg_id == 1007 { crate::network::pong(peer,&req) } else { Ok(()) };
        }
        if crate::dungeon::challenge::intercepted(peer, &req)? {
            return Ok(());
        }
        let mut route = domain(req.msg_id);
        if matches!(req.msg_id, 1851 | 1745 | 1747) && self.scene.dungeon(peer).is_some() {
            route = Some(Domain::Dungeon);
        }
        if matches!(req.msg_id, 1745 | 1747)
            && self.scene.location(peer).is_some_and(|k| k.0 != 100)
        {
            route = Some(Domain::Dungeon);
        }
        self.telemetry.received(peer.player.uid);
        if route == Some(Domain::Plaza) || req.msg_id == 1951 {
            self.telemetry.plaza_received(peer.player.uid, req.msg_id);
        }
        if req.msg_id == 1201 {
            return self.change_channel(peer, &req).await.map_err(io::Error::other);
        }
        if route == Some(Domain::Scene) && self.scene.handle(peer, &req)? {
            if req.msg_id == 1007 {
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
            }
            return Ok(());
        }
        if crate::profile::roster::blocked_request(&req, &peer.resource_version)? {
            // All of these native replies use field one for status. Do not
            // echo an unsupported role in a failed request or replay a receipt.
            let reply = pb::UpdateTeamRsp { status: pb::StatusCode::BadReq as i32 };
            return peer.send(req.msg_id + 1, req.packet_id, reply.encode_to_vec().into());
        }
        let pool = &self.accounts.pool;
        if req.msg_id == 1933
            && crate::management::gm_command(pool, &self.scene, peer, &req).await?
        {
            return Ok(());
        }
        if req.msg_id == 1005 {
            self.housing
                .enter(pool, &self.scene, &self.profiles, peer, req.packet_id)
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
            return self
                .chat
                .sync(&self.scene, peer)
                .await
                .map_err(io::Error::other);
        }
        if matches!(route, Some(Domain::Life | Domain::Recovery | Domain::Economy)) {
            economy::recovery::refresh_energy(pool, peer).await.map_err(io::Error::other)?;
        }
        let handled = match route {
            Some(Domain::Plaza) => {
                crate::scene::actions::handle(pool, &self.scene, peer, &req)
                    .await
                    .map_err(io::Error::other)?;
                true
            }
            Some(Domain::Operator) => {
                crate::management::game_operation(pool, &self.scene, peer, &req).await?
            }
            Some(Domain::Profile) if req.msg_id == 2695 => {
                crate::accounts::secondary::handle(pool, peer, &req)
                    .await
                    .map_err(io::Error::other)?;
                true
            }
            Some(Domain::Profile) => {
                let _home = match req.msg_id {
                    1657 | 1659 | 1661 => Some(self.housing.resident_gate(peer.player.uid).await),
                    _ => None,
                };
                self.profiles.handle(pool, &self.scene, peer, &req).await?
            }
            Some(Domain::Dungeon) => {
                let entered =
                    matches!(req.msg_id, 1335 | 1331) && self.scene.dungeon(peer).is_none();
                let handled = self
                    .dungeon
                    .handle(pool, &self.scene, peer, &req)
                    .await
                    .map_err(io::Error::other)?;
                if entered && self.scene.dungeon(peer).is_some() {
                    if let Some(key) = self.scene.location(peer) {
                        crate::dungeon::field::depart(pool, peer, key.0)
                            .await
                            .map_err(io::Error::other)?;
                        self.housing
                            .leave(pool, &self.scene, peer, key, false)
                            .await
                            .map_err(io::Error::other)?;
                        crate::multiplayer::service()
                            .map_err(io::Error::other)?
                            .departed(pool, &self.scene, peer, key, false)
                            .await
                            .map_err(io::Error::other)?;
                    }
                }
                handled
            }
            Some(Domain::Housing) => self
                .housing
                .handle(pool, &self.scene, peer, &req)
                .await
                .map_err(io::Error::other)?,
            Some(Domain::Multiplayer) => {
                crate::multiplayer::service()
                    .map_err(io::Error::other)?
                    .handle(pool, &self.scene, peer, &req)
                    .await
                    .map_err(io::Error::other)?;
                if matches!(req.msg_id, 2406 | 2445) {
                    self.deck.native_party(peer, pool).await;
                }
                true
            }
            Some(Domain::Chat) => self
                .chat
                .handle(&self.scene, peer, &req)
                .await
                .map_err(io::Error::other)?,
            Some(Domain::Story) => crate::story::handle(pool, &self.scene, peer, &req)
                .await
                .map_err(io::Error::other)?,
            Some(Domain::Social) => {
                crate::social::handle(pool, &self.scene, peer, &req, &self.social)
                    .await
                    .map_err(io::Error::other)?
            }
            Some(Domain::Training) => self
                .training
                .handle(pool, &self.scene, peer, &req)
                .await
                .map_err(io::Error::other)?,
            Some(Domain::Life) => {
                let out = economy::life::handle(pool, &self.scene, peer, &req)
                    .await
                    .map_err(io::Error::other)?;
                for (id, pid, body) in out {
                    peer.send(id, pid, body.into())?;
                }
                true
            }
            Some(Domain::Gear) => crate::economy::gear::handle(pool, &self.scene, peer, &req)
                .await
                .map_err(io::Error::other)?,
            Some(Domain::Achievements) => crate::progress::book::handle(pool, peer, &req)
                .await
                .map_err(io::Error::other)?,
            Some(Domain::Recovery) if req.msg_id == 2602 => {
                economy::prayer::exchange(pool, peer, &req)
                    .await
                    .map_err(io::Error::other)?
            }
            Some(Domain::Recovery) => economy::recovery::handle(pool, peer, &req)
                .await
                .map_err(io::Error::other)?,
            _ => false,
        };
        if handled {
            return Ok(());
        }
        if matches!(req.msg_id, 1741 | 1851) {
            let out = if req.msg_id == 1741 {
                economy::life::field::collect(pool, &self.scene, peer, &req).await
            } else {
                economy::life::field::ground::request(pool, &self.scene, peer, &req).await
            }
            .map_err(io::Error::other)?;
            for (id, packet, body) in out {
                peer.send(id, packet, body.into())?;
            }
            return Ok(());
        }
        if matches!(route, Some(Domain::Economy | Domain::Recruit)) {
            if req.msg_id == 1959
                && self
                    .profiles
                    .use_consumable(pool, &self.scene, peer, &req)
                    .await
                    .map_err(io::Error::other)?
            {
                return Ok(());
            }
            if matches!(req.msg_id, 2681 | 2683 | 2685 | 2689) {
                let out = economy::wishes::handle(pool, &self.scene, peer, &req)
                    .await
                    .map_err(io::Error::other)?;
                for (id, no, body) in out {
                    peer.send(id, no, body.into())?;
                }
                return Ok(());
            }
            if matches!(
                req.msg_id,
                1819 | 1821
                    | 1823
                    | 1825
                    | 1827
                    | 1829
                    | 1833
                    | 1835
                    | 1837
                    | 1839
                    | 1841
                    | 1843
                    | 1891
                    | 1893
            ) {
                return economy::investigation::handle(pool, &self.scene, peer, &req)
                    .await
                    .map_err(io::Error::other);
            }
            if matches!(req.msg_id, 1645 | 1647 | 1651 | 1653 | 1655 | 2301) {
                return economy::dye::handle(pool, &self.scene, peer, &req)
                    .await
                    .map_err(io::Error::other);
            }
            if matches!(req.msg_id, 1121 | 1125) {
                self.dungeon
                    .boss_mail(pool, peer, false)
                    .await
                    .map_err(io::Error::other)?;
                crate::management::poll_mail(pool, peer, crate::management::MailPoll::Inbox)
                    .await?;
            }
            let uid = i64::from(peer.player.uid);
            let epoch = peer.player.epoch.to_string();
            let frames = if matches!(req.msg_id, 1479 | 1481 | 1483 | 1485 | 2575 | 2577 | 2581) {
                Some(
                    economy::permanent::field_request(pool, &self.scene, peer, &req)
                        .await
                        .map_err(io::Error::other)?,
                )
            } else if let Some(frames) = economy::permanent::try_full(pool, peer, &req)
                .await
                .map_err(io::Error::other)?
            {
                Some(frames)
            } else if matches!(req.msg_id, 4521 | 4523 | 4525 | 4527) {
                Some(
                    economy::treasure_request(pool, &self.scene, peer, &req)
                        .await
                        .map_err(io::Error::other)?,
                )
            } else if matches!(req.msg_id, 4531 | 4533 | 4535 | 4541) {
                Some(
                    economy::pet_request(pool, &self.scene, peer, &req)
                        .await
                        .map_err(io::Error::other)?,
                )
            } else if matches!(req.msg_id, 2252 | 2254 | 4511 | 4513) {
                Some(
                    economy::referral_request(pool, peer, req.msg_id, req.packet_id, &req.body)
                        .await
                        .map_err(io::Error::other)?,
                )
            } else if matches!(req.msg_id, 4501 | 4503) {
                let plaza = self
                    .scene
                    .location(peer)
                    .is_some_and(|(scene, _)| scene == 9999)
                    && self.scene.dungeon(peer).is_none();
                Some(
                    economy::sandbag_request(
                        pool,
                        peer,
                        req.msg_id,
                        req.packet_id,
                        &req.body,
                        plaza,
                    )
                    .await
                    .map_err(io::Error::other)?,
                )
            } else if req.msg_id == 1991 {
                Some(
                    economy::newcomer_request(pool, peer, &req)
                        .await
                        .map_err(io::Error::other)?,
                )
            } else if matches!(req.msg_id, 1995 | 4515) {
                Some(
                    economy::regular_request(
                        pool,
                        uid,
                        peer.player.epoch,
                        req.msg_id,
                        req.packet_id,
                        &req.body,
                        &peer.resource_version,
                        &peer.client_version,
                    )
                    .await
                    .map_err(io::Error::other)?,
                )
            } else if route == Some(Domain::Recruit) {
                let scene = self.scene.location(peer).map(|(map, _)| map);
                economy::recruit(
                    pool,
                    uid,
                    &epoch,
                    req.msg_id,
                    req.packet_id,
                    &req.body,
                    &peer.resource_version,
                    &peer.client_version,
                    scene,
                )
                .await
                .map_err(io::Error::other)?
            } else {
                economy::handle_session(pool, uid, &epoch, req.msg_id, req.packet_id, &req.body, &peer.resource_version)
                    .await
                    .map_err(io::Error::other)?
            };
            if let Some(packets) = frames {
                if matches!(req.msg_id, 2151 | 3001) {
                    economy::gear::sync_rewarded_inscriptions(&self.scene, peer, &packets)?;
                }
                for (id, pid, data) in packets {
                    peer.send(id, pid, data.into())?
                }
                return Ok(());
            }
        }
        if req.msg_id == 1009 {
            pb::PlayerOfflineReq::decode(req.body).map_err(io::Error::other)?;
            sqlx::query(
                "DELETE FROM of_native_tickets WHERE uid=$1 AND kind='resume' AND epoch=$2",
            )
            .bind(i64::from(peer.player.uid))
            .bind(peer.player.epoch)
            .execute(pool)
            .await
            .map_err(io::Error::other)?;
            let body = pb::PlayerOfflineRsp {
                status: 1,
                ..Default::default()
            };
            let sent = peer.send(1010, req.packet_id, body.encode_to_vec().into());
            self.deck.logout(peer);
            return sent;
        }
        if self.mods.handle(peer, &req).await? {
            return Ok(());
        }
        if let Some((rsp, _)) = message_ids::legacy_response(req.msg_id) {
            self.telemetry.missing(req.msg_id);
            peer.send(rsp, req.packet_id, Bytes::from_static(&[8, 2]))?;
        }
        Ok(())
    }
}
