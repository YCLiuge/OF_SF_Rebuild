use super::*;
use prost::bytes::Bytes;
use rand::Rng;
use std::sync::atomic::Ordering;
pub(crate) async fn renew(tx: &mut Tx<'_>, target: &Peer) -> Result<u32> {
    let uid = i64::from(target.player.uid);
    sqlx::query("SELECT FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE")
        .bind(uid)
        .bind(target.player.epoch)
        .fetch_one(&mut **tx)
        .await?;
    let old: Option<i32> =
        sqlx::query_scalar("SELECT code FROM of_native_action_challenge WHERE uid=$1")
            .bind(uid)
            .fetch_optional(&mut **tx)
            .await?;
    let mut code = rand::thread_rng().gen_range(100..1000);
    if old == Some(code) {
        code = 100 + (code - 99) % 900
    }
    sqlx::query("INSERT INTO of_native_action_challenge VALUES($1,$2,$3,0) ON CONFLICT(uid) DO UPDATE SET code=excluded.code,expires=excluded.expires,attempts=0").bind(uid).bind(code).bind(stamp()+300).execute(&mut **tx).await?;
    Ok(code as u32)
}
pub(crate) fn publish(target: &Peer, code: u32) -> std::io::Result<()> {
    target.action_code.store(code, Ordering::Release);
    target.send(
        2534,
        0,
        pb::FreezePlayerActionNotice {
            status: 1,
            verification_code: code,
        }
        .encode_to_vec()
        .into(),
    )
}
pub(crate) async fn restore(db: &PgPool, p: &Peer) -> Result<()> {
    let uid = i64::from(p.player.uid);
    // The peer is registered before this read. A later GM challenge is
    // published directly to it. Only outstanding challenges need the player
    // lock, and are read again under that lock before any renewal.
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM of_native_action_challenge WHERE uid=$1)
         FROM of_native_players WHERE uid=$1 AND epoch=$2",
    )
    .bind(uid)
    .bind(p.player.epoch)
    .fetch_one(db)
    .await?;
    if !pending {
        return Ok(());
    }
    let mut tx = db.begin().await?;
    sqlx::query("SELECT FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE")
        .bind(uid)
        .bind(p.player.epoch)
        .fetch_one(&mut *tx)
        .await?;
    let row: Option<(i32, i64)> =
        sqlx::query_as("SELECT code,expires FROM of_native_action_challenge WHERE uid=$1")
            .bind(uid)
            .fetch_optional(&mut *tx)
            .await?;
    let Some((code, expiry)) = row else {
        return Ok(());
    };
    let code = if expiry <= stamp() {
        renew(&mut tx, p).await?
    } else {
        code as u32
    };
    tx.commit().await?;
    publish(p, code)?;
    Ok(())
}
pub(crate) fn intercepted(p: &Peer, q: &Packet) -> std::io::Result<bool> {
    if p.action_code.load(Ordering::Acquire) == 0 || matches!(q.msg_id, 1007 | 2535) {
        return Ok(false);
    }
    if let Some((id, _)) = crate::message_ids::legacy_response(q.msg_id) {
        p.send(
            id,
            q.packet_id,
            pb::CharacterDeadRsp { status: 1660 }.encode_to_vec().into(),
        )?;
    }
    Ok(true)
}
async fn verify(tx: &mut Tx<'_>, uid: i64, p: &Peer, body: Bytes) -> Result<(i32, Option<u32>)> {
    let r = pb::UnfreezePlayerActionReq::decode(body)?;
    let row: Option<(i32, i64, i32)> =
        sqlx::query_as("SELECT code,expires,attempts FROM of_native_action_challenge WHERE uid=$1")
            .bind(uid)
            .fetch_optional(&mut **tx)
            .await?;
    let Some((code, expires, attempts)) = row else {
        return Ok((3, None));
    };
    let same = code as u32 == r.verification_code;
    if expires <= stamp() || (!same && attempts >= 4) {
        return Ok((1660, Some(renew(tx, p).await?)));
    }
    if !same {
        sqlx::query("UPDATE of_native_action_challenge SET attempts=attempts+1 WHERE uid=$1")
            .bind(uid)
            .execute(&mut **tx)
            .await?;
        return Ok((1660, None));
    }
    sqlx::query("DELETE FROM of_native_action_challenge WHERE uid=$1")
        .bind(uid)
        .execute(&mut **tx)
        .await?;
    Ok((1, Some(0)))
}
pub(super) struct Course {
    scene: u32,
    timers: [u32; 3],
}
pub(super) fn catalog(root: &Path) -> Result<HashMap<u32, Course>> {
    Ok(catalog::rows(root, "Challenge", "challenge")?
        .into_iter()
        .filter(|r| catalog::num(r, "scene_i_d") != 0)
        .map(|r| {
            (
                catalog::num(&r, "i_d"),
                Course {
                    scene: catalog::num(&r, "scene_i_d"),
                    timers: ["star_timer1", "star_timer2", "star_timer3"]
                        .map(|k| catalog::num(&r, k)),
                },
            )
        })
        .collect())
}
impl Catalog {
    pub(super) async fn challenge(
        &self,
        db: &PgPool,
        s: &Scene,
        p: &Peer,
        q: &Packet,
    ) -> Result<bool> {
        let uid = i64::from(p.player.uid);
        let mut tx = db.begin().await?;
        let session:i64=sqlx::query_scalar("SELECT coalesce(economic_session,epoch) FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE").bind(uid).bind(p.player.epoch).fetch_one(&mut *tx).await?;
        if q.msg_id == 2535 {
            let original = p.action_code.load(Ordering::Acquire);
            let (status, signal) = verify(&mut tx, uid, p, q.body.clone()).await?;
            tx.commit().await?;
            if let Some(code) = signal {
                if code == 0 {
                    let _ = p.action_code.compare_exchange(
                        original,
                        0,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                } else {
                    publish(p, code)?;
                }
            }
            fail(p, q, status)?;
            return Ok(true);
        }
        let Some((sid, ch)) = s.location(p) else {
            fail(p, q, 3)?;
            return Ok(true);
        };
        if q.msg_id == 1301 {
            pb::ChallengeFriendRankReq::decode(q.body.clone())?;
            let mut times: BTreeMap<i64, Vec<pb::PlayerChallengeInfo>> = BTreeMap::new();
            let rows:Vec<(i64,Option<Vec<u8>>)>=sqlx::query_as("WITH people(id) AS(SELECT $1::bigint UNION SELECT f.other_uid FROM of_native_friends f JOIN of_native_friends r ON r.owner=f.other_uid AND r.other_uid=f.owner AND r.status=2 WHERE f.owner=$1 AND f.status=2) SELECT id,c.payload FROM people LEFT JOIN of_native_challenges c ON c.uid=id AND c.scene=$2 ORDER BY id,c.point").bind(uid).bind(i64::from(sid)).fetch_all(&mut *tx).await?;
            for (who, blob) in rows {
                let v = times.entry(who).or_default();
                if let Some(raw) = blob {
                    let c = pb::ChallengeData::decode(raw.as_slice())?;
                    if c.state == 1 && c.use_time != 0 {
                        v.push(pb::PlayerChallengeInfo {
                            challenge_id: c.challenge_id,
                            use_time: c.use_time,
                        })
                    }
                }
            }
            let mut rsp = pb::ChallengeFriendRankRsp {
                status: 1,
                self_challenge: Some(pb::PlayerChallengeCache {
                    player_id: p.player.uid,
                    challenge_infos: times.remove(&uid).unwrap_or_default(),
                }),
                ..Default::default()
            };
            let mut order: Vec<_> = times.into_iter().collect();
            order.sort_by_key(|(id, v)| {
                (
                    v.is_empty(),
                    v.iter().map(|x| u64::from(x.use_time)).sum::<u64>(),
                    *id,
                )
            });
            let ids: Vec<_> = order.iter().map(|r| r.0).collect();
            let query = format!(
                "SELECT {} FROM of_native_players p WHERE p.uid=ANY($1)",
                crate::social::FIELDS
            );
            let mut peers = HashMap::new();
            for row in sqlx::query(&query).bind(ids).fetch_all(&mut *tx).await? {
                let v = crate::social::brief(&row, s, Some(p.player.uid))?;
                peers.insert(i64::from(v.player_id), v);
            }
            rsp.rank_info = order
                .into_iter()
                .map(|(id, v)| pb::ChallengeFriendRankInfo {
                    player_info: peers.remove(&id),
                    challenge: Some(pb::PlayerChallengeCache {
                        player_id: id as u32,
                        challenge_infos: v,
                    }),
                })
                .collect();
            tx.commit().await?;
            response(p, 1302, q.packet_id, rsp)?;
            return Ok(true);
        }
        let req = pb::ChallengeStateUpdateReq::decode(q.body.clone())?;
        let receipt = crate::economy::payments::Receipt::scoped(uid, session, q,&[sid,ch]);
        if let Some(raw) = receipt.prior(&mut tx).await? {
            p.send(1322, q.packet_id, raw.into())?;
            return Ok(true);
        }
        let Some(cfg) = self.challenges.get(&req.challenge_id) else {
            fail(p, q, 12)?;
            return Ok(true);
        };
        if cfg.scene != sid || s.dungeon(p).is_some() {
            fail(p, q, 3)?;
            return Ok(true);
        }
        let key = (sid, ch, req.challenge_id);
        let prior = *p.field_challenge.lock().unwrap();
        let mut improved = false;
        let mut frames = Vec::new();
        let mut result = pb::ChallengeData {
            challenge_id: req.challenge_id,
            state: req.battle_state,
            ..Default::default()
        };
        let next = match req.battle_state {
            0 => {
                if prior.is_some_and(|v| v != key) {
                    fail(p, q, 1711)?;
                    return Ok(true);
                }
                Some(key)
            }
            1..=4 => {
                if prior != Some(key) {
                    fail(p, q, 471)?;
                    return Ok(true);
                }
                if req.battle_state == 1 {
                    if req.use_time == 0 {
                        fail(p, q, 3)?;
                        return Ok(true);
                    }
                    result.use_time = req.use_time;
                    result.star = cfg
                        .timers
                        .iter()
                        .filter(|n| u64::from(req.use_time) <= 1000 * u64::from(**n))
                        .count() as u32;
                    let old:Option<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_challenges WHERE uid=$1 AND scene=$2 AND point=$3").bind(uid).bind(i64::from(sid)).bind(i64::from(req.challenge_id)).fetch_optional(&mut *tx).await?;
                    improved = old
                        .as_deref()
                        .map(pb::ChallengeData::decode)
                        .transpose()?
                        .is_none_or(|v| {
                            v.state != 1 || v.use_time == 0 || v.use_time > req.use_time
                        });
                    if improved {
                        sqlx::query("INSERT INTO of_native_challenges VALUES($1,$2,$3,$4) ON CONFLICT(uid,scene,point) DO UPDATE SET payload=excluded.payload").bind(uid).bind(i64::from(sid)).bind(i64::from(req.challenge_id)).bind(result.encode_to_vec()).execute(&mut *tx).await?;
                        crate::story::directory::regions::changed(&mut tx,p,sid,18,req.challenge_id,&mut frames).await?;
                    }
                }
                None
            }
            _ => {
                fail(p, q, 3)?;
                return Ok(true);
            }
        };
        let raw = pb::ChallengeStateUpdateRsp {
            status: 1,
            challenge_data: Some(result),
            ..Default::default()
        }
        .encode_to_vec();
        receipt.save(&mut tx, &raw).await?;
        tx.commit().await?;
        *p.field_challenge.lock().unwrap() = next;
        if improved {
            s.remember_challenge(p, sid, result)
        }
        for(id,pid,b) in frames { p.send(id,pid,b.into())?; }
        p.send(1322, q.packet_id, raw.into())?;
        Ok(true)
    }
}
