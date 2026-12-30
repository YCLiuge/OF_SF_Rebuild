use crate::{network::Peer, proto as pb, scene::Scene, wire::Packet};
use anyhow::{Context, Result};
use prost::Message;
use sqlx::{PgPool, Postgres, Transaction};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
};
pub(crate) mod bag;
pub(crate) use bag::receive;
pub(crate) mod abyss;
mod catalog;
mod boss;
mod sweep;
mod chests;
pub(crate) mod import;
pub(crate) mod loot;
pub(crate) mod life;
pub(crate) mod challenge;
pub(crate) mod field;
pub(crate) mod part_time;
pub use catalog::Catalog;
type Tx<'a> = Transaction<'a, Postgres>;
type Frames = Vec<(u32, u32, Vec<u8>)>;
pub(crate) fn response(p: &Peer, id: u32, pid: u32, msg: impl Message) -> Result<()> {
    Ok(p.send(id, pid, msg.encode_to_vec().into())?)
}
fn fail(p: &Peer, q: &Packet, status: i32) -> Result<()> {
    response(
        p,
        q.msg_id + 1,
        q.packet_id,
        pb::GomokuOnlinePlayerReadyRsp { status },
    )
}
fn valid_squad(team: pb::Team, label: &str) -> bool {
    let ids = [team.char1, team.char2, team.char3];
    team.char1 != 0 && ids.iter().enumerate().all(|(i, &id)| {
        id == 0 || (!ids[..i].contains(&id) && crate::profile::roster::available(id, label))
    })
}

