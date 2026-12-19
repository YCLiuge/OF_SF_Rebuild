use super::*;
use sqlx::Acquire;

fn fail(msg: u32, no: u32, status: i32) -> Frames {
    let raw = if msg == 4503 {
        pb::ActivitySandbagHitRsp {
            status,
            ..Default::default()
        }
        .encode_to_vec()
    } else {
        pb::ActivitySandbagRewardRsp {
            status,
            ..Default::default()
        }
        .encode_to_vec()
    };
    vec![(msg + 1, no, raw)]
}
pub(crate) async fn sandbag_request(
    pool: &PgPool,
    p: &Peer,
    msg: u32,
    no: u32,
    body: &[u8],
    in_plaza: bool,
) -> Result<Frames, sqlx::Error> {
    let uid = i64::from(p.player.uid);
    let (frames, update, bump) =
        transaction(pool, uid, p.player.epoch, msg, no, body, in_plaza).await?;
    if bump {
        REV.fetch_add(1, Ordering::AcqRel);
    }
    if let Some((key, summary)) = update {
        let mut view = p.sandbag.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, slot)) = view.panels.iter_mut().find(|(k, _)| *k == key) {
            *slot = summary;
        }
    }
    Ok(frames)
}
pub(in crate::economy::shop) async fn transaction(
    pool: &PgPool,
    uid: i64,
    epoch: i64,
    msg: u32,
    no: u32,
    body: &[u8],
    in_plaza: bool,
) -> Result<(Frames, Option<(i64, pb::PlayerActivitySandbag)>, bool), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let session = operation_session(&mut tx, uid, epoch).await?;
    let stamp: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch FROM transaction_timestamp()))::bigint")
            .fetch_one(&mut *tx)
            .await?;
    let (id, canonical) = match msg {
        4501 => {
            let q: pb::ActivitySandbagRewardReq = decode(body)?;
            (q.activity_id, q.encode_to_vec())
        }
        4503 => {
            let q: pb::ActivitySandbagHitReq = decode(body)?;
            (q.activity_id, q.encode_to_vec())
        }
        _ => return Err(invalid("unknown sandbag request")),
    };
    let rules = rules()?;
    let Some(row) = rules.rows.iter().find(|r| r.id == id) else {
        return Ok((fail(msg, no, 12), None, false));
    };
    let Some(w) = rules.open(id, stamp, &staged::policy(&mut tx).await?, false) else {
        return Ok((fail(msg, no, 310), None, false));
    };
    let b = rules
        .boards
        .get(&row.board)
        .ok_or_else(|| invalid("unknown sandbag template"))?;
    let mut key = w.key.to_be_bytes().to_vec();
    key.extend(canonical);
    if no != 0 {
        let old:Option<Vec<u8>>=sqlx::query_scalar("SELECT reply FROM of_native_econ_cmd_receipts WHERE uid=$1 AND session=$2 AND cmd=$3 AND packet=$4 AND request=$5").bind(uid).bind(session).bind(msg as i32).bind(i64::from(no)).bind(&key).fetch_optional(&mut *tx).await?;
        if let Some(raw) = old {
            tx.commit().await?;
            return Ok((vec![(msg + 1, no, raw)], None, false));
        }
    }
    let mut save = tx.begin().await?;
    let mut frames = Vec::new();
    let result = if msg == 4503 {
        hit(
            &mut save,
            uid,
            w,
            b,
            stamp,
            in_plaza,
            decode(body)?,
            &mut frames,
        )
        .await?
    } else {
        claim(&mut save, uid, w, b, decode(body)?, &mut frames).await?
    };
    let raw = match result {
        Err(s) => return Ok((fail(msg, no, s), None, false)),
        Ok(bytes) => bytes,
    };
    let total = totals(&mut save, &[w.key])
        .await?
        .get(&w.key)
        .copied()
        .unwrap_or(0);
    let panel = snapshot(&mut save, uid, w, stamp, total).await?;
    frames.push(notice(vec![panel.clone()]));
    frames.push((msg + 1, no, raw.clone()));
    if no != 0 {
        sqlx::query("INSERT INTO of_native_econ_cmd_receipts VALUES($1,$2,$3,$4,$5,$6)")
            .bind(uid)
            .bind(session)
            .bind(msg as i32)
            .bind(i64::from(no))
            .bind(key)
            .bind(raw)
            .execute(&mut *save)
            .await?;
    }
    save.commit().await?;
    tx.commit().await?;
    Ok((frames, Some((w.key, panel)), msg == 4503))
}
async fn hit(
    tx: &mut Tx<'_>,
    uid: i64,
    w: Open,
    b: &Board,
    stamp: i64,
    plaza: bool,
    q: pb::ActivitySandbagHitReq,
    frames: &mut Frames,
) -> Result<Result<Vec<u8>, i32>, sqlx::Error> {
    if !plaza || q.npc_id != b.npc || !(1..=100).contains(&q.hit_count) {
        return Ok(Err(3));
    }
    let d = day(stamp);
    let (level,mut seq):(i32,i64)=sqlx::query_as("SELECT level,coalesce((SELECT max(seq) FROM of_native_sandbag_boxes WHERE uid=$1 AND wire=$2),0) FROM of_native_players WHERE uid=$1").bind(uid).bind(i64::from(w.id)).fetch_one(&mut **tx).await?;
    let history:Vec<(i64,i64,i64)>=sqlx::query_as("SELECT slot,count(*) FILTER(WHERE day=$3),count(*) FROM of_native_sandbag_boxes WHERE uid=$1 AND event=$2 GROUP BY slot").bind(uid).bind(w.key).bind(d).fetch_all(&mut **tx).await?;
    let mut eligible = Vec::new();
    for s in &b.slots {
        let used = history
            .iter()
            .find(|h| h.0 == i64::from(s.index))
            .map_or(0, |h| if s.daily { h.1 } else { h.2 });
        if used < i64::from(s.limit) {
            eligible.push((s, i64::from(s.limit) - used));
        }
    }
    let mut picked = Vec::new();
    let mut log_seq = Vec::new();
    let mut goods = Vec::new();
    let mut quantity = Vec::new();
    let mut slots = Vec::new();
    let mut groups = Vec::new();
    for _ in 0..q.hit_count {
        if eligible.is_empty() {
            break;
        }
        let idx = OsRng.gen_range(0..eligible.len());
        let (s, left) = &mut eligible[idx];
        let group: Vec<_> = s
            .options
            .iter()
            .filter(|p| p.level <= level as u32 && level as u32 <= p.cap)
            .collect();
        if group.is_empty() {
            return Ok(Err(12));
        }
        let prize = group[OsRng.gen_range(0..group.len())];
        let units = OsRng.gen_range(prize.low..=prize.high);
        seq += 1;
        if seq > i64::from(u32::MAX) {
            return Ok(Err(1350));
        }
        slots.push(i64::from(s.index));
        groups.push(i64::from(s.pool));
        goods.push(i64::from(prize.id));
        quantity.push(i64::from(units));
        log_seq.push(seq);
        picked.push(wire((
            seq,
            i64::from(prize.id),
            i64::from(units),
            stamp,
            i64::from(s.pool),
            false,
        )));
        *left -= 1;
        if *left == 0 {
            eligible.swap_remove(idx);
        }
    }
    if !picked.is_empty() {
        sqlx::query("INSERT INTO of_native_sandbag_boxes(uid,event,wire,seq,day,slot,pool,item,qty,created) SELECT $1,$2,$3,seq,$4,slot,pool,item,qty,$5 FROM unnest($6::bigint[],$7::bigint[],$8::bigint[],$9::bigint[],$10::bigint[]) b(seq,slot,pool,item,qty)").bind(uid).bind(w.key).bind(i64::from(w.id)).bind(d).bind(stamp).bind(log_seq).bind(slots).bind(groups).bind(goods).bind(quantity).execute(&mut **tx).await?;
        frames.push((
            4508,
            0,
            pb::ActivitySandbagDropNotice {
                status: OK,
                activity_id: w.id,
                box_list: picked,
            }
            .encode_to_vec(),
        ));
    }
    sqlx::query("INSERT INTO of_native_sandbag_days VALUES($1,$2,$3,$4) ON CONFLICT(uid,event,day) DO UPDATE SET hits=of_native_sandbag_days.hits+excluded.hits").bind(uid).bind(w.key).bind(d).bind(i64::from(q.hit_count)).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO of_native_sandbag_totals VALUES($1,$2,$3) ON CONFLICT(event,stripe) DO UPDATE SET hits=of_native_sandbag_totals.hits+excluded.hits").bind(w.key).bind((uid%128) as i16).bind(i64::from(q.hit_count)).execute(&mut **tx).await?;
    Ok(Ok(pb::ActivitySandbagHitRsp {
        status: OK,
        activity_id: w.id,
        npc_id: q.npc_id,
        hit_count: q.hit_count,
    }
    .encode_to_vec()))
}
async fn claim(
    tx: &mut Tx<'_>,
    uid: i64,
    w: Open,
    b: &Board,
    q: pb::ActivitySandbagRewardReq,
    frames: &mut Frames,
) -> Result<Result<Vec<u8>, i32>, sqlx::Error> {
    if q.seq_list.is_empty() || q.seq_list.len() != q.seq_list.iter().collect::<Set<_>>().len() {
        return Ok(Err(3));
    }
    let ids = q
        .seq_list
        .iter()
        .copied()
        .map(i64::from)
        .collect::<Vec<_>>();
    let mut amounts = Map::<u32, i64>::new();
    let mut order = Vec::new();
    let mut add = |id: u32, n: i64| {
        if !amounts.contains_key(&id) {
            order.push(id)
        }
        *amounts.entry(id).or_default() += n;
    };
    match q.reward_type {
        1 => {
            let total = totals(tx, &[w.key])
                .await?
                .get(&w.key)
                .copied()
                .unwrap_or(0);
            let claimed:Set<i64>=sqlx::query_scalar("SELECT tier FROM of_native_sandbag_milestones WHERE uid=$1 AND event=$2 AND tier=ANY($3)").bind(uid).bind(w.key).bind(&ids).fetch_all(&mut **tx).await?.into_iter().collect();
            for &tier in &q.seq_list {
                let Some(t) = b.tiers.get(&tier) else {
                    return Ok(Err(3));
                };
                if total < t.count {
                    return Ok(Err(2));
                }
                if claimed.contains(&i64::from(tier)) {
                    return Ok(Err(207));
                }
                for &(id, qty) in &t.gains {
                    add(id, qty);
                }
            }
            sqlx::query(
                "INSERT INTO of_native_sandbag_milestones SELECT $1,$2,unnest($3::bigint[])",
            )
            .bind(uid)
            .bind(w.key)
            .bind(&ids)
            .execute(&mut **tx)
            .await?;
        }
        0 => {
            let stored:Vec<(i64,i64,i64,bool)>=sqlx::query_as("SELECT seq,item,qty,used FROM of_native_sandbag_boxes WHERE uid=$1 AND event=$2 AND seq=ANY($3)").bind(uid).bind(w.key).bind(&ids).fetch_all(&mut **tx).await?;
            let by_seq: Map<_, _> = stored
                .into_iter()
                .map(|(key, item, qty, used)| (key, (item, qty, used)))
                .collect();
            for seq in &ids {
                let Some(&(id, qty, used)) = by_seq.get(seq) else {
                    return Ok(Err(3));
                };
                if used {
                    return Ok(Err(207));
                }
                add(id as u32, qty);
            }
            sqlx::query("UPDATE of_native_sandbag_boxes SET used=true WHERE uid=$1 AND event=$2 AND seq=ANY($3)").bind(uid).bind(w.key).bind(&ids).execute(&mut **tx).await?;
        }
        _ => return Ok(Err(3)),
    }
    let mut trade = Trade::load(
        tx,
        uid,
        &order.iter().copied().map(i64::from).collect::<Vec<_>>(),
    )
    .await?;
    let mut rewards = Vec::new();
    for id in order {
        let Some(template) = catalog::get()?.items.get(&id) else {
            return Ok(Err(12));
        };
        let won = match template.tag {
            5 => trade.grant_many(id, amounts[&id], None),
            1 | 9 | 18 | 26 | 32 | 33 | 34 | 40 | 45 => {
                trade.change(id, amounts[&id]).map(|v| vec![v])
            }
            _ => Err(12),
        };
        match won {
            Ok(granted) => rewards.extend(granted),
            Err(s) => return Ok(Err(s)),
        }
    }
    let pack = trade.save(tx, uid).await?;
    if !pack.items.is_empty() {
        frames.push((1400, 0, pack.encode_to_vec()));
    }
    Ok(Ok(pb::ActivitySandbagRewardRsp {
        status: OK,
        activity_id: w.id,
        seq_list: q.seq_list,
        rewards,
    }
    .encode_to_vec()))
}
