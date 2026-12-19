use super::*;
impl Housing {
    pub(super) async fn remaining(&self, tx: &mut Tx<'_>, p: &Peer) -> Result<u32> {
        let learned=i32::try_from(crate::economy::life::garden_like_bonus(tx,i64::from(p.player.uid)).await?)?;
        let left:i32=sqlx::query_scalar("SELECT greatest(0,$2::int + greatest($4::int,coalesce((SELECT bonus_likes FROM of_native_homes WHERE uid=$1),0)) -
            coalesce((SELECT used FROM of_native_home_days WHERE visitor=$1 AND day=(now() AT TIME ZONE 'Asia/Shanghai' - make_interval(hours=>$3))::date),0))")
            .bind(i64::from(p.player.uid)).bind(self.daily_likes).bind(self.refresh_hour).bind(learned).fetch_one(&mut **tx).await?;
        Ok(left as u32)
    }
    async fn info(&self, tx: &mut Tx<'_>, p: &Peer, key: Key) -> Result<pb::GardenBaseInfo> {
        let uid = i64::from(p.player.uid);
        let (likes, visits, open): (i64, i64, bool) =
            sqlx::query_as("SELECT likes,visits,opened FROM of_native_homes WHERE uid=$1")
                .bind(uid)
                .fetch_optional(&mut **tx)
                .await?
                .unwrap_or((0, 0, true));
        let rules = crate::management::rules::active();
        let (n, limit) = if let Some(limit) = rules.public_furniture_budget(key) {
            (furniture::room_points(tx, key).await?, limit)
        } else if furniture_scene(key.0) && !private(key.1) {
            let n = furniture::public_count(tx, uid, key).await?;
            (n, rules.public_furniture_limit)
        } else {
            let ch = if key.0 == PLAZA {
                i64::from(key.1)
            } else {
                uid
            };
            let capacity = self.home_capacity(tx, ch, uid).await?;
            (capacity.used, capacity.limit)
        };
        Ok(pb::GardenBaseInfo {
            likes_num: likes,
            access_num: visits,
            furniture_num: u32::try_from(n).unwrap_or(u32::MAX),
            furniture_limit_num: limit,
            is_open: open,
            ..Default::default()
        })
    }
    pub(super) async fn social(
        &self,
        db: &PgPool,
        scene: &Scene,
        p: &Peer,
        key: Key,
        packet: &Packet,
    ) -> Result<()> {
        let uid = i64::from(p.player.uid);
        let room = i64::from(key.1);
        let mut tx = db.begin().await?;
        match packet.msg_id {
            1685 => {
                pb::GetGardenInfoReq::decode(packet.body.clone())?;
                let info = self.info(&mut tx, p, key).await?;
                tx.commit().await?;
                send(
                    p,
                    1686,
                    packet.packet_id,
                    pb::GetGardenInfoRsp {
                        status: 1,
                        garden_info: Some(info),
                    },
                )
            }
            1687 => {
                let r = pb::SwitchGardenStatusReq::decode(packet.body.clone())?;
                Self::db_gate(&mut tx, p.player.uid).await?;
                Self::actor(&mut tx, p).await?;
                let (status, opened) = if r.password.is_empty() {
                    sqlx::query("INSERT INTO of_native_homes(uid,opened) VALUES($1,$2) ON CONFLICT(uid) DO UPDATE SET opened=EXCLUDED.opened").bind(uid).bind(r.is_open).execute(&mut *tx).await?;
                    (1, r.is_open)
                } else {
                    let was: Option<bool> =
                        sqlx::query_scalar("SELECT opened FROM of_native_homes WHERE uid=$1")
                            .bind(uid)
                            .fetch_optional(&mut *tx)
                            .await?;
                    (3, was.unwrap_or(true))
                };
                tx.commit().await?;
                send(
                    p,
                    1688,
                    packet.packet_id,
                    pb::SwitchGardenStatusRsp {
                        status,
                        is_open: opened,
                        ..Default::default()
                    },
                )
            }
            2205 => {
                pb::GardenLikeRecordReq::decode(packet.body.clone())?;
                let mut r = pb::GardenLikeRecordRsp {
                    status: 3,
                    ..Default::default()
                };
                if key.0 == PLAZA && private(key.1) && Self::access(&mut tx, p, key.1).await? == 1 {
                    let rows:Vec<(i64,String,i64,String,i64,Option<Vec<u8>>,Option<i64>)>=sqlx::query_as("SELECT p.uid,p.name,p.head,CASE WHEN (p.hide_value & 2)<>0 THEN '' ELSE p.sign END,v.likes,p.brief,p.team_leader_badge FROM of_native_home_visitors v JOIN of_native_players p ON p.uid=v.visitor WHERE owner=$1 ORDER BY v.likes DESC,p.uid").bind(room).fetch_all(&mut *tx).await?;
                    for (id, name, head, sign, n, brief,badge) in rows {
                        r.record.push(pb::GardenLikeRecordInfo {
                            player_id: id as u32,
                            name,
                            head: head as u32,
                            sign,
                            like_num: n as u32,
                            team_leader_badge: badge.map(|id|id as u32).unwrap_or(pb::PlayerBriefInfo::decode(
                                brief.as_deref().unwrap_or_default(),
                            )?
                            .team_leader_badge),
                        })
                    }
                    r.status = 1;
                }
                tx.commit().await?;
                send(p, 2206, packet.packet_id, r)
            }
            _ => {
                pb::DoLikesReq::decode(packet.body.clone())?;
                let mut notices = Vec::new();
                let mut r = pb::DoLikesRsp {
                    status: 3,
                    ..Default::default()
                };
                if key.0 == PLAZA && private(key.1) && room != uid {
                    Self::db_gate(&mut tx, key.1).await?;
                    Self::actor(&mut tx, p).await?;
                    if Self::access(&mut tx, p, key.1).await? == 1 {
                        if packet.packet_id != 0 {
                            let old:Option<Vec<u8>>=sqlx::query_scalar("SELECT response FROM of_native_home_receipts WHERE player=$1 AND epoch=$2 AND room=$3 AND msg=1693 AND packet=$4").bind(uid).bind(p.player.epoch).bind(room).bind(i64::from(packet.packet_id)).fetch_optional(&mut *tx).await?;
                            if let Some(raw) = old {
                                tx.commit().await?;
                                return Ok(p.send(1694, packet.packet_id, raw.into())?);
                            }
                        }
                        let left = self.remaining(&mut tx, p).await?;
                        if left == 0 {
                            r.status = 903;
                            r.like_nums = sqlx::query_scalar(
                                "SELECT likes FROM of_native_homes WHERE uid=$1",
                            )
                            .bind(room)
                            .fetch_optional(&mut *tx)
                            .await?
                            .unwrap_or_default();
                        } else {
                            sqlx::query("INSERT INTO of_native_home_days VALUES($1,(now() AT TIME ZONE 'Asia/Shanghai' - make_interval(hours=>$2))::date,1) ON CONFLICT(visitor) DO UPDATE SET day=EXCLUDED.day,used=CASE WHEN of_native_home_days.day=EXCLUDED.day THEN of_native_home_days.used+1 ELSE 1 END").bind(uid).bind(self.refresh_hour).execute(&mut *tx).await?;
                            sqlx::query("INSERT INTO of_native_home_visitors VALUES($1,$2,1) ON CONFLICT(owner,visitor) DO UPDATE SET likes=of_native_home_visitors.likes+1").bind(room).bind(uid).execute(&mut *tx).await?;
                            r.like_nums=sqlx::query_scalar("INSERT INTO of_native_homes(uid,likes) VALUES($1,1) ON CONFLICT(uid) DO UPDATE SET likes=of_native_homes.likes+1 RETURNING likes").bind(room).fetch_one(&mut *tx).await?;
                            r.left_like_nums = left - 1;
                            r.status = 1;
                            notices = crate::economy::prayer::record_assigned(&mut tx, p, 176, &[]).await?;
                            if packet.packet_id != 0 {
                                sqlx::query("INSERT INTO of_native_home_receipts VALUES($1,$2,$3,1693,$4,$5,$6)").bind(uid).bind(p.player.epoch).bind(room).bind(i64::from(packet.packet_id)).bind(&packet.body[..]).bind(r.encode_to_vec()).execute(&mut *tx).await?;
                            }
                        }
                    }
                }
                tx.commit().await?;
                // Cached receipts returned above must not roll back newer counts.
                if matches!(r.status, 1 | 903) {
                    scene.update_garden_likes(key, p, r.left_like_nums, Some(r.like_nums));
                }
                for (id, pid, body) in notices {
                    p.send(id, pid, body.into())?;
                }
                send(p, 1694, packet.packet_id, r)
            }
        }
    }
}
