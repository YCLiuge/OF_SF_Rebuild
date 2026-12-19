use super::*;
use sqlx::Row;

pub(crate) async fn enroll(tx: &mut Tx<'_>, uid: i64) -> Result<(), sqlx::Error> {
    if crate::management::rules::active().starter_teachable_actions != 0 {
        return Ok(());
    }
    let manuals: Vec<_> = rules().manuals.values().copied().map(i64::from).collect();
    sqlx::query("UPDATE of_native_players SET full_teaching=false WHERE uid=$1")
        .bind(uid)
        .execute(&mut **tx)
        .await?;
    sqlx::query("INSERT INTO of_native_econ_removed SELECT $1,false,unnest($2::bigint[]) ON CONFLICT DO NOTHING").bind(uid).bind(manuals).execute(&mut **tx).await?;
    Ok(())
}
async fn owns<'e>(
    db: impl sqlx::Executor<'e, Database=sqlx::Postgres>,
    uid: i64,
    conditions: &[u32],
) -> Result<BTreeSet<u32>> {
    let terms: Vec<_> = conditions.iter().copied().map(i64::from).collect();
    let manuals: Vec<_> = conditions
        .iter()
        .map(|id| i64::from(rules().manuals[id]))
        .collect();
    let row = sqlx::query(
        "SELECT full_teaching,
             CASE WHEN NOT full_teaching THEN ARRAY(
                 SELECT achievement FROM of_native_econ_achievements
                 WHERE uid=$1 AND achievement=ANY($2) AND count>0) END AS achieved,
             CASE WHEN NOT full_teaching THEN ARRAY(
                 SELECT payload FROM of_native_econ_inventory
                 WHERE uid=$1 AND NOT instance AND item_key=ANY($3)) END AS manuals
         FROM of_native_players WHERE uid=$1",
    )
    .bind(uid)
    .bind(terms)
    .bind(manuals)
    .fetch_one(db)
    .await?;
    if row.get::<bool, _>("full_teaching") {
        return Ok(conditions.iter().copied().collect());
    }
    let mut owned: BTreeSet<_> = row
        .get::<Vec<i64>, _>("achieved")
        .into_iter()
        .map(|k| k as u32)
        .collect();
    let mut items = BTreeSet::new();
    for raw in row.get::<Vec<Vec<u8>>, _>("manuals") {
        if let Some(m) = pb::ItemDetail::decode(raw.as_slice())?.main_item {
            if matches!(m.item,Some(pb::item_info::Item::BaseItem(b)) if b.num>0) {
                items.insert(m.item_id);
            }
        }
    }
    owned.extend(
        conditions
            .iter()
            .filter(|c| items.contains(&rules().manuals[c])),
    );
    Ok(owned)
}
pub(crate) async fn login_notice(
    db: &PgPool,
    uid: i64,
    full: bool,
    frames: &mut Vec<(u32, Bytes)>,
) -> Result<()> {
    if full {
        return Ok(());
    }
    let cfg = rules();
    let owned = owns(
        db,
        uid,
        &cfg.manuals.keys().copied().collect::<Vec<_>>(),
    )
    .await?;
    let mut notice = pb::AchieveActionUnLockNotice {
        status: 1,
        ..Default::default()
    };
    notice.action_id_lst = cfg
        .menus
        .iter()
        .copied()
        .filter(|m| {
            cfg.menus_study
                .get(m)
                .is_none_or(|(_, cond)| owned.contains(cond))
        })
        .collect();
    if notice.action_id_lst.contains(&10700) {
        if let Some((clip, _)) = cfg.menus_study.get(&10700) {
            notice.action_id_lst.push(*clip);
            notice.action_id_lst.sort_unstable();
            notice.action_id_lst.dedup();
        }
    }
    let now = stamp();
    let learned: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT clip,expires FROM of_native_studied_actions WHERE uid=$1 AND expires>$2",
    )
    .bind(uid)
    .bind(now)
    .fetch_all(db)
    .await?;
    for (clip, when) in learned {
        if cfg
            .study
            .get(&(clip as u32))
            .is_some_and(|g| g.iter().all(|c| !owned.contains(c)))
        {
            notice.study_action.insert(clip as u32, when);
        }
    }
    let mut changed = false;
    for (id, b) in frames.iter_mut() {
        if *id == 2010 {
            *b = wire(notice.clone());
            changed = true;
        }
        if *id == 1720 {
            let mut a = pb::AchieveNotice::decode(b.clone())?;
            a.achieves.retain(|v| {
                !cfg.manuals.contains_key(&v.achieve_id) || owned.contains(&v.achieve_id)
            });
            *b = wire(a);
        }
    }
    if !changed {
        frames.push((2010, wire(notice)));
    }
    Ok(())
}
fn repeated(room: &Room, uid: u32, action: u32) -> bool {
    pairs::repeats(room, uid, action)
        || room.actions.playback.get(&uid).is_some_and(|state| state.repeating(action, Instant::now()))
}

