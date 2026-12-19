use super::*;
impl Housing {
    pub(super) async fn destination(
        &self,
        db: &PgPool,
        s: &Scene,
        p: &Peer,
        uid: u32,
        friends: bool,
    ) -> Result<(Key, i32)> {
        if uid == 0 || uid == p.player.uid {
            return Ok(((0, 0), 3));
        }
        let mut tx = db.begin().await?;
        let states:Vec<i32>=sqlx::query_scalar("SELECT status FROM of_native_friends WHERE (owner=$1 AND other_uid=$2) OR (owner=$2 AND other_uid=$1)").bind(i64::from(p.player.uid)).bind(i64::from(uid)).fetch_all(&mut *tx).await?;
        let (route, status) = if states.contains(&3) {
            ((0, 0), 790)
        } else if friends && (states.len() != 2 || states.iter().any(|v| *v != 2)) {
            ((0, 0), 780)
        } else if let Some(key) = s.online_peer(uid).and_then(|peer|if s.dungeon(&peer).is_some()||peer.room_team()!=0{Some((100,1))}else{s.location(&peer)}) {
            if key.0 != PLAZA && !self.social_scenes.contains(&key.0) {
                ((0, 0), 229)
            } else if private(key.1) {
                let status = Self::access(&mut tx, p, key.1).await?;
                (if status == 1 { key } else { (0, 0) }, status)
            } else {
                (key, 1)
            }
        } else {
            ((0, 0), 11)
        };
        tx.commit().await?;
        Ok((route, status))
    }
    pub(super) async fn travel(
        &self,
        db: &PgPool,
        s: &Scene,
        p: &Peer,
        packet: &Packet,
    ) -> Result<()> {
        let friends = packet.msg_id == 2315;
        let uid = if friends {
            pb::TransmitSceneReq::decode(packet.body.clone())?.friend_id
        } else {
            pb::SceneTransmitReq::decode(packet.body.clone())?.player_id
        };
        let ((scene_id, channel_id), status) = self.destination(db, s, p, uid, friends).await?;
        if friends {
            send(
                p,
                2316,
                packet.packet_id,
                pb::TransmitSceneRsp {
                    status,
                    scene_id,
                    channel_id,
                },
            )
        } else {
            send(
                p,
                2512,
                packet.packet_id,
                pb::SceneTransmitRsp {
                    status,
                    scene_id,
                    channel_id,
                    channel_label: channel_id,
                },
            )
        }
    }
}