#[test]
fn explorer_dungeon_and_saved_abyss_squads_must_fit_this_session() {
    use crate::profile::roster::EXPLORER;
    for [char1, char2, char3] in [
        [EXPLORER, 101001, 0],
        [101001, EXPLORER, 0],
        [101001, 0, EXPLORER],
    ] {
        let team = pb::Team { char1, char2, char3 };
        assert!(!valid_squad(team, ""));
        assert!(!valid_squad(team, "5099-03-01-06-20-12"));
        assert!(valid_squad(team, "5099-03-01-06-20-13"));
    }
    let repeated = pb::Team { char1: EXPLORER, char2: EXPLORER, char3: 0 };
    assert!(!valid_squad(repeated, "5099-03-01-06-20-13"));
    assert!(!valid_squad(pb::Team::default(), "5099-03-01-06-20-13"));
}
async fn data(tx: &mut Tx<'_>, uid: i64, did: u32) -> Result<pb::DungeonData> {
    let raw: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT data FROM of_native_dungeons WHERE uid=$1 AND did=$2")
            .bind(uid)
            .bind(i64::from(did))
            .fetch_optional(&mut **tx)
            .await?;
    Ok(raw
        .as_deref()
        .map(pb::DungeonData::decode)
        .transpose()?
        .unwrap_or(pb::DungeonData {
            dungeon_id: did,
            ..Default::default()
        }))
}
async fn save(tx: &mut Tx<'_>, uid: i64, d: &pb::DungeonData) -> Result<()> {
    sqlx::query("INSERT INTO of_native_dungeons VALUES($1,$2,$3) ON CONFLICT(uid,did) DO UPDATE SET data=excluded.data").bind(uid).bind(i64::from(d.dungeon_id)).bind(d.encode_to_vec()).execute(&mut **tx).await?;
    Ok(())
}
async fn fact(
    tx: &mut Tx<'_>,
    uid: i64,
    did: u32,
    kind: &str,
    point: u32,
    template: u32,
) -> Result<bool> {
    Ok(sqlx::query(
        "INSERT INTO of_native_dungeon_facts VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
    )
    .bind(uid)
    .bind(i64::from(did))
    .bind(kind)
    .bind(i64::from(point))
    .bind(i64::from(template))
    .execute(&mut **tx)
    .await?
    .rows_affected()
        == 1)
}
async fn facts(tx: &mut Tx<'_>, uid: i64, did: u32) -> Result<Vec<(String, i64, i64)>> {
    Ok(sqlx::query_as(
        "SELECT kind,point,template FROM of_native_dungeon_facts WHERE uid=$1 AND did=$2",
    )
    .bind(uid)
    .bind(i64::from(did))
    .fetch_all(&mut **tx)
    .await?)
}
async fn completion_events(tx:&mut Tx<'_>,p:&Peer,did:u32,mission:u32,frames:&mut Frames)->Result<()> {
    let uid=i64::from(p.player.uid);
    frames.extend(crate::economy::regular_record(tx,uid,6,1,Some(did),crate::economy::steam(&p.resource_version,&p.client_version)).await?);
    crate::story::directory::fact(tx,p,6,Some(did),frames).await?;
    if mission==5{crate::economy::pass_record(tx,uid,116,1).await?;}
    for (event, params) in [
        (6, vec![i64::from(did)]),
        (7, vec![i64::from(did)]),
        (32, vec![i64::from(did)]),
        (if mission==12{117}else{116}, vec![]),
    ] {
        if matches!(event,116|117) && !matches!(mission,5|12){continue}
        for (id, b) in crate::progress::increment_with_params(
            tx,
            uid,
            event,
            &params,
            crate::progress::Audience::Book,
        )
        .await?
        {
            frames.push((id, 0, b))
        }
    }
    Ok(())
}
fn stamp() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
async fn track(
    tx: &mut Tx<'_>,
    uid: i64,
    d: &mut pb::DungeonData,
    stage: &catalog::Stage,
    write: bool,
) -> Result<(Vec<pb::Achieve>, Frames)> {
    let rows = facts(tx, uid, d.dungeon_id).await?;
    let ids: Vec<_> = stage.goals.iter().map(|g| i64::from(g.id)).collect();
    let saved:HashMap<i64,i64>=sqlx::query_as("SELECT achievement,count FROM of_native_econ_achievements WHERE uid=$1 AND achievement=ANY($2)").bind(uid).bind(&ids).fetch_all(&mut **tx).await?.into_iter().collect();
    let mut views = vec![];
    let mut changed = vec![];
    let mut complete = !stage.goals.is_empty();
    for g in &stage.goals {
        let n = if g.params.first() != Some(&d.dungeon_id) {
            0
        } else {
            match g.event {
                34 => d.coins.len(),
                42 => rows
                    .iter()
                    .filter(|(k, _, t)| k == "monster" && g.params.get(1) == Some(&(*t as u32)))
                    .count(),
                41 => rows
                    .iter()
                    .filter(|(k, _, _)| k == "boss" && g.params.get(1) == Some(&3))
                    .count(),
                167 => rows
                    .iter()
                    .filter(|(k, idx, _)| {
                        k == "box"
                            && stage
                                .boxes
                                .get(&(*idx as u32))
                                .is_some_and(|b| Some(&b.2) == g.params.get(1))
                    })
                    .count(),
                _ => 0,
            }
        } as i64;
        let prior = saved.get(&i64::from(g.id)).copied().unwrap_or(0);
        let count = n.max(prior).min(i64::from(g.target));
        complete &= count >= i64::from(g.target);
        if count > 0 {
            let a = pb::Achieve {
                achieve_id: g.id,
                count: count as u64,
            };
            views.push(a);
            if write && count > prior {
                changed.push(a);
                sqlx::query("INSERT INTO of_native_econ_achievements VALUES($1,$2,$3) ON CONFLICT(uid,achievement) DO UPDATE SET count=GREATEST(of_native_econ_achievements.count,excluded.count)").bind(uid).bind(i64::from(g.id)).bind(count).execute(&mut **tx).await?;
            }
        }
    }
    d.all_task_finished = complete;
    let frames = if changed.is_empty() {
        vec![]
    } else {
        vec![(
            1720,
            0,
            pb::AchieveNotice {
                status: 1,
                achieves: changed,
            }
            .encode_to_vec(),
        )]
    };
    Ok((views, frames))
}
fn publish(p: &Peer, frames: Frames) -> Result<()> {
    for (id, packet, b) in frames {
        p.send(id, packet, b.into())?
    }
    Ok(())
}
impl Catalog {
    pub async fn handle(&self, db: &PgPool, s: &Scene, p: &Peer, q: &Packet) -> Result<bool> {
        if matches!(q.msg_id,1861|1863|1865){return manual::handle(self,db,s,p,q).await;}
        if matches!(q.msg_id,1301|1321|2535){return self.challenge(db,s,p,q).await;}
        if matches!(q.msg_id,1323|1327|1329|1951){return self.activity(db,s,p,q).await}
        if matches!(q.msg_id,1745|1747)&&s.dungeon(p).is_none(){return self.field_box(db,s,p,q).await}
        if q.msg_id==1325{return self.flag(db,s,p,q).await}
        if matches!(q.msg_id,1353|1355|1531|2303){return self.sweep(db,s,p,q).await}
        if matches!(q.msg_id,2701|2703|2705|2707|2709|2711|2713|2715|2717){return self.boss(db,s,p,q).await}
        if matches!(q.msg_id,2111|2113|2115|2117|2119|2661|1347){return self.abyss_command(db,s,p,q).await}
        if matches!(q.msg_id,1953|2213){return self.life(db,s,p,q).await}
        let active = s.dungeon(p);
        let uid = i64::from(p.player.uid);
        let mut tx = db.begin().await?;
        let (level,world,session):(i32,Option<i32>,i64)=sqlx::query_as("SELECT level,world_selected,coalesce(economic_session,epoch) FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE").bind(uid).bind(p.player.epoch).fetch_one(&mut *tx).await?;
        let receipt =
            (q.msg_id == 1345).then(|| crate::economy::payments::Receipt::new(uid, session, q));
        if let Some(receipt) = &receipt {
            if let Some(body) = receipt.prior(&mut tx).await? {
                p.send(1346, q.packet_id, body.into())?;
                return Ok(true);
            }
        }
        if matches!(q.msg_id, 1407 | 1409 | 1411 | 1413) {
            return bag::command(tx, uid, p, q, s).await;
        }
        let Some(key) = s.location(p) else {
            fail(p, q, 3)?;
            return Ok(true);
        };
        if matches!(q.msg_id, 1335 | 1331) {
            let selected = if q.msg_id == 1335 {
                pb::DungeonEnterReq::decode(q.body.clone())?
            } else {
                let t = pb::DungeonRepeatEnterReq::decode(q.body.clone())?;
                let Some(did) = active else {
                    fail(p, q, 305)?;
                    return Ok(true);
                };
                pb::DungeonEnterReq {
                    char1: t.char1,
                    char2: t.char2,
                    char3: t.char3,
                    dungeon_id: did,
                    ..Default::default()
                }
            };
            let did = selected.dungeon_id;
            let Some(stage) = self.stages.get(&did) else {
                fail(p, q, 12)?;
                return Ok(true);
            };
            if active.is_some_and(|i| i != did) {
                fail(p, q, 3)?;
                return Ok(true);
            }
            let requested = pb::Team { char1: selected.char1, char2: selected.char2, char3: selected.char3 };
            let seasonal=self.abyss.enterable(did);
            if (stage.mission==8 && seasonal.is_none())
                || stage.level > level as u32
                || (stage.mission == 13 && !self.boss_config.permits_entry(&mut tx, uid, did, requested).await?)
                || (stage.mission != 13 && seasonal!=Some(true) && stage.prior != 0 && data(&mut tx, uid, stage.prior).await?.finish_times == 0)
            {
                fail(p, q, 302)?;
                return Ok(true);
            }
            if !valid_squad(requested, &p.resource_version) {
                fail(p, q, 3)?;
                return Ok(true);
            }
            let mut d = data(&mut tx, uid, did).await?;
            let repeat = active.is_some() && q.msg_id != 1331;
            if !repeat {
                d.enter_times = d.enter_times.saturating_add(1);
                d.last_enter_time = stamp();
                (d.char1, d.char2, d.char3) = (selected.char1, selected.char2, selected.char3);
                d.pos = Some(selected.pos.unwrap_or_default());
                d.rot = Some(selected.rot.unwrap_or_default());
            }
            // The saved second abyss squad can differ from the packet. Load
            // both sets of owned actors in one query before committing entry.
            let chosen = abyss::used_team(&mut tx, uid, &d).await?;
            if !valid_squad(chosen, &p.resource_version) {
                fail(p, q, 3)?;
                return Ok(true);
            }
            let mut ids = Vec::with_capacity(6);
            for id in [requested.char1, requested.char2, requested.char3, chosen.char1, chosen.char2, chosen.char3] {
                if id != 0 && !ids.contains(&id) {
                    ids.push(id);
                }
            }
            let raw: Option<Vec<u8>> =
                sqlx::query_scalar("SELECT main_snapshot FROM of_native_players WHERE uid=$1")
                    .bind(uid)
                    .fetch_one(&mut *tx)
                    .await?;
            let mut main = pb::PlayerMainDataRsp::decode(
                raw.as_deref()
                    .unwrap_or(include_bytes!("../content/starter-main.pb")),
            )?;
            let updates:Vec<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_econ_characters WHERE uid=$1 AND character_id=ANY($2)").bind(uid).bind(ids.iter().copied().map(i64::from).collect::<Vec<_>>()).fetch_all(&mut *tx).await?;
            for b in updates {
                let a = pb::Character::decode(b.as_slice())?;
                main.characters.retain(|c| c.character_id != a.character_id);
                main.characters.push(a)
            }
            if ids
                .iter()
                .any(|id| !main.characters.iter().any(|c| c.character_id == *id))
            {
                fail(p, q, 3)?;
                return Ok(true);
            }
            if !repeat {
                save(&mut tx, uid, &d).await?;
            }
            main.team = Some(chosen);
            let gear = crate::economy::gear::team_inventory(&mut tx, uid, &main).await?;
            let mut team = Scene::appearance(&main, &gear).team.unwrap_or_default();
            life::enter(&mut tx,uid,did,d.enter_times,&mut team).await?;
            stage.place_team(&mut team);
            if repeat {
                if let (Some(lead), Some(old)) = (team.char1.as_mut(), s.dungeon_lead(p)) {
                    lead.pos = old.pos;
                    lead.rot = old.rot
                }
            }
            let rows = facts(&mut tx, uid, did).await?;
            let opened: HashSet<_> = if stage.mission==7{self.material_visit(&mut tx,uid,&d,!repeat).await?}else{rows
                .iter()
                .filter(|(k, _, _)| k == "box")
                .map(|(_, p, _)| *p as u32)
                .collect()};
            let boxes = stage
                .boxes
                .iter()
                .map(|(&index, &(box_id, kind, _))| pb::TreasureBoxData {
                    index,
                    box_id,
                    r#type: kind,
                    state: i32::from(opened.contains(&index)),
                    ..Default::default()
                })
                .collect();
            tx.commit().await?;
            s.update_dungeon(p, d.clone());
            response(
                p,
                q.msg_id + 1,
                q.packet_id,
                pb::DungeonEnterRsp {
                    status: 1,
                    team: Some(team.clone()),
                    dungeon_data: Some(d),
                    treasure_boxes: boxes,
                    ..Default::default()
                },
            )?;
            s.start_instance(p, did, team)?;
            return Ok(true);
        }
        if q.msg_id == 1337 {
            pb::DungeonExitReq::decode(q.body.clone())?;
            let updated = if let Some(did) = active {
                let mut d = data(&mut tx, uid, did).await?;
                d.exit_times = d.exit_times.saturating_add(1);
                save(&mut tx, uid, &d).await?;
                Some(d)
            } else {
                None
            };
            tx.commit().await?;
            if let Some(d) = updated {
                s.update_dungeon(p, d);
            }
            response(
                p,
                1338,
                q.packet_id,
                pb::DungeonExitRsp {
                    status: 1,
                    scene_id: key.0,
                    ..Default::default()
                },
            )?;
            s.end_instance(p)?;
            if key.0 == 9999 {
                bag::on_plaza(db, p).await?;
            }
            return Ok(true);
        }
        let did = match q.msg_id {
            1333 => pb::DungeonViewReq::decode(q.body.clone())?.dungeon_id,
            1343 => pb::DungeonTaskFinishRewardReq::decode(q.body.clone())?.dungeon_id,
            1345 => pb::DungeonStarRewardReq::decode(q.body.clone())?.dungeon_id,
            _ => {
                if let Some(did) = active {
                    did
                } else {
                    fail(p, q, 305)?;
                    return Ok(true);
                }
            }
        };
        let Some(stage) = self.stages.get(&did) else {
            fail(p, q, 12)?;
            return Ok(true);
        };
        let mut d = data(&mut tx, uid, did).await?;
        let receipt=if matches!(q.msg_id,1745|1747){
            let replay=crate::economy::payments::Receipt::scoped(uid,session,q,&[key.0,key.1,did,d.enter_times]);
            if let Some(raw)=replay.prior(&mut tx).await?{p.send(q.msg_id+1,q.packet_id,raw.into())?;return Ok(true)}
            Some(replay)
        }else{receipt};
        let mut frames = vec![];
        let body = match q.msg_id {
            1745 | 1747 => match chests::handle(
                self,
                &mut tx,
                uid,
                &mut d,
                stage,
                q,
                level as u32,
                world.unwrap_or(0) as u32,
            )
            .await?
            {
                Ok((body, f)) => {
                    frames.extend(f);
                    body
                }
                Err(code) => {
                    fail(p, q, code)?;
                    return Ok(true);
                }
            },
            1333 => {
                let (views, _) = track(&mut tx, uid, &mut d, stage, false).await?;
                return Ok({
                    response(
                        p,
                        1334,
                        q.packet_id,
                        pb::DungeonViewRsp {
                            status: 1,
                            dungeon_data: Some(d),
                            task_data_lst: views,
                        },
                    )?;
                    true
                });
            }
            1339 => {
                pb::DungeonFinishReq::decode(q.body.clone())?;
                if fact(&mut tx, uid, did, "finish", d.enter_times, 0).await? {
                    d.finish_times = d.finish_times.saturating_add(1);

                    d.last_finish_time = stamp();
                    self.scored(&mut tx,uid,&d,&mut frames).await?;
                    let (_, f) = track(&mut tx, uid, &mut d, stage, true).await?;
                    frames.extend(f);
                    completion_events(&mut tx,p,did,stage.mission,&mut frames).await?;
                }
                pb::DungeonFinishRsp {
                    status: 1,
                    scene_id: key.0,
                    dungeon_data: Some(d.clone()),
                    ..Default::default()
                }
                .encode_to_vec()
            }
            1851 => {
                let r = pb::MonsterDeadReq::decode(q.body.clone())?;
                let (idx, unit) = (r.monster_index, r.monster_id);
                let configured = stage.monsters.get(&idx);
                let matched = configured.is_some_and(|units| units.contains(&unit));
                if matched && fact(&mut tx, uid, did, "monster", idx, unit).await? {
                    frames.extend(
                        crate::economy::prayer::record(&mut tx, uid, 86, &[], 1)
                            .await?
                            .into_iter()
                            .map(|(id, b)| (id, 0, b)),
                    );
                }
                if matched{
                    let fresh=sqlx::query("INSERT INTO of_native_dungeon_visit_kills VALUES($1,$2,$3,$4,$5) ON CONFLICT(uid,did,point,unit) DO UPDATE SET visit=excluded.visit WHERE of_native_dungeon_visit_kills.visit<>excluded.visit").bind(uid).bind(i64::from(did)).bind(i64::from(idx)).bind(i64::from(unit)).bind(i64::from(d.enter_times)).execute(&mut *tx).await?.rows_affected()==1;
                    if fresh{frames.extend(part_time::record(&mut tx,uid,86,1).await?);}
                }
                if self.bosses.contains(&unit) && (matched || configured.is_none()) {
                    fact(&mut tx, uid, did, "boss", idx, unit).await?;
                }
                if (matched || configured.is_none()) && !d.monsters.contains(&idx) {
                    d.monsters.push(idx)
                }
                let (_, f) = track(&mut tx, uid, &mut d, stage, true).await?;
                frames.extend(f);
                pb::MonsterDeadRsp {
                    status: 1,
                    monster_index: idx,
                    ..Default::default()
                }
                .encode_to_vec()
            }
            1341 => {
                let idx = pb::CollectCoinReq::decode(q.body.clone())?.coin_index;
                let Some(check) = stage.coins.get(&idx) else {
                    fail(p, q, 3)?;
                    return Ok(true);
                };
                let mut rewards = vec![];
                if !d.coins.contains(&idx) {
                    if let Some((x, z, radius)) = check {
                        let pos = s.dungeon_lead(p).and_then(|c| c.pos).unwrap_or_default();
                        if (f64::from(pos.x) / 100. - x).hypot(f64::from(pos.z) / 100. - z)
                            > *radius
                        {
                            fail(p, q, 3)?;
                            return Ok(true);
                        }
                    }
                    let (items, f) =
                        crate::economy::story_grant(&mut tx, uid, &[(106, 1)], false).await?;
                    rewards = items;
                    frames.extend(f);
                    d.coins.push(idx);
                    let (_, f) = track(&mut tx, uid, &mut d, stage, true).await?;
                    frames.extend(f);
                }
                pb::CollectCoinRsp {
                    status: 1,
                    coin_index: idx,
                    rewards,
                }
                .encode_to_vec()
            }
            1343 => {
                if d.task_finish_reward == 1 {
                    fail(p, q, 207)?;
                    return Ok(true);
                }
                track(&mut tx, uid, &mut d, stage, false).await?;
                if !d.all_task_finished {
                    fail(p, q, 308)?;
                    return Ok(true);
                }
                let amounts = self.rewards(stage.reward, world.unwrap_or(0) as u32, level as u32);
                if amounts.is_empty() {
                    fail(p, q, 12)?;
                    return Ok(true);
                }
                let (items, f) = crate::economy::story_grant(&mut tx, uid, &amounts, false).await?;
                frames.extend(f);
                d.task_finish_reward = 1;
                pb::DungeonTaskFinishRewardRsp {
                    status: 1,
                    rewards: items,
                }
                .encode_to_vec()
            }
            1345 => {
                if d.star_reward == 1 {
                    fail(p, q, 207)?;
                    return Ok(true);
                }
                let reward = if stage.star_reward != 0 {
                    stage.star_reward
                } else {
                    crate::management::rules::active().dungeon_star_reward_id
                };
                if stage.star_limit == 0 || reward == 0 {
                    fail(p, q, 30)?;
                    return Ok(true);
                }
                let best: Option<i64> = sqlx::query_scalar(
                    "SELECT elapsed FROM of_native_dungeon_best WHERE uid=$1 AND did=$2",
                )
                .bind(uid)
                .bind(i64::from(did))
                .fetch_optional(&mut *tx)
                .await?;
                if !best.is_some_and(|ms| ms > 0 && ms < i64::from(stage.star_limit) * 1000) {
                    fail(p, q, 308)?;
                    return Ok(true);
                }
                let amounts = self.rewards(reward, world.unwrap_or_default() as u32, level as u32);
                if amounts.is_empty() {
                    fail(p, q, 12)?;
                    return Ok(true);
                }
                let (rewards, f) =
                    crate::economy::story_grant(&mut tx, uid, &amounts, false).await?;
                frames.extend(f);
                d.star_reward = 1;
                pb::DungeonStarRewardRsp { status: 1, rewards }.encode_to_vec()
            }
            _ => return Ok(false),
        };
        save(&mut tx, uid, &d).await?;
        if let Some(receipt) = receipt {
            receipt.save(&mut tx, &body).await?;
        }
        tx.commit().await?;
        s.update_dungeon(p, d);
        publish(p, frames)?;
        p.send(q.msg_id + 1, q.packet_id, body.into())?;
        Ok(true)
    }
}
mod manual;