pub(super) async fn handle(db: &PgPool, p: &Peer, q: &Packet, h: &Here) -> Result<()> {
    if q.msg_id == 2209 {
        return learn(db, p, q, h).await;
    }
    let uid = p.player.uid;
    let a = pb::SendActionReq::decode(q.body.clone())?.action_id;
    let digest = gestures::digest(q);
    if p.gesture_receipts.replay(p, q, digest)? {
        return Ok(());
    }
    let cfg = rules();
    if !p.moderation.action(p,q.msg_id,cfg.fireworks.contains(&a)) {return Ok(());}
    if a != 0 && !cfg.menus.contains(&a) && !cfg.clips.contains(&a) {
        return reply(p, q, status(12));
    }
    let clip = if cfg.study.contains_key(&a) {
        Some(a)
    } else {
        cfg.menus_study.get(&a).map(|v| v.0)
    };
    let mut learned = false;
    let mut teach = None;
    if let Some(k) = clip {
        // Check a previously admitted clip before doing any teaching queries.
        if repeated(&h.room.lock().unwrap(), uid, a) {
            crate::telemetry::action_repeat(uid, q.msg_id);
            return p.gesture_receipts.ack(p, q, digest);
        }
        let owned = owns(db, i64::from(uid), &cfg.study[&k]).await?;
        if owned.is_empty() {
            let ok:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_studied_actions WHERE uid=$1 AND clip=$2 AND expires>$3)").bind(i64::from(uid)).bind(i64::from(k)).bind(stamp()).fetch_one(db).await?;
            if !ok {
                return reply(p, q, status(1331));
            }
            learned = true;
        } else if h.regular {
            teach = Some((k, stamp() + 1000 * cfg.teaching_seconds));
        }
    }
    let mut r = h.room.lock().unwrap();
    let Some(m) = r
        .members
        .get(&uid)
        .filter(|m| m.peer.generation == p.generation)
    else {
        return reply(p, q, status(3));
    };
    if repeated(&r, uid, a) {
        crate::telemetry::action_repeat(uid, q.msg_id);
        return p.gesture_receipts.ack(p, q, digest);
    }
    let name = m.view.player_name.clone();
    let position = lead(m);
    let team = p.room_team();
    r.actions.teachers.remove(&uid);
    pairs::cancel(&mut r, uid);
    if a == 0 || cfg.pairs.contains_key(&a) {
        r.actions.playback.remove(&uid);
    } else {
        r.actions.playback.entry(uid).or_default().started(a, Instant::now());
    }
    if a == 0 {
        r.actions.stopped.insert(uid);
    } else {
        r.actions.stopped.remove(&uid);
        r.actions.last_removal.remove(&uid);
    }
    if let Some((k, t)) = teach.filter(|_| team == 0) {
        r.actions.teachers.insert(uid, (k, t));
        let body = wire(pb::SendActionStudyNotice {
            status: 1,
            action_id: k,
            from_player_id: uid,
            from_player_name: name.clone(),
            end_time: t,
        });
        if let Some(notice) = shared_notice(1972, body) {
            let mut recipients = 0;
            for (&id, peer) in &r.members {
                if id != uid
                    && peer.peer.room_team() == 0
                    && position
                        .zip(lead(peer))
                        .is_some_and(|(a, b)| distance(a, b) <= cfg.teaching_distance)
                {
                    notice.offer(&peer.peer);
                    recipients += 1;
                }
            }
            crate::telemetry::room_fanout(uid, 1972, recipients);
        }
    }
    let mut action = pb::SendActionNotice {
        status: 1,
        action_id: a,
        from_player_id: uid,
        from_player_name: name,
        is_study: learned,
        ..Default::default()
    };
    let invite = cfg
        .pairs
        .get(&a)
        .filter(|_| h.regular && team == 0)
        .map(|pair| {
            let t = stamp() / 1000 + cfg.pair_seconds;
            let invite = Arc::new(pairs::Invitation {
                action: a,
                expires: t,
                learned,
            });
            let event = invite.notice(uid);
            r.actions.invites.insert(uid, invite);
            action.end_time = t;
            action.multiple_need_count = pair.need;
            event
        });
    emit(&r, team, 1970, action);
    if let Some(event) = invite {
        emit(&r, team, 1976, event);
    }
    p.gesture_receipts.ack(p, q, digest)
}
async fn learn(db: &PgPool, p: &Peer, q: &Packet, h: &Here) -> Result<()> {
    let v = pb::ActionStudyReq::decode(q.body.clone())?;
    let Some(terms) = rules().study.get(&v.action_id) else {
        return reply(p, q, status(12));
    };
    let learner = p.player.uid;
    let teacher = v.player_id;
    let mut tx = db.begin().await?;
    let epoch =
        crate::economy::operation_session(&mut tx, i64::from(learner), p.player.epoch).await?;
    let receipt = Receipt::new(i64::from(learner), epoch, q);
    if let Some(b) = receipt.prior(&mut tx).await? {
        p.send(2210, q.packet_id, b.into())?;
        return Ok(());
    }
    let offered = || {
        let room = h.room.lock().unwrap();
        h.regular
            && learner != teacher
            && room
                .actions
                .teachers
                .get(&teacher)
                .is_some_and(|&(k, e)| k == v.action_id && e > stamp())
            && room
                .members
                .get(&teacher)
                .filter(|m| m.peer.room_team() == 0)
                .and_then(lead)
                .zip(room.members.get(&learner).and_then(lead))
                .is_some_and(|(a, b)| distance(a, b) <= rules().teaching_distance)
    };
    if !offered() {
        return reply(p, q, status(1334));
    }
    if owns(&mut *tx, i64::from(teacher), terms).await?.is_empty() {
        return reply(p, q, status(1331));
    }
    if !owns(&mut *tx, i64::from(learner), terms).await?.is_empty() {
        return reply(p, q, status(570));
    }
    let now = stamp();
    let expires = now + 86_400_000;
    let n=sqlx::query("INSERT INTO of_native_studied_actions AS s VALUES($1,$2,$3) ON CONFLICT(uid,clip) DO UPDATE SET expires=excluded.expires WHERE s.expires<=$4").bind(i64::from(learner)).bind(i64::from(v.action_id)).bind(expires).bind(now).execute(&mut *tx).await?.rows_affected();
    if n == 0 {
        return reply(p, q, status(570));
    }
    if !offered() {
        return reply(p, q, status(1334));
    }
    let body = wire(status(1));
    receipt.save(&mut tx, &body).await?;
    tx.commit().await?;
    let room = h.room.lock().unwrap();
    let name = room
        .members
        .get(&learner)
        .map(|m| m.view.player_name.clone())
        .unwrap_or_else(|| p.player.name.clone());
    emit(
        &room,
        0,
        2212,
        pb::ActionStudyNotice {
            status: 1,
            player_id: learner,
            name,
            action_id: v.action_id,
        },
    );
    p.send(
        2010,
        0,
        wire(pb::AchieveActionUnLockNotice {
            status: 1,
            study_action: [(v.action_id, expires)].into(),
            ..Default::default()
        }),
    )?;
    p.send(2210, q.packet_id, body)?;
    Ok(())
}
