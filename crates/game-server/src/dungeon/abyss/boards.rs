use super::*;
use super::progress::{Evaluation, notice};
fn status(n: i32) -> Vec<u8> {
    pb::AbyssTeamUpdateRsp { status: n }.encode_to_vec()
}
fn slot(s: &mut pb::AbyssSeasonInfo, mode: i32, did: u32) -> &mut pb::AbyssDungeonInfo {
    let map = match mode {
        1 => &mut s.dungeon_info50,
        2 => &mut s.dungeon_info0,
        _ => &mut s.dungeon_info,
    };
    map.entry(did).or_insert_with(|| pb::AbyssDungeonInfo {
        dungeon_id: did,
        is_challenge: mode == 3,
        ..Default::default()
    })
}
async fn views(
    tx: &mut Tx<'_>,
    s: &Season,
    sid: u32,
    players: &[i64],
) -> Result<HashMap<i64, pb::AbyssSeasonInfo>> {
    let mut views: HashMap<_, _> = players
        .iter()
        .map(|&u| {
            (
                u,
                pb::AbyssSeasonInfo {
                    season_id: sid,
                    ..Default::default()
                },
            )
        })
        .collect();
    let rows:Vec<(i64,i32,i64,i64,Vec<u8>,Option<Vec<u8>>)>=sqlx::query_as("SELECT uid,mode,did,elapsed,first_team,second_team FROM of_native_abyss_scores WHERE season=$1 AND uid=ANY($2) AND elapsed BETWEEN 1 AND 4294967295 ORDER BY uid,mode,did").bind(i64::from(sid)).bind(players).fetch_all(&mut **tx).await?;
    for (uid, mode, did, time, first, second) in rows {
        let did = did as u32;
        if !s.stages.get(&did).is_some_and(|m| m.permits(mode)) {
            continue;
        }
        let row = slot(views.get_mut(&uid).unwrap(), mode, did);
        row.finish_time = time as u32;
        row.abyss_teams = vec![pb::Team::decode(first.as_slice())?];
        if let Some(b) = second {
            row.abyss_teams.push(pb::Team::decode(b.as_slice())?)
        }
    }
    Ok(views)
}
async fn stable(tx: &mut Tx<'_>, uid: i64, s: &Season, sid: u32) -> Result<Vec<pb::Achieve>> {
    let pairs: BTreeMap<_, _> = s
        .goals
        .iter()
        .filter(|(_, r)| r.kind == 6 && r.params.len() == 1)
        .map(|(&id, r)| (r.params[0], (id, r.target)))
        .collect();
    let ids: Vec<_> = pairs.keys().copied().map(i64::from).collect();
    let goals: Vec<_> = pairs.values().map(|(id, _)| i64::from(*id)).collect();
    let docs: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT did,data FROM of_native_dungeons WHERE uid=$1 AND did=ANY($2)")
            .bind(uid)
            .bind(&ids)
            .fetch_all(&mut **tx)
            .await?;
    let mut counts = HashMap::new();
    for (d, raw) in docs {
        counts.insert(
            d as u32,
            pb::DungeonData::decode(raw.as_slice())?.finish_times,
        );
    }
    for d in sqlx::query_scalar::<_,i64>("SELECT DISTINCT did FROM of_native_abyss_scores WHERE uid=$1 AND season=$2 AND mode BETWEEN 0 AND 2 AND elapsed BETWEEN 1 AND 4294967295").bind(uid).bind(i64::from(sid)).fetch_all(&mut **tx).await?{let n=counts.entry(d as u32).or_default();*n=(*n).max(1);}
    let prior:HashMap<i64,i64>=sqlx::query_as("SELECT achievement,count FROM of_native_econ_achievements WHERE uid=$1 AND achievement=ANY($2)").bind(uid).bind(goals).fetch_all(&mut **tx).await?.into_iter().collect();
    Ok(pairs
        .into_iter()
        .map(|(d, (id, target))| pb::Achieve {
            achieve_id: id,
            count: u64::from(
                counts
                    .get(&d)
                    .copied()
                    .unwrap_or_default()
                    .max(prior.get(&i64::from(id)).copied().unwrap_or_default() as u32)
                    .min(target),
            ),
        })
        .collect())
}
impl Catalog {
    pub(in crate::dungeon) async fn abyss_board(
        &self,
        tx: &mut Tx<'_>,
        s: &Scene,
        p: &Peer,
        q: &Packet,
        world: u32,
        level: u32,
        frames: &mut Frames,
    ) -> Result<Vec<u8>> {
        let uid = i64::from(p.player.uid);
        if q.msg_id == 2111 {
            pb::AbyssInfoReq::decode(q.body.clone())?;
            let mut rsp = pb::AbyssInfoRsp {
                status: 1,
                ..Default::default()
            };
            let picks:Vec<(i64,i32,i32,Vec<u8>)>=sqlx::query_as("SELECT did,mode,slot,team FROM of_native_abyss_teams WHERE uid=$1 ORDER BY did,mode,slot").bind(uid).fetch_all(&mut **tx).await?;
            let mut info = pb::AbyssInfo {
                player_id: p.player.uid,
                ..Default::default()
            };
            for (&sid, season) in self.abyss.seasons.iter().filter(|(_, v)| v.active()) {
                let mut record = views(tx, season, sid, &[uid]).await?.remove(&uid).unwrap();
                let mut seen = HashSet::new();
                for (d, m, i, raw) in &picks {
                    let did = *d as u32;
                    if !season.stages.get(&did).is_some_and(|v| v.permits(*m)) {
                        continue;
                    }
                    let r = slot(&mut record, *m, did);
                    if seen.insert((did, *m)) {
                        r.abyss_teams.clear();
                    }
                    while r.abyss_teams.len() < *i as usize {
                        r.abyss_teams.push(Default::default())
                    }
                    r.abyss_teams.push(pb::Team::decode(raw.as_slice())?);
                }
                if season.start != 0 {
                    rsp.in_progress_season_id = sid
                } else {
                    let mut achieves: Vec<_> = stable(tx, uid, season, sid)
                        .await?
                        .into_iter()
                        .filter(|r| r.count > 0)
                        .collect();
                    let evaluation = Evaluation::load(tx, uid, sid, season).await?;
                    achieves.extend(evaluation.stable_star_goals(season));
                    notice(frames, achieves);
                }
                info.season_info.insert(sid, record);
            }
            rsp.abyss_info = Some(info);
            return Ok(rsp.encode_to_vec());
        }
        if q.msg_id == 2113 {
            let r = pb::AbyssQuestRewardReq::decode(q.body.clone())?;
            let sid = r.season_id;
            let Some(season) = self.abyss.seasons.get(&sid).filter(|v| v.active()) else {
                return Ok(status(310));
            };
            let Some(g) = season.goals.get(&r.condition_id) else {
                return Ok(status(12));
            };
            let count = match (g.kind, g.params.as_slice()) {
                (6, [did]) if season.start != 0 => data(tx, uid, *did).await?.finish_times,
                (6, [_]) => stable(tx, uid, season, sid)
                    .await?
                    .iter()
                    .find(|x| x.achieve_id == r.condition_id)
                    .map_or(0, |x| x.count as u32),
                (58 | 59 | 60, _) => Evaluation::load(tx, uid, sid, season).await?.count(g),
                _ => return Ok(status(12)),
            };
            if count < g.target {
                return Ok(status(308));
            }
            let amounts = self.rewards(g.reward, world, level);
            if amounts.is_empty() {
                return Ok(status(12));
            }
            let claim = sqlx::query(
                "INSERT INTO of_native_abyss_claims VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
            )
            .bind(uid)
            .bind(i64::from(sid))
            .bind(i64::from(r.condition_id))
            .execute(&mut **tx)
            .await?;
            if claim.rows_affected() == 0 {
                return Ok(status(207));
            }
            let (items, extra) = crate::economy::story_grant(tx, uid, &amounts, false).await?;
            frames.extend(extra);
            return Ok(pb::AbyssQuestRewardRsp {
                status: 1,
                rewards: items,
            }
            .encode_to_vec());
        }
        let friends = q.msg_id == 2119;
        let (sid, mode) = if friends {
            let r = pb::AbyssFriendRankReq::decode(q.body.clone())?;
            (r.season_id, 0)
        } else {
            let r = pb::AbyssAllServerRankReq::decode(q.body.clone())?;
            (r.season_id, r.bonus_type)
        };
        let Some(season) = self
            .abyss
            .seasons
            .get(&sid)
            .filter(|_| (0..=3).contains(&mode))
        else {
            return Ok(status(if friends { 12 } else { 3 }));
        };
        let eligible: Vec<_> = season
            .stages
            .iter()
            .filter(|(_, v)| v.permits(mode))
            .map(|(&id, _)| i64::from(id))
            .collect();
        if friends {
            let scores:Vec<i64>=sqlx::query_scalar("WITH friends AS(SELECT $1::bigint AS id UNION SELECT f.other_uid FROM of_native_friends f JOIN of_native_friends rev ON rev.owner=f.other_uid AND rev.other_uid=$1 AND rev.status=2 WHERE f.owner=$1 AND f.status=2) SELECT a.uid FROM of_native_abyss_scores a JOIN friends f ON f.id=a.uid JOIN of_native_players p ON p.uid=a.uid WHERE a.season=$2 AND a.mode=0 AND a.did=ANY($3) AND a.elapsed BETWEEN 1 AND 4294967295 AND (a.uid=$1 OR (p.hide_value & 4)=0) GROUP BY a.uid ORDER BY count(*) DESC,sum(a.elapsed),a.uid").bind(uid).bind(i64::from(sid)).bind(eligible).fetch_all(&mut **tx).await?;
            let mut rank = pb::AbyssFriendRankRsp {
                status: 1,
                ..Default::default()
            };
            let mut info = views(tx, season, sid, &scores).await?;
            let mut profiles = briefs(tx, s, &scores, p.player.uid).await?;
            for id in scores {
                rank.rank_list.push(pb::AbyssFriendRankInfo {
                    player_info: profiles.remove(&id),
                    abyss_info: info.remove(&id),
                });
            }
            Ok(rank.encode_to_vec())
        } else {
            let mut rank = pb::AbyssAllServerRankRsp {
                status: 1,
                ..Default::default()
            };
            if season.start == 0 || eligible.is_empty() {
                return Ok(rank.encode_to_vec());
            }
            let rows=titles::ranks(tx,sid,mode,&eligible).await?;
            let ids: Vec<_> = rows.iter().map(|(u, _)| *u).collect();
            let mut brief = briefs(tx, s, &ids, p.player.uid).await?;
            for (id, ms) in rows {
                rank.rank_list.push(pb::AbyssAllServerRankInfo {
                    season_id: sid,
                    total_time: ms.min(i64::from(u32::MAX)) as u32,
                    player_info: brief.remove(&id),
                });
            }
            Ok(rank.encode_to_vec())
        }
    }
}
pub(in crate::dungeon) async fn briefs(
    tx: &mut Tx<'_>,
    scene: &Scene,
    players: &[i64],
    viewer: u32,
) -> Result<HashMap<i64, pb::PlayerBriefInfo>> {
    let sql = format!(
        "SELECT {} FROM of_native_players p WHERE p.uid=ANY($1)",
        crate::social::FIELDS
    );
    let mut map = HashMap::new();
    for row in sqlx::query(&sql).bind(players).fetch_all(&mut **tx).await? {
        let info = crate::social::brief(&row, scene, Some(viewer))?;
        map.insert(i64::from(info.player_id), info);
    }
    Ok(map)
}
