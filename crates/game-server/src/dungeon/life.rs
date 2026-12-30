use super::*;
pub(crate) fn apply(team: &mut pb::SceneTeam, down: &[i64]) {
    for a in [&mut team.char1, &mut team.char2, &mut team.char3]
        .into_iter()
        .flatten()
    {
        a.is_dead = down.contains(&i64::from(a.char_id));
    }
}
async fn down(tx: &mut Tx<'_>, uid: i64, scope: i64, visit: i64) -> Result<Vec<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT actor FROM of_native_downed WHERE uid=$1 AND scope=$2 AND visit=$3",
    )
    .bind(uid)
    .bind(scope)
    .bind(visit)
    .fetch_all(&mut **tx)
    .await?)
}
pub(super) async fn enter(
    tx: &mut Tx<'_>,
    uid: i64,
    did: u32,
    visit: u32,
    team: &mut pb::SceneTeam,
) -> Result<()> {
    let scope = i64::from(did);
    let visit = i64::from(visit);
    sqlx::query("DELETE FROM of_native_downed WHERE uid=$1 AND scope=$2 AND visit<>$3")
        .bind(uid)
        .bind(scope)
        .bind(visit)
        .execute(&mut **tx)
        .await?;
    apply(team, &down(tx, uid, scope, visit).await?);
    Ok(())
}
impl Catalog {
    pub(super) async fn life(&self, db: &PgPool, s: &Scene, p: &Peer, q: &Packet) -> Result<bool> {
        let dead = q.msg_id == 1953;
        let actor = if dead {
            pb::CharacterDeadReq::decode(q.body.clone())?.character_id
        } else {
            pb::CharacterReviveReq::decode(q.body.clone())?.character_id
        };
        let uid = i64::from(p.player.uid);
        let mp = crate::multiplayer::service()?;
        let _gate = mp.member_gate(db, uid).await?;
        let mut tx = db.begin().await?;
        let session:i64=sqlx::query_scalar("SELECT coalesce(economic_session,epoch) FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE").bind(uid).bind(p.player.epoch).fetch_one(&mut *tx).await?;
        let receipt = crate::economy::payments::Receipt::new(uid, session, q);
        if let Some(body) = receipt.prior(&mut tx).await? {
            p.send(q.msg_id + 1, q.packet_id, body.into())?;
            return Ok(true);
        }
        // The stock client sends 2213 after the dungeon has already been
        // detached. This is a return acknowledgement, never a world revive.
        if s.boss_return_ack(p, actor, q.packet_id, dead)? {
            p.send(
                2214,
                q.packet_id,
                pb::CharacterReviveRsp { status: 1 }.encode_to_vec().into(),
            )?;
            return Ok(true);
        }
        let Some(team) = s.actor_snapshot(p).and_then(|view| view.team) else {
            fail(p, q, 3)?;
            return Ok(true);
        };
        if actor == 0
            || ![&team.char1, &team.char2, &team.char3]
                .into_iter()
                .filter_map(|v| v.as_ref())
                .any(|c| c.char_id == actor)
        {
            fail(p, q, 3)?;
            return Ok(true);
        }
        let (scope, visit) = if let Some(did) = s.dungeon(p) {
            (
                i64::from(did),
                i64::from(data(&mut tx, uid, did).await?.enter_times),
            )
        } else if let Some(visit) = mp.visit(&mut tx, p).await? {
            (-1, visit)
        } else {
            (0, 0)
        };
        let mut actors = down(&mut tx, uid, scope, visit).await?;
        let actor = i64::from(actor);
        let changed = actors.contains(&actor) != dead;
        let mut frames = vec![];
        if changed {
            if dead {
                if scope < 0 {
                    sqlx::query(
                        "DELETE FROM of_native_downed WHERE uid=$1 AND scope=$2 AND visit<>$3",
                    )
                    .bind(uid)
                    .bind(scope)
                    .bind(visit)
                    .execute(&mut *tx)
                    .await?;
                }
                sqlx::query("INSERT INTO of_native_downed VALUES($1,$2,$3,$4)")
                    .bind(uid)
                    .bind(scope)
                    .bind(visit)
                    .bind(actor)
                    .execute(&mut *tx)
                    .await?;
                actors.push(actor);
                frames = crate::progress::increment(
                    &mut tx,
                    uid,
                    131,
                    crate::progress::Audience::PublishedBook,
                )
                .await?;
            } else {
                if scope > 0 {
                    let max = self.stages.get(&(scope as u32)).map_or(0, |r| r.revivals);
                    let bumped=sqlx::query("INSERT INTO of_native_revivals AS r SELECT $1,$2,$3,1 WHERE $4::bigint>0 ON CONFLICT(uid,did) DO UPDATE SET visit=excluded.visit,used=CASE WHEN r.visit=excluded.visit THEN r.used+1 ELSE 1 END WHERE r.visit<>excluded.visit OR r.used<$4").bind(uid).bind(scope).bind(visit).bind(i64::from(max)).execute(&mut *tx).await?.rows_affected();
                    if bumped == 0 {
                        fail(p, q, 2)?;
                        return Ok(true);
                    }
                }
                sqlx::query("DELETE FROM of_native_downed WHERE uid=$1 AND scope=$2 AND visit=$3 AND actor=$4").bind(uid).bind(scope).bind(visit).bind(actor).execute(&mut *tx).await?;
                actors.retain(|a| *a != actor);
            }
        }
        let body = pb::CharacterDeadRsp { status: 1 }.encode_to_vec();
        receipt.save(&mut tx, &body).await?;
        tx.commit().await?;
        for (id, raw) in frames {
            p.send(id, 0, raw.into())?;
        }
        if changed {
            s.publish_life(p, scope, &actors)?;
        }
        p.send(q.msg_id + 1, q.packet_id, body.into())?;
        Ok(true)
    }
}
