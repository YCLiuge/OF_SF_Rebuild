use super::*;

// Return the eligible scores in deterministic friend-board order. The window covers the realm
// before applying the viewer's filter, so limiting the result does not change global percentiles.
async fn scores(
    tx: &mut Tx<'_>,
    ids: &[i64],
    sid: u32,
    season: &Season,
    t: i64,
) -> Result<Vec<(i64, u64, u32)>> {
    let rows:Vec<(i64,i64,i64,i64)>=sqlx::query_as("WITH projected AS (SELECT uid,CASE WHEN ends>0 AND ends<=$2 THEN greatest(best,potential) ELSE best END AS score FROM of_native_boss_runs WHERE season=$1), ranked AS (SELECT uid,score,rank() OVER(ORDER BY score DESC) AS row_rank,count(*) OVER() AS population FROM projected WHERE score>0) SELECT uid,score,row_rank,population FROM ranked WHERE uid=ANY($3) ORDER BY score DESC,uid").bind(i64::from(sid)).bind(t/1000).bind(ids).fetch_all(&mut **tx).await?;
    Ok(rows
        .into_iter()
        .map(|(uid, score, placing, count)| {
            let score = score as u64;
            let ratio = if t < season.show {
                0
            } else {
                let total = count + season.baseline.iter().map(|r| r.2).sum::<i64>();
                let above = season
                    .baseline
                    .iter()
                    .map(|&(low, high, n)| {
                        if score < low {
                            n
                        } else if score < high {
                            n * (high - score) as i64 / (high - low) as i64
                        } else {
                            0
                        }
                    })
                    .sum::<i64>();
                (((placing + above) * 10000 + total - 1) / total) as u32
            };
            (uid, score, ratio)
        })
        .collect())
}
pub(super) async fn ratio(
    tx: &mut Tx<'_>,
    uid: i64,
    sid: u32,
    season: &Season,
    t: i64,
) -> Result<u32> {
    Ok(scores(tx, &[uid], sid, season, t)
        .await?
        .first()
        .map(|row| row.2)
        .unwrap_or(0))
}
pub(super) async fn claim(tx: &mut Tx<'_>, uid: i64, system: &str, key: &str) -> Result<bool> {
    Ok(
        sqlx::query("INSERT INTO of_native_boss_claims VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
            .bind(uid)
            .bind(system)
            .bind(key)
            .execute(&mut **tx)
            .await?
            .rows_affected()
            == 1,
    )
}
impl Catalog {
    pub(super) async fn boss_board(
        &self,
        tx: &mut Tx<'_>,
        scene: &Scene,
        p: &Peer,
        q: &Packet,
        t: i64,
    ) -> Result<Vec<u8>> {
        let uid = i64::from(p.player.uid);
        let friends:Vec<i64>=sqlx::query_scalar("SELECT $1::bigint UNION ALL SELECT f.other_uid FROM of_native_friends f JOIN of_native_friends rev ON rev.owner=f.other_uid AND rev.other_uid=$1 AND rev.status=2 WHERE f.owner=$1 AND f.status=2").bind(uid).fetch_all(&mut **tx).await?;
        if q.msg_id == 2711 {
            let sid = pb::BossRushFriendRankReq::decode(q.body.clone())?.season_id;
            let Some(c) = self.boss_config.0.get(&sid) else {
                return Ok(bad(12));
            };
            let scores = scores(tx, &friends, sid, c, t).await?;
            let ids: Vec<_> = scores.iter().map(|e| e.0).collect();
            let mut players =
                crate::dungeon::abyss::boards::briefs(tx, scene, &ids, p.player.uid).await?;
            let rank_info = scores
                .into_iter()
                .map(|(id, score, rank_ratio)| pb::BossRushFriendRankInfo {
                    player_info: players.remove(&id),
                    rank_info: Some(pb::BossRushRankInfo {
                        player_id: id as u32,
                        score,
                        rank_ratio,
                    }),
                })
                .collect();
            return Ok(pb::BossRushFriendRankRsp {
                status: 1,
                season_id: sid,
                rank_info,
            }
            .encode_to_vec());
        }
        let target = pb::BossRushFriendDetailReq::decode(q.body.clone())?.player_id;
        let target = if target == 0 { uid } else { i64::from(target) };
        if !friends.contains(&target) {
            return Ok(bad(780));
        }
        let runs:Vec<(i64,Vec<u8>)>=sqlx::query_as("SELECT season,info FROM of_native_boss_runs WHERE uid=$1 AND (best>0 OR (ends>0 AND ends<=$2 AND potential>0)) ORDER BY season").bind(target).bind(t/1000).fetch_all(&mut **tx).await?;
        let bests: Vec<(i64, i32, Vec<u8>)> =
            sqlx::query_as("SELECT season,stage,data FROM of_native_boss_best WHERE uid=$1")
                .bind(target)
                .fetch_all(&mut **tx)
                .await?;
        let mut bests: HashMap<_, _> = bests
            .into_iter()
            .map(|(sid, stage, data)| ((sid, stage), data))
            .collect();
        let mut details = Vec::new();
        for (sid, raw) in runs {
            let Some(c) = self.boss_config.0.get(&(sid as u32)) else {
                continue;
            };
            let mut info = pb::BossRushInfo::decode(raw.as_slice())?;
            if info.season_id != sid as u32 || !c.align(&mut info) {
                continue;
            }
            let elapsed = info.challenge_end_time > 0 && info.challenge_end_time <= t / 1000;
            let mut stages = Vec::new();
            for st in info.stage_infos {
                let fresh = elapsed && st.total_score > st.best_score
                    && st.total_score <= c.courses[st.stage_index as usize].hp
                    && super::scoring::supported_score(&st);
                let best_score = if fresh { st.total_score } else { st.best_score };
                let teams = if fresh {
                    st.teams
                } else if let Some(raw) = bests.remove(&(sid, st.stage_index)) {
                    pb::BossRushStageInfo::decode(raw.as_slice())?.teams
                } else {
                    Vec::new()
                };
                stages.push(pb::BossRushSeasonDetailStage {
                    stage_index: st.stage_index,
                    best_score,
                    is_passed: st.is_passed,
                    teams,
                });
            }
            let score = stages
                .iter()
                .map(|s| s.best_score)
                .sum::<u64>()
                .max(info.best_total_score);
            let rank_ratio = ratio(tx, target, sid as u32, c, t).await?;
            details.push(pb::BossRushSeasonDetail {
                season_id: sid as u32,
                score,
                rank_ratio,
                stage: stages,
            });
        }
        Ok(pb::BossRushFriendDetailRsp {
            status: 1,
            player_id: target as u32,
            details,
        }
        .encode_to_vec())
    }
    pub(crate) async fn boss_mail(&self, db: &PgPool, p: &Peer, notify: bool) -> Result<()> {
        use std::sync::atomic::Ordering;
        let t = now();
        if t < p.boss_mail_at.load(Ordering::Relaxed) {
            return Ok(());
        }
        let uid = i64::from(p.player.uid);
        let mut tx = db.begin().await?;
        let(level,world):(i32,i32)=sqlx::query_as("SELECT level,coalesce(world_selected,0) FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE").bind(uid).bind(p.player.epoch).fetch_one(&mut *tx).await?;
        let mut out = Vec::new();
        self.boss_letters(&mut tx, uid, t, world as u32, level as u32, &mut out)
            .await?;
        tx.commit().await?;
        let next = self
            .boss_config
            .0
            .values()
            .map(|s| s.end)
            .filter(|end| *end > t)
            .min()
            .unwrap_or(i64::MAX);
        p.boss_mail_at.store(next, Ordering::Relaxed);
        if notify {
            for (id, pid, b) in out {
                p.send(id, pid, b.into())?;
            }
        }
        Ok(())
    }
    pub(super) async fn boss_letters(
        &self,
        tx: &mut Tx<'_>,
        uid: i64,
        t: i64,
        world: u32,
        level: u32,
        frames: &mut Frames,
    ) -> Result<()> {
        let seasons:Vec<i64>=sqlx::query_scalar("SELECT b.season FROM of_native_boss_runs b WHERE b.uid=$1 AND (b.best>0 OR b.potential>0) AND NOT EXISTS(SELECT FROM of_native_boss_claims c WHERE c.uid=$1 AND c.system='rank' AND c.key=b.season::text) ORDER BY b.season").bind(uid).fetch_all(&mut **tx).await?;
        for sid in seasons {
            let Some(c) = self.boss_config.0.get(&(sid as u32)).filter(|c| c.end <= t) else {
                continue;
            };
            let r = i64::from(ratio(tx, uid, sid as u32, c, t).await?);
            let Some((_, _, reward)) = c.prizes.iter().find(|(lo, hi, _)| *lo < r && r <= *hi)
            else {
                continue;
            };
            let items: Vec<_> = self
                .rewards(*reward, world, level)
                .into_iter()
                .map(|(item_id, num)| pb::BaseItem { item_id, num })
                .collect();
            if items.is_empty() || !claim(tx, uid, "rank", &sid.to_string()).await? {
                continue;
            }
            let body = format!(
                "第 {sid} 期联合演算已结算。你的全服成绩位于前 {:.2}%，排名奖励已随信附上。",
                r as f64 / 100.
            );
            let mut m = crate::economy::letter(
                tx,
                uid,
                "罗塔售后部",
                "联合演算赛季排名奖励".to_owned(),
                &body,
                items,
                false,
            )
            .await?;
            m.model_id = 25;
            sqlx::query("UPDATE of_native_econ_mail SET payload=$3 WHERE uid=$1 AND mail_id=$2")
                .bind(uid)
                .bind(i64::from(m.mail_id))
                .bind(m.encode_to_vec())
                .execute(&mut **tx)
                .await?;
            frames.push((
                1128,
                0,
                pb::ReceiveMailNotice {
                    status: 1,
                    mail: Some(m),
                    ..Default::default()
                }
                .encode_to_vec(),
            ));
        }
        Ok(())
    }
}
