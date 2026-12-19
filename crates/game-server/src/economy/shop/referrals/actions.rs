use super::*;
use sqlx::Acquire;

fn reply(msg: u32, status: i32, id: u32, goal: u32, items: Vec<pb::ItemDetail>) -> Vec<u8> {
    match msg {
        2252 => pb::ActivityInviteRewardClaimRsp {
            status,
            activity_id: id,
            condition_id: goal,
            rewards: items,
        }
        .encode_to_vec(),
        4511 => pb::ActivityRecallRewardClaimRsp {
            status,
            activity_id: id,
            condition_id: goal,
            rewards: items,
        }
        .encode_to_vec(),
        2254 => pb::InviteCodeUseRsp {
            status,
            rewards: items,
        }
        .encode_to_vec(),
        _ => pb::RecallCodeUseRsp {
            status,
            rewards: items,
        }
        .encode_to_vec(),
    }
}
pub(crate) async fn referral_request(
    pool: &PgPool,
    peer: &Peer,
    msg: u32,
    packet: u32,
    body: &[u8],
) -> Result<Frames, sqlx::Error> {
    let (out, owner) = transaction(
        pool,
        i64::from(peer.player.uid),
        peer.player.epoch,
        msg,
        packet,
        body,
    )
    .await?;
    if let Some(owner) = owner {
        peer.referral_dirty.store(true, Ordering::Release);
        if let Some(p) = crate::network::current_peer(owner as u32) {
            p.referral_dirty.store(true, Ordering::Release);
        }
    }
    Ok(out)
}
pub(super) async fn transaction(
    pool: &PgPool,
    uid: i64,
    epoch: i64,
    msg: u32,
    packet: u32,
    body: &[u8],
) -> Result<(Frames, Option<i64>), sqlx::Error> {
    let (id, goal, code) = match msg {
        2252 | 4511 => {
            let q: pb::ActivityInviteRewardClaimReq = decode(body)?;
            (q.activity_id, q.condition_id, None)
        }
        2254 | 4513 => {
            let q: pb::InviteCodeUseReq = decode(body)?;
            (0, 0, Some(q.code.trim().to_uppercase()))
        }
        _ => return Err(invalid("unknown referral command")),
    };
    let mut tx = pool.begin().await?;
    let stamp: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch FROM transaction_timestamp()))::bigint")
            .fetch_one(&mut *tx)
            .await?;
    let cfg = staged::policy(&mut tx).await?;
    let r = rules()?;
    let fail = |s| {
        (
            vec![(msg + 1, packet, reply(msg, s, id, goal, vec![]))],
            None,
        )
    };
    let target = if let Some(code) = &code {
        if code.len() != 10 || !code.is_ascii() {
            None
        } else {
            sqlx::query_as::<_, (i64, i64)>(
                "SELECT event,owner FROM of_native_referral_codes WHERE code=$1",
            )
            .bind(code)
            .fetch_optional(&mut *tx)
            .await?
        }
    } else {
        None
    };
    // Two players can redeem one another's independent codes concurrently.
    // Acquire all participating player rows in ascending UID before checking the session.
    if let Some((_, owner)) = target {
        if owner != uid {
            sqlx::query(
                "SELECT uid FROM of_native_players WHERE uid=ANY($1) ORDER BY uid FOR UPDATE",
            )
            .bind(vec![uid, owner])
            .fetch_all(&mut *tx)
            .await?;
        }
    }
    let session = operation_session(&mut tx, uid, epoch).await?;
    if code.is_some() && target.is_none() {
        return Ok(fail(pb::StatusCode::InviteCodeNotExist as i32));
    }
    if target.is_some_and(|(_, owner)| owner == uid) {
        return Ok(fail(pb::StatusCode::InviteCodeIsSelf as i32));
    }
    let wire = target.map_or(id, |(key, _)| key as u32);
    let Some(w) = r
        .entries
        .iter()
        .find(|p| p.id == wire)
        .and_then(|p| p.open(stamp, &cfg, false))
    else {
        return Ok(fail(1510));
    };
    let accepts = match msg {
        2252 | 2254 => w.row.kind == 8,
        4511 => matches!(w.row.kind, 10 | 11),
        4513 => w.row.kind == 10,
        _ => false,
    };
    if !accepts || target.is_some_and(|(key, _)| key != w.key) {
        return Ok(fail(1510));
    }
    let mut key = w.key.to_be_bytes().to_vec();
    key.extend_from_slice(body);
    if packet != 0 {
        let cached:Option<Vec<u8>>=sqlx::query_scalar("SELECT reply FROM of_native_econ_cmd_receipts WHERE uid=$1 AND session=$2 AND cmd=$3 AND packet=$4 AND request=$5").bind(uid).bind(session).bind(msg as i32).bind(i64::from(packet)).bind(&key).fetch_optional(&mut *tx).await?;
        if let Some(raw) = cached {
            tx.commit().await?;
            return Ok((vec![(msg + 1, packet, raw)], None));
        }
    }
    let is_returning: bool = if w.row.kind == 11 || msg == 4513 {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM of_native_referral_presence WHERE uid=$1 AND until>$2)",
        )
        .bind(uid)
        .bind(stamp)
        .fetch_one(&mut *tx)
        .await?
    } else {
        false
    };
    let mut save = tx.begin().await?;
    let mut views = vec![w];
    let amounts = if let Some((_, owner)) = target {
        let rewards = if w.row.kind == 10 {
            let Some(paired) = r
                .entries
                .iter()
                .find(|p| p.id == w.row.peer)
                .and_then(|p| p.open(stamp, &cfg, false))
                .filter(|p| p.key == related(w.key, w.row.peer) && is_returning)
            else {
                return Ok(fail(1510));
            };
            views.push(paired);
            &paired.row.items
        } else {
            &w.row.items
        };
        let registered: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM of_native_referral_links WHERE guest=$1 AND event=$2)",
        )
        .bind(uid)
        .bind(w.key)
        .fetch_one(&mut *save)
        .await?;
        if registered {
            return Ok(fail(1511));
        }
        let bound = sqlx::query(
            "INSERT INTO of_native_referral_bound VALUES($1,$2) ON CONFLICT DO NOTHING",
        )
        .bind(uid)
        .bind(w.key)
        .execute(&mut *save)
        .await?;
        if bound.rows_affected() == 0 {
            return Ok(fail(207));
        }
        sqlx::query("INSERT INTO of_native_referral_links SELECT $1,$2,$3,count(*) FROM of_native_econ_gift_receipts WHERE uid=$1").bind(uid).bind(w.key).bind(owner).execute(&mut *save).await?;
        if w.row.kind == 10 {
            day_seen(&mut save, uid, w.key, stamp).await?;
        }
        rewards
    } else {
        if w.row.kind == 11 && !is_returning {
            return Ok(fail(1510));
        }
        let Some(t) = w
            .row
            .tasks
            .iter()
            .find(|t| t.goal == goal && !t.items.is_empty())
        else {
            return Ok(fail(12));
        };
        let awards: Set<i64> = sqlx::query_scalar(
            "SELECT goal FROM of_native_referral_claims WHERE uid=$1 AND event=$2",
        )
        .bind(uid)
        .bind(w.key)
        .fetch_all(&mut *save)
        .await?
        .into_iter()
        .collect();
        if awards.contains(&i64::from(goal)) {
            return Ok(fail(1513));
        }
        if t.previous != 0 && !awards.contains(&i64::from(t.previous))
            || counts(&mut save, uid, w)
                .await?
                .get(&t.condition)
                .copied()
                .unwrap_or(0)
                < t.target
        {
            return Ok(fail(1514));
        }
        sqlx::query("INSERT INTO of_native_referral_claims VALUES($1,$2,$3)")
            .bind(uid)
            .bind(w.key)
            .bind(i64::from(goal))
            .execute(&mut *save)
            .await?;
        &t.items
    };
    let (items, mut out) =
        match crate::economy::grants::activity_rewards(&mut save, uid, amounts).await? {
            Ok(r) => r,
            Err(s) => return Ok(fail(s)),
        };
    for w in views {
        out.extend(view(&mut save, uid, w, stamp, None).await?.0);
    }
    let raw = reply(msg, OK, id, goal, items);
    if packet != 0 {
        sqlx::query("INSERT INTO of_native_econ_cmd_receipts VALUES($1,$2,$3,$4,$5,$6)")
            .bind(uid)
            .bind(session)
            .bind(msg as i32)
            .bind(i64::from(packet))
            .bind(key)
            .bind(&raw)
            .execute(&mut *save)
            .await?;
    }
    out.push((msg + 1, packet, raw));
    save.commit().await?;
    tx.commit().await?;
    Ok((out, target.map(|(_, u)| u)))
}
