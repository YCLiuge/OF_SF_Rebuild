use super::*;
type Row = (i32, i64, i64, i64, i64);
pub(super) struct Activities {
    puzzles: HashMap<(u32, u32), (u32, u32)>,
    battles: HashMap<u32, (i64, i64)>,
    voices: HashSet<u32>,
    limit: i64,
    fallback: u32,
    ttl: i64,
    actors: HashMap<u32, u32>,
    growth: HashMap<u32, HashMap<u32, u32>>,
}
impl Activities {
    pub(super) fn load(root: &Path) -> Result<Self> {
        let mut puzzles = HashMap::new();
        for r in catalog::rows(root, "Riddle", "riddle")? {
            let id = num(&r, "i_d");
            let region = r["asset_full_name"]
                .as_str()
                .and_then(|s| s.split('/').nth(2));
            let map = match region {
                Some("SceneChristmas") => 1001,
                Some("SceneHotpot") => 1002,
                _ => (id % 100000 / 1000).max(1),
            };
            puzzles.insert(
                (map, id),
                (
                    num(&r, "reward_pool_i_d"),
                    num(&r, "repeat_reward_pool_i_d"),
                ),
            );
        }
        let battles = catalog::rows(root, "BattleEncounter", "battle_encounter")?
            .into_iter()
            .map(|r| {
                (
                    num(&r, "i_d"),
                    (i64::from(num(&r, "live_timer")), i64::from(num(&r, "c_d"))),
                )
            })
            .collect();
        let voices = catalog::rows(root, "VoiceRegion", "region")?
            .into_iter()
            .filter(|v| num(v, "new_voice_region_refresh_type") == 1)
            .map(|v| num(&v, "i_d"))
            .collect();
        let limits: HashMap<_, _> = catalog::rows(root, "GlobalConfig", "config")?
            .into_iter()
            .filter_map(|v| {
                Some((
                    v["key"].as_str()?.to_owned(),
                    v["values"][0].as_str()?.parse::<u32>().ok()?,
                ))
            })
            .collect();
        let ttl = catalog::rows(root, "TreasureBox", "encounter_treasure_box")?
            .into_iter()
            .find(|v| num(v, "i_d") == 300000)
            .map(|v| i64::from(num(&v, "auto_disappear")))
            .context("encounter box TTL")?;
        let actors = catalog::rows(root, "Character", "character")?
            .into_iter()
            .map(|v| (num(&v, "i_d"), num(&v, "growth_level_i_d")))
            .collect();
        let growth = catalog::rows(root, "Character", "level")?
            .into_iter()
            .map(|v| {
                (
                    num(&v, "i_d"),
                    v["level_info"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|g| (num(g, "level"), num(g, "need_exp")))
                        .collect(),
                )
            })
            .collect();
        Ok(Self {
            puzzles,
            battles,
            voices,
            limit: i64::from(
                *limits
                    .get("RiddleTreasureLimitCountEveryDay")
                    .context("riddle daily cap")?,
            ),
            fallback: *limits
                .get("RiddleTreasureLimitRewardPoolID")
                .context("riddle fallback")?,
            ttl,
            actors,
            growth,
        })
    }
}
fn withheld(key: u32) -> bool {
    matches!(key, 999 | 4070 | 4071 | 4072)
}
async fn cleanup(tx: &mut Tx<'_>, uid: i64, map: Option<u32>) -> Result<Frames> {
    let sid = map.map(i64::from);
    sqlx::query("UPDATE of_native_field_activity SET state=4,started=0 WHERE uid=$1 AND ($2::bigint IS NULL OR scene=$2) AND started<>0").bind(uid).bind(sid).execute(&mut **tx).await?;
    let pending:Vec<(i64,i64,Vec<u8>)>=sqlx::query_as("SELECT scene,idx,payload FROM of_native_field_prizes WHERE uid=$1 AND ($2::bigint IS NULL OR scene=$2) AND NOT claimed AND template IN(2001,2002) AND payload IS NOT NULL").bind(uid).bind(sid).fetch_all(&mut **tx).await?;
    let mut totals = BTreeMap::new();
    for (s, i, b) in pending {
        let mut v = pb::TreasureBoxData::decode(b.as_slice())?;
        if v.r#type != 3 {
            continue;
        }
        for d in v.rewards.drain(..) {
            if let Some(m) = d.main_item {
                if let Some(pb::item_info::Item::BaseItem(b)) = m.item {
                    *totals.entry(m.item_id).or_insert(0i64) += b.num;
                }
            }
        }
        sqlx::query("UPDATE of_native_field_prizes SET payload=$4,claimed=true WHERE uid=$1 AND scene=$2 AND idx=$3").bind(uid).bind(s).bind(i).bind(v.encode_to_vec()).execute(&mut **tx).await?;
    }
    let mut frames = vec![];
    if !totals.is_empty() {
        let items = totals
            .into_iter()
            .map(|(item_id, num)| pb::BaseItem { item_id, num })
            .collect();
        let mut m = crate::economy::letter(
            tx,
            uid,
            "系统",
            "挑战遗失物".into(),
            "你在探索过程中遗失的物品，有其他探索队的好心人给你寄了过来~",
            items,
            false,
        )
        .await?;
        m.model_id = 3;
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
    Ok(frames)
}
// One indexed join loads a batch of previously published previews and visible treasure.
async fn states(
    tx: &mut Tx<'_>,
    uid: i64,
    map: u32,
    rows: &[(u32, Row)],
    ch: u32,
    now: i64,
) -> Result<Vec<(pb::BattleEncounterData, i64)>> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<i64> = rows.iter().map(|r| i64::from(r.0)).collect();
    let chests: Vec<i64> = rows.iter().map(|r| r.1 .4).collect();
    let data:Vec<(i64,Option<i64>,Option<i64>,Option<i64>)>=sqlx::query_as("SELECT x.id,g.cycle,g.template,CASE WHEN z.channel IS NULL OR(z.channel=$5 AND (z.expires=0 OR z.expires>$6)) THEN b.template END FROM unnest($3::bigint[],$4::bigint[]) x(id,idx) LEFT JOIN of_native_encounter_gifts g ON g.uid=$1 AND g.scene=$2 AND g.point=x.id LEFT JOIN of_native_field_prizes b ON b.uid=$1 AND b.scene=$2 AND b.idx=x.idx AND NOT b.claimed LEFT JOIN of_native_encounter_chest_channels z ON z.uid=b.uid AND z.idx=b.idx")
        .bind(uid).bind(i64::from(map)).bind(&ids).bind(chests).bind(i64::from(ch)).bind(now).fetch_all(&mut **tx).await?;
    let marks: HashMap<_, _> = data
        .into_iter()
        .map(|(k, c, g, b)| (k as u32, (c, g, b)))
        .collect();
    let mut store = (vec![], vec![], vec![]);
    let mut out = Vec::with_capacity(rows.len());
    for &(key, (saved, _, started, available, _)) in rows {
        let life = cfg()?.activities.battles.get(&key).map_or(0, |r| r.0);
        let live = started > 0 && now - started <= life;
        let current = if withheld(key) {
            4
        } else if available > now || live {
            saved
        } else {
            0
        };
        let (cycle, preview, box_id) = marks.get(&key).copied().unwrap_or_default();
        let template = if current == 0 {
            if cycle == Some(available) {
                preview.unwrap_or(0)
            } else {
                let val = if live
                    || rand::thread_rng().gen_range(0..100)
                        < crate::management::rules::active().monster_gift_percent
                {
                    300000
                } else {
                    0
                };
                store.0.push(i64::from(key));
                store.1.push(available);
                store.2.push(val);
                val
            }
        } else if current == 1 {
            box_id.unwrap_or(0)
        } else {
            0
        };
        out.push((
            pb::BattleEncounterData {
                battle_id: key,
                state: current,
                box_id: template as u32,
            },
            if live { started + life + 1 } else { available },
        ));
    }
    if !store.0.is_empty() {
        sqlx::query("INSERT INTO of_native_encounter_gifts SELECT $1,$2,k,c,t FROM unnest($3::bigint[],$4::bigint[],$5::bigint[]) v(k,c,t) ON CONFLICT(uid,scene,point) DO UPDATE SET cycle=excluded.cycle,template=excluded.template").bind(uid).bind(i64::from(map)).bind(store.0).bind(store.1).bind(store.2).execute(&mut **tx).await?;
    }
    Ok(out)
}
pub(super) async fn restore(db: &PgPool, p: &Peer, view: &mut Views) -> Result<()> {
    let uid = i64::from(p.player.uid);
    let mut tx = db.begin().await?;
    sqlx::query("SELECT FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE")
        .bind(uid)
        .bind(p.player.epoch)
        .fetch_one(&mut *tx)
        .await?;
    let out = cleanup(&mut tx, uid, None).await?;
    let rows:Vec<(i64,i32,i64,i32,i64,i64,i64,i64)>=sqlx::query_as("SELECT scene,kind,point,state,wins,started,available,chest FROM of_native_field_activity WHERE uid=$1 ORDER BY scene,point").bind(uid).fetch_all(&mut *tx).await?;
    let mut by_map: BTreeMap<u32, Vec<(u32, Row)>> = BTreeMap::new();
    for (s, k, key, st, wins, started, available, chest) in rows {
        let (map, key) = (s as u32, key as u32);
        if k == 1 {
            view.riddles.entry(map).or_default().insert(
                key,
                pb::RiddleData {
                    riddle_id: key,
                    state: st,
                    is_win: wins > 0 && st == 1,
                },
            );
        } else if cfg()?.activities.battles.contains_key(&key) {
            by_map
                .entry(map)
                .or_default()
                .push((key, (st, wins, started, available, chest)));
        }
    }
    for (map, rows) in by_map {
        for (v, until) in states(&mut tx, uid, map, &rows, p.player.channel, stamp()).await? {
            view.encounters
                .entry(map)
                .or_default()
                .insert(v.battle_id, (v, until));
        }
    }
    let gifts:Vec<(i64,i64,i64,i64,i64,i64)>=sqlx::query_as("SELECT a.scene,a.point,b.idx,z.channel,z.expires,b.template FROM of_native_field_activity a JOIN of_native_field_prizes b ON b.uid=a.uid AND b.scene=a.scene AND b.idx=a.chest AND NOT b.claimed JOIN of_native_encounter_chest_channels z ON z.uid=b.uid AND z.idx=b.idx WHERE a.uid=$1 AND a.kind=2 AND a.state=1").bind(uid).fetch_all(&mut *tx).await?;
    for (m, k, idx, ch, end, id) in gifts {
        view.markers.insert(
            (m as u32, k as u32),
            (idx as u32, ch as u32, end, id as u32),
        );
    }
    let boxes:Vec<(i64,i64,bool,Vec<u8>)>=sqlx::query_as("SELECT scene,template,claimed,payload FROM of_native_field_boxes WHERE uid=$1 AND payload IS NOT NULL AND (refresh=0 OR refresh>$2)").bind(uid).bind(stamp()).fetch_all(&mut *tx).await?;
    for (s, id, claimed, b) in boxes {
        let b = pb::TreasureBoxData::decode(b.as_slice())?;
        if claimed
            && b.next_refresh_time == 0
            && loot::get()?
                .refresh
                .get(&(id as u32))
                .is_some_and(|v| *v > 0)
        {
            continue;
        }
        view.boxes.entry(s as u32).or_default().insert(b.index, b);
    }
    tx.commit().await?;
    for (id, pid, b) in out {
        p.send(id, pid, b.into())?;
    }
    Ok(())
}
pub(crate) async fn depart(db: &PgPool, p: &Peer, map: u32) -> Result<()> {
    let work = {
        let mut v = p.field_view.lock().unwrap();
        v.voices.clear();
        v.riddles.contains_key(&map) || v.encounters.contains_key(&map)
    };
    if !work {
        return Ok(());
    }
    let uid = i64::from(p.player.uid);
    let mut tx = db.begin().await?;
    sqlx::query("SELECT FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE")
        .bind(uid)
        .bind(p.player.epoch)
        .fetch_one(&mut *tx)
        .await?;
    let out = cleanup(&mut tx, uid, Some(map)).await?;
    tx.commit().await?;
    {
        let mut v = p.field_view.lock().unwrap();
        if let Some(r) = v.riddles.get_mut(&map) {
            for i in r.values_mut().filter(|i| i.state == 0) {
                i.state = 4;
                i.is_win = false;
            }
        }
        if let Some(r) = v.encounters.get_mut(&map) {
            for (c, until) in r.values_mut().filter(|(i, _)| i.state == 0) {
                c.state = 0;
                c.box_id = 0;
                *until = 0;
            }
        }
    }
    for (id, pid, b) in out {
        p.send(id, pid, b.into())?;
    }
    Ok(())
}
impl Catalog {
    pub(in crate::dungeon) async fn activity(
        &self,
        db: &PgPool,
        s: &Scene,
        p: &Peer,
        q: &Packet,
    ) -> Result<bool> {
        let Some((map, ch)) = s.location(p).filter(|_| s.dungeon(p).is_none()) else {
            fail(p, q, 3)?;
            return Ok(true);
        };
        let cfg = &cfg()?.activities;
        if q.msg_id == 1951 {
            let id = pb::CollectVoiceRegionReq::decode(q.body.clone())?.voice_id;
            if map != 100 || !cfg.voices.contains(&id) {
                fail(p, q, 3)?
            } else {
                p.field_view.lock().unwrap().voices.insert((map, ch, id));
                response(
                    p,
                    1952,
                    q.packet_id,
                    pb::CollectVoiceRegionRsp {
                        status: 1,
                        voice_id: id,
                    },
                )?
            }
            return Ok(true);
        }
        let uid = i64::from(p.player.uid);
        let mut tx = db.begin().await?;
        let(level,world,epoch):(i32,i32,i64)=sqlx::query_as("SELECT level,coalesce(world_selected,0),coalesce(economic_session,epoch) FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE").bind(uid).bind(p.player.epoch).fetch_one(&mut *tx).await?;
        let now = stamp();
        if q.msg_id == 1329 {
            let ids = pb::BattleEncounterInfoReq::decode(q.body.clone())?.encounter_ids;
            if ids.len() > 512
                || ids
                    .iter()
                    .any(|n| !cfg.battles.contains_key(n) || n / 1000 != map)
            {
                fail(p, q, 3)?;
                return Ok(true);
            }
            let mut seen = HashSet::new();

            let mut recorded = BTreeMap::new();
            let rows:Vec<(i64,i32,i64,i64,i64,i64)>=sqlx::query_as("SELECT point,state,wins,started,available,chest FROM of_native_field_activity WHERE uid=$1 AND scene=$2 AND kind=2").bind(uid).bind(i64::from(map)).fetch_all(&mut *tx).await?;
            for (key, a, b, c, d, e) in rows {
                recorded.insert(key as u32, (a, b, c, d, e));
            }
            let selected: Vec<_> = ids
                .into_iter()
                .filter(|k| seen.insert(*k))
                .map(|k| (k, recorded.get(&k).copied().unwrap_or((4, 0, 0, 0, 0))))
                .collect();
            let entries = states(&mut tx, uid, map, &selected, ch, now).await?;
            tx.commit().await?;
            {
                let mut v = p.field_view.lock().unwrap();
                let list = v.encounters.entry(map).or_default();
                for (e, until) in &entries {
                    if recorded.contains_key(&e.battle_id) {
                        list.insert(e.battle_id, (*e, *until));
                    }
                }
            }
            response(
                p,
                1330,
                q.packet_id,
                pb::BattleEncounterInfoRsp {
                    status: 1,
                    encounters: entries.into_iter().map(|v| v.0).collect(),
                },
            )?;
            return Ok(true);
        }
        let rec = crate::economy::payments::Receipt::scoped(uid, epoch, q, &[map, ch]);
        if let Some(b) = rec.prior(&mut tx).await? {
            p.send(q.msg_id + 1, q.packet_id, b.into())?;
            return Ok(true);
        }
        let (kind, key, phase, win) = if q.msg_id == 1323 {
            let r = pb::RiddleStateUpdateReq::decode(q.body.clone())?;
            (1, r.riddle_id, r.battle_state, r.is_win)
        } else {
            let r = pb::BattleEncounterStateUpdateReq::decode(q.body.clone())?;
            (2, r.encounter_id, r.battle_state, true)
        };
        let puzzle = cfg.puzzles.get(&(map, key));
        let battle = cfg
            .battles
            .get(&key)
            .filter(|_| key / 1000 == map && !withheld(key));
        if !(0..=4).contains(&phase)
            || (kind == 1 && (puzzle.is_none() || win && phase != 1))
            || (kind == 2 && battle.is_none())
        {
            fail(p, q, 3)?;
            return Ok(true);
        }
        let (mut st,mut wins,mut started,mut available,mut chest):Row=sqlx::query_as("SELECT state,wins,started,available,chest FROM of_native_field_activity WHERE uid=$1 AND scene=$2 AND kind=$3 AND point=$4").bind(uid).bind(i64::from(map)).bind(kind).bind(i64::from(key)).fetch_optional(&mut *tx).await?.unwrap_or((4,0,0,0,0));
        let (live, cd) = battle.copied().unwrap_or((0, 0));
        let expired = kind == 2 && started > 0 && now - started > live;
        let won = phase == 1 && win;
        let mut preview = 0;
        let mut prize = None;
        let mut frames = vec![];
        if phase == 0 {
            if kind == 2 {
                if now < available {
                    fail(p, q, 3)?;
                    return Ok(true);
                }
                preview = gift(&mut tx, uid, map, key, available, started != 0 && !expired).await?;
            }
            if started == 0 || expired {
                started = now
            }
            st = 0;
        } else if won {
            if st != 1 || wins == 0 {
                if st != 0 || started == 0 || expired {
                    fail(p, q, 3)?;
                    return Ok(true);
                }
                // Story and battle settlement can both unlock prayers below.
                if kind == 2 {
                    frames.extend(
                        crate::economy::prayer::record_assigned(&mut tx, p, 5, &[i64::from(map)])
                            .await?,
                    );
                }
                let template = if let Some(&(first, repeat)) = puzzle.filter(|_| kind == 1) {
                    let day = &crate::economy::calendar::format(now + 10800)[..10];
                    let n:i64=sqlx::query_scalar("INSERT INTO of_native_riddle_daily AS d VALUES($1,$2,1) ON CONFLICT(uid) DO UPDATE SET count=CASE WHEN d.day=excluded.day THEN d.count+1 ELSE 1 END,day=excluded.day RETURNING count").bind(uid).bind(day).fetch_one(&mut *tx).await?;
                    if n > cfg.limit {
                        0
                    } else if wins == 0 {
                        first
                    } else {
                        repeat
                    }
                } else {
                    gift(&mut tx, uid, map, key, available, true).await?
                };
                if template > 0 {
                    let items = if kind == 1 {
                        let amounts = self.rewards(template, world as u32, level as u32);
                        if amounts.is_empty() {
                            fail(p, q, 12)?;
                            return Ok(true);
                        }
                        amounts
                            .into_iter()
                            .map(|(id, n)| loot::get()?.preview(id, n))
                            .collect::<Result<Vec<_>>>()?
                    } else {
                        super::cfg()?
                            .boxes
                            .roll(
                                &mut tx,
                                uid,
                                map,
                                template,
                                true,
                                level as u32,
                                world as u32,
                            )
                            .await?
                    };
                    let b = make_prize(
                        &mut tx,
                        uid,
                        map,
                        template,
                        if kind == 1 { 3 } else { 2 },
                        items,
                    )
                    .await?;
                    chest = i64::from(b.index);
                    if kind == 2 {
                        sqlx::query(
                            "INSERT INTO of_native_encounter_chest_channels VALUES($1,$2,$3,$4)",
                        )
                        .bind(uid)
                        .bind(chest)
                        .bind(i64::from(ch))
                        .bind(now + cfg.ttl)
                        .execute(&mut *tx)
                        .await?;
                    }
                } else {
                    chest = 0;
                    if kind == 1 {
                        let amounts = self.rewards(cfg.fallback, world as u32, level as u32);
                        if !amounts.is_empty() {
                            let (_, f) =
                                crate::economy::story_grant(&mut tx, uid, &amounts, false).await?;
                            frames.extend(f);
                        }
                    }
                }
                if kind == 2 && wins == 0 && key == 1073 {
                    actor_exp(&mut tx, uid, s, p, cfg, &mut frames).await?;
                }
                for (event, param) in if kind == 1 {
                    vec![(102, Some(map)), (118, None)]
                } else {
                    vec![
                        (103, Some(map)),
                        (5, Some(map)),
                        (45, Some(key)),
                        (115, None),
                    ]
                } {
                    let params = param.into_iter().map(i64::from).collect::<Vec<_>>();
                    frames.extend(
                        crate::progress::increment_with_params(
                            &mut tx,
                            uid,
                            event,
                            &params,
                            crate::progress::Audience::Book,
                        )
                        .await?
                        .into_iter()
                        .map(|(id, b)| (id, 0, b)),
                    );
                    crate::story::directory::fact(&mut tx, p, event, param, &mut frames).await?;
                }
                if kind == 2 {
                    frames.extend(crate::economy::prayer::unlock(&mut tx, p).await?);
                }
                st = 1;
                wins += 1;
                started = 0;
                available = if kind == 2 { now + cd } else { 0 };
            }
            prize = chests::shown(&mut tx, uid, map, chest as u32, ch).await?;
        } else {
            if kind == 2 && started != 0 {
                available = now + cd;
            }
            if phase == 2 && kind == 1 && started > 0 {
                st = 0;
            } else {
                st = if kind == 2 {
                    4
                } else if phase == 1 {
                    3
                } else {
                    phase
                };
                started = 0;
            }
        }
        sqlx::query("INSERT INTO of_native_field_activity(uid,scene,kind,point,state,wins,started,available,chest) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT(uid,scene,kind,point) DO UPDATE SET state=excluded.state,wins=excluded.wins,started=excluded.started,available=excluded.available,chest=excluded.chest").bind(uid).bind(i64::from(map)).bind(kind).bind(i64::from(key)).bind(st).bind(wins).bind(started).bind(available).bind(chest).execute(&mut *tx).await?;
        if kind == 1 && won {
            crate::story::directory::regions::changed(&mut tx, p, map, 19, key, &mut frames).await?
        }
        let puzzle = pb::RiddleData {
            riddle_id: key,
            is_win: won,
            state: phase,
        };
        let encounter = pb::BattleEncounterData {
            battle_id: key,
            state: st,
            box_id: if st == 1 {
                prize.as_ref().map_or(0, |p| p.box_id)
            } else {
                preview
            },
        };
        let body = if kind == 1 {
            pb::RiddleStateUpdateRsp {
                status: 1,
                riddle_data: Some(puzzle),
                dynamic_treasure_box_base_info: prize,
            }
            .encode_to_vec()
        } else {
            pb::BattleEncounterStateUpdateRsp {
                status: 1,
                encounter: Some(encounter),
                dynamic_treasure_box_base_info: prize,
            }
            .encode_to_vec()
        };
        rec.save(&mut tx, &body).await?;
        tx.commit().await?;
        {
            let mut v = p.field_view.lock().unwrap();
            if kind == 1 {
                v.riddles.entry(map).or_default().insert(
                    key,
                    pb::RiddleData {
                        riddle_id: key,
                        state: st,
                        is_win: st == 1 && wins > 0,
                    },
                );
            } else {
                if won
                    && prize.is_some()
                    && v.markers
                        .get(&(map, key))
                        .is_none_or(|v| v.0 != chest as u32)
                {
                    v.markers
                        .insert((map, key), (chest as u32, ch, now + cfg.ttl, 300000));
                }
                v.encounters.entry(map).or_default().insert(
                    key,
                    (
                        encounter,
                        if started > 0 {
                            started + live + 1
                        } else {
                            available
                        },
                    ),
                );
            }
        }
        for (id, pid, b) in frames {
            if id == 1044 {
                if let Some(team) = s.actor_snapshot(p).and_then(|v| v.team) {
                    let rows = pb::TeamCharExpUpdateNotice::decode(b.as_slice())?;
                    for actor in [team.char1, team.char2, team.char3].into_iter().flatten() {
                        if let Some(v) = rows
                            .char_levels
                            .iter()
                            .find(|v| v.character_id == actor.char_id)
                        {
                            s.update_training(p, actor.char_id, v.level, actor.char_break_lv);
                        }
                    }
                }
            }
            p.send(id, pid, b.into())?;
        }
        p.send(q.msg_id + 1, q.packet_id, body.into())?;
        Ok(true)
    }
}
async fn actor_exp(
    tx: &mut Tx<'_>,
    uid: i64,
    s: &Scene,
    p: &Peer,
    cfg: &Activities,
    frames: &mut Frames,
) -> Result<()> {
    let Some(team) = s.actor_snapshot(p).and_then(|a| a.team) else {
        return Ok(());
    };
    let fresh: bool =
        sqlx::query_scalar("SELECT main_snapshot IS NULL FROM of_native_players WHERE uid=$1")
            .bind(uid)
            .fetch_one(&mut **tx)
            .await?;
    let mut actors = crate::economy::gear::roster(tx, uid, fresh).await?;
    let mut levels = vec![];
    for id in [team.char1, team.char2, team.char3]
        .into_iter()
        .flatten()
        .map(|c| c.char_id)
    {
        let Some(mut a) = actors.remove(&id) else {
            continue;
        };
        let Some(curve) = cfg.actors.get(&id).and_then(|g| cfg.growth.get(g)) else {
            continue;
        };
        a.exp += 137;
        while a.level < a.max_level {
            let Some(&need) = curve.get(&a.level).filter(|n| **n > 0 && a.exp >= **n) else {
                break;
            };
            a.exp -= need;
            a.level += 1;
        }
        if a.level >= a.max_level {
            a.exp = 0;
        }
        sqlx::query("INSERT INTO of_native_econ_characters VALUES($1,$2,$3) ON CONFLICT(uid,character_id) DO UPDATE SET payload=excluded.payload").bind(uid).bind(i64::from(id)).bind(a.encode_to_vec()).execute(&mut **tx).await?;
        levels.push(pb::CharacterLevelInfo {
            character_id: id,
            level: a.level,
            exp: a.exp,
        });
    }
    if !levels.is_empty() {
        frames.push((
            1044,
            0,
            pb::TeamCharExpUpdateNotice {
                status: 1,
                char_levels: levels,
            }
            .encode_to_vec(),
        ));
    }
    Ok(())
}
