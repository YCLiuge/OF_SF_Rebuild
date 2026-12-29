//! The chapter directory and permanent journal share objective definitions with the retail client.
//! Player mutations run under the same PostgreSQL owner lock as inventory and chapter rewards.
mod completion;
mod config;
mod events;
mod map_events;
pub(crate) mod prologue;
pub(crate) mod regions;
mod store;
use super::{native, notice, send, Frames, Tx, STEPS, STORY};
use crate::{economy, network::Peer, proto as pb, scene::Scene, wire::Packet};
use anyhow::{Context, Result};
pub(crate) use completion::complete;
pub(super) use completion::repair_scene_gates;
pub(crate) use config::load;
use config::{cfg, Gate, Map};
pub(crate) use events::entered;
pub(super) use events::learned;
pub(super) use events::restore;
use prost::Message;
use sqlx::PgPool;
pub(crate) use store::{import, restore_existing};
pub(super) use store::{migrate, overlay};

/// Repair the three unlocks earned on servers predating transactional quest settlement.
pub(crate) async fn repair_legacy(db:&PgPool,p:&Peer,detail:Option<&pb::QuestDetail>)->Result<bool>{
    let uid=i64::from(p.player.uid);
    let mut tx=store::lock(db,p).await?;
    let due:Option<bool>=sqlx::query_scalar("UPDATE of_native_players SET story_repair_due=false WHERE uid=$1 AND story_repair_due
        RETURNING NOT imported_quest_receipt AND NOT EXISTS(SELECT FROM of_native_permanent_codes WHERE uid=$1 AND code='OFFULLSAVE')")
        .bind(uid).fetch_optional(&mut *tx).await?;
    let mut goods=vec![];
    if due==Some(true){
        for (step,item) in [(101066,100000040),(101132,100000030),(102141,100000033)]{
            let earned=detail.is_some_and(|d|d.quests.iter().any(|q|q.quest_id==step && q.status==3 && q.complete_count>0 && !q.conditions.is_empty() && q.conditions.iter().all(|c|c.status==3)));
            if !earned || super::badges::owned(&mut tx,uid,item).await?{continue}
            let first=sqlx::query("INSERT INTO of_native_goal_claims VALUES($1,'story_step_reward',$2) ON CONFLICT DO NOTHING")
                .bind(uid).bind(i64::from(step)).execute(&mut *tx).await?.rows_affected()>0;
            if first{goods.push((item,1));}
        }
        if !goods.is_empty(){economy::story_grant(&mut tx,uid,&goods,false).await?;}
    }
    tx.commit().await?;
    Ok(!goods.is_empty())
}
/// An authenticated gameplay action already holding its player's PostgreSQL row.
pub(crate) async fn fact(
    tx: &mut Tx<'_>,
    p: &Peer,
    kind: u32,
    param: Option<u32>,
    frames: &mut Frames,
) -> Result<()> {
    if let Some(hits) = cfg().facts.get(&(kind, param)) {
        events::advance(tx, p, hits, frames).await?;
    }
    Ok(())
}

fn template(id: u32) -> Option<pb::Quest> {
    let def = cfg().steps.get(&id)?;
    if !def.has_conditions_table {
        return None;
    }
    let conditions: Vec<_> = def
        .phases
        .iter()
        .flatten()
        .map(|&condition_id| pb::Condition {
            condition_id,
            status: 1,
            progress: 0,
        })
        .collect();
    Some(pb::Quest {
        quest_id: id,
        status: 1,
        bonus_times: 1,
        conditions,
        ..Default::default()
    })
}
fn fresh(id: u32) -> Option<pb::Quest> {
    template(id).filter(|q| !q.conditions.is_empty())
}
async fn allowed(tx: &mut Tx<'_>, uid: i64, gate: &Gate) -> Result<bool> {
    let allowed:bool=sqlx::query_scalar("SELECT level>=$2 AND ($3::text IS NULL OR transaction_timestamp() AT TIME ZONE 'Asia/Shanghai'>=$3::text::timestamp) FROM of_native_players WHERE uid=$1")
        .bind(uid).bind(gate.lv_unlock as i32).bind(gate.time_unlock.as_deref())
        .fetch_one(&mut **tx).await?;
    if let Some((scene, percent)) = gate.map_completion_unlock {
        let total = cfg().scene_points.get(&scene).copied().unwrap_or(0);
        let points: Option<i64> = sqlx::query_scalar(
            "SELECT points FROM of_native_map_progress WHERE uid=$1 AND scene=$2",
        )
        .bind(uid)
        .bind(i64::from(scene))
        .fetch_optional(&mut **tx)
        .await?;
        let done = points.unwrap_or(0).max(0) as u64;
        return Ok(allowed
            && total > 0
            && ((10000 * done.min(total)) as f64 / total as f64).round_ties_even()
                >= f64::from(percent) * 100.);
    }
    Ok(allowed)
}
async fn reward_levels(tx: &mut Tx<'_>, uid: i64) -> Result<(u32, u32)> {
    let (level,world,raw):(i32,Option<i32>,Option<Vec<u8>>)=sqlx::query_as("SELECT level,world_selected,CASE WHEN world_selected IS NULL THEN main_snapshot END FROM of_native_players WHERE uid=$1")
        .bind(uid).fetch_one(&mut **tx).await?;
    let world = match world {
        Some(w) => w as u32,
        None => raw
            .as_deref()
            .map(pb::PlayerMainDataRsp::decode)
            .transpose()?
            .map_or(0, |m| m.world_level),
    };
    Ok((world, level as u32))
}
pub(crate) async fn payout(
    tx: &mut Tx<'_>,
    uid: i64,
    pool_id: u32,
    typed: bool,
) -> Result<(Vec<pb::ItemDetail>, Frames)> {
    let (world, level) = reward_levels(tx, uid).await?;
    let amounts = economy::ordered_reward(pool_id, world, level)?;
    if amounts.is_empty() {
        return Ok((vec![], vec![]));
    }
    if typed {
        return economy::code_rewards(tx, uid, &amounts)
            .await?
            .map_err(|c| anyhow::anyhow!("story reward {pool_id} returned {c}"));
    }
    Ok(economy::story_grant(tx, uid, &amounts, false).await?)
}
fn near(actor: u32, scene: &Scene, p: &Peer) -> bool {
    if scene.dungeon(p).is_some() {
        return false;
    }
    let Some((9999, _, raw, _)) = scene.pose(p) else {
        return false;
    };
    let Ok(pos) = pb::Vector3::decode(raw) else {
        return false;
    };
    let (x, y, z) = (
        f64::from(pos.x) / 100.,
        f64::from(pos.y) / 100.,
        f64::from(pos.z) / 100.,
    );
    let circle = |cx: f64, cz: f64, r: f64| (x - cx).hypot(z - cz) <= r;
    match actor {
        10001 => super::reached(1, pos),
        10002 => super::reached(0, pos),
        10003 => circle(-7.381403, 20.946506, 1.700001),
        10004 => circle(1.347965, -20.455846, 1.700001),
        10005 => {
            let (dx, dz) = (x + 25.38093, z + 26.14471);
            (0.74073431 * dx - 0.67179809 * dz).abs() <= 1.991454
                && (0.67179809 * dx + 0.74073431 * dz).abs() <= 2.670020
                && y <= 4.58632
        }
        10006 => circle(-28.01443, -22.91091, 1.700000048) && y <= 4.454220048,
        10007 => circle(-19.938742, 8.824494, 1.700001),
        10008 => circle(1.406232, 40.444673, 1.700001),
        _ => false,
    }
}
async fn accept(
    tx: &mut Tx<'_>,
    scene: &Scene,
    p: &Peer,
    q: pb::AcceptQuestReq,
) -> Result<pb::AcceptQuestRsp> {
    let uid = i64::from(p.player.uid);
    let error = |status| pb::AcceptQuestRsp {
        status,
        quest: None,
    };
    let ok = |quest| pb::AcceptQuestRsp {
        status: 1,
        quest: Some(quest),
    };
    let c = cfg();
    let id = q.quest_id;
    let (group, main) = match q.quest_type {
        1 => {
            let Some(s) = c.stories.get(&id) else {
                return Ok(error(3));
            };
            (s.head, true)
        }
        0 | 9 if c.extra.contains_key(&id) => (id, false),
        0 if id == 910101 => {
            if !economy::dialogue_activity_open(tx).await? {
                return Ok(error(310));
            }
            (id, false)
        }
        0 if c.commissions.contains_key(&id) => {
            let rule = &c.commissions[&id];
            let refs = store::quests(tx, uid, &rule.before_i_d).await?;
            let level: i32 = sqlx::query_scalar("SELECT level FROM of_native_players WHERE uid=$1")
                .bind(uid)
                .fetch_one(&mut **tx)
                .await?;
            if !near(rule.actor, scene, p)
                || level < (rule.limit_level as i32)
                || !rule
                    .before_i_d
                    .iter()
                    .all(|i| refs.get(i).is_some_and(|v| v.status == 3))
            {
                return Ok(error(3));
            }
            (id, false)
        }
        _ => return Ok(error(3)),
    };
    if id == 1000002
        && !store::quests(tx, uid, &STEPS)
            .await?
            .get(&100013)
            .is_some_and(|v| v.status == 3)
    {
        return Ok(error(3));
    }
    let steps = c.groups.get(&group).context("story missing quest group")?;
    let already = store::quests(tx, uid, steps).await?;
    if let Some(current) = steps
        .iter()
        .rev()
        .filter_map(|k| already.get(k))
        .find(|v| v.status != 0)
    {
        if (c.commissions.contains_key(&id) || id == 910101) && current.status != 1 {
            return Ok(error(3));
        }
        return Ok(ok(current.clone()));
    }
    if main && id != 1000002 {
        let s = &c.stories[&id];
        let ch = &c.chapters[&s.chapter];
        if store::chapter(tx, uid, s.chapter)
            .await?
            .rewarded_story_ids
            .contains(&id)
        {
            return Ok(error(207));
        }
        if !allowed(tx, uid, &ch.gate).await? || !allowed(tx, uid, &s.gate).await? {
            return Ok(error(3));
        }
        if ch.pre_chapter_unlock != 0 {
            let prev = store::chapter(tx, uid, ch.pre_chapter_unlock).await?;
            if !c.chapters[&ch.pre_chapter_unlock]
                .story_list
                .iter()
                .all(|v| prev.rewarded_story_ids.contains(v))
            {
                return Ok(error(3));
            }
        }
        if s.pre_story_unlock != 0 {
            let head = c.stories[&s.pre_story_unlock].head;
            if !store::quests(tx, uid, &[head])
                .await?
                .get(&head)
                .is_some_and(|v| v.status != 0)
            {
                return Ok(error(3));
            }
        }
    } else if let Some(extra) = c.extra.get(&id) {
        if !allowed(tx, uid, &extra.gate).await? {
            return Ok(error(3));
        }
        if extra.quest_unlock != 0
            && !store::quests(tx, uid, &[extra.quest_unlock])
                .await?
                .get(&extra.quest_unlock)
                .is_some_and(|v| matches!(v.status, 2 | 3))
        {
            return Ok(error(3));
        }
    }
    let Some(start) = fresh(steps[0]) else {
        return Ok(error(12));
    };
    store::save_quests(tx, uid, std::slice::from_ref(&start)).await?;
    Ok(ok(start))
}
async fn claim(
    tx: &mut Tx<'_>,
    scene: &Scene,
    p: &Peer,
    q: pb::ClaimQuestRewardReq,
    frames: &mut Frames,
) -> Result<pb::ClaimQuestRewardRsp> {
    let uid = i64::from(p.player.uid);
    let c = cfg();
    let id = q.quest_id;
    let mut rsp = pb::ClaimQuestRewardRsp {
        status: 3,
        ..Default::default()
    };
    if q.quest_type == 1 {
        let Some(s) = c.stories.get(&id) else {
            return Ok(rsp);
        };
        let mut ch = store::chapter(tx, uid, s.chapter).await?;
        let group = &c.groups[&s.head];
        let states = store::quests(tx, uid, group).await?;
        if ch.rewarded_story_ids.contains(&id) {
            rsp.status = 207;
            if p.skipped_stories.lock().unwrap().contains(&id) {
                if let Some(q) = states.get(group.last().unwrap()).filter(|q| q.status == 3) {
                    rsp.status = 1;
                    rsp.quest = Some(q.clone());
                }
            }
            return Ok(rsp);
        }
        if !group
            .iter()
            .all(|k| states.get(k).is_some_and(|v| v.status == 3))
        {
            return Ok(rsp);
        }
        let (items, notices) = payout(tx, uid, s.reward, false).await?;
        if items.is_empty() {
            rsp.status = 12;
            return Ok(rsp);
        }
        frames.extend(notices);
        rsp.items = items;
        rsp.quest = states.get(group.last().unwrap()).cloned();
        ch.rewarded_story_ids.push(id);
        store::save_chapters(tx, uid, &[ch]).await?;
    } else {
        let system = if q.quest_type == 9 && c.extra_ends.contains(&id) {
            "extra_story"
        } else if matches!(q.quest_type, 0 | 2) && c.map_events.contains_key(&id) {
            "map_event"
        } else if matches!(q.quest_type, 0 | 8)
            && c.commissions.contains_key(&id)
            && c.steps[&id].limit_num == 1
            && !c.steps[&id].is_immed_reward
            && c.steps[&id].reward != 0
        {
            "commission"
        } else {
            return Ok(rsp);
        };
        rsp.status = 1450;
        let Some(mut quest) = store::quests(tx, uid, &[id]).await?.remove(&id) else {
            return Ok(rsp);
        };
        if system == "extra_story" {
            rsp.quest = Some(quest.clone());
        }
        let paid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_goal_claims WHERE uid=$1 AND system=$2 AND key=$3)").bind(uid).bind(system).bind(i64::from(id)).fetch_one(&mut **tx).await?;
        let mut claimable = quest.status == 2;
        if system == "commission"
            && quest.status == 3
            && quest.complete_count == 1
            && !quest.conditions.is_empty()
            && quest.conditions.iter().all(|v| v.status == 3)
        {
            claimable = !sqlx::query_scalar::<_, bool>(
                "SELECT imported_quest_receipt FROM of_native_players WHERE uid=$1",
            )
            .bind(uid)
            .fetch_one(&mut **tx)
            .await?;
        }
        if paid
            || (quest.status == 3 && !claimable)
            || (matches!(system, "extra_story" | "map_event") && quest.complete_count > 0)
        {
            rsp.status = 207;
            return Ok(rsp);
        }
        if !claimable {
            return Ok(rsp);
        }
        if system == "commission" && !near(c.commissions[&id].actor, scene, p) {
            rsp.status = 3;
            return Ok(rsp);
        }
        let (items, out) = if system == "map_event" {
            match map_events::reward(tx, uid, &quest).await? {
                Ok(batch) => batch,
                Err(status) => {
                    rsp.status = status;
                    return Ok(rsp);
                }
            }
        } else {
            payout(tx, uid, c.steps[&id].reward, system == "commission").await?
        };
        if items.is_empty() {
            rsp.status = 12;
            return Ok(rsp);
        }
        frames.extend(out);
        rsp.items = items;
        quest.complete_count = 1;
        quest.status = 3;
        store::save_quests(tx, uid, std::slice::from_ref(&quest)).await?;
        if system == "map_event" {
            frames.extend(
                economy::regular_record(
                    tx, uid, 136, 1, Some(id),
                    economy::steam(&p.resource_version, &p.client_version),
                )
                .await?,
            );
        }
        rsp.quest = Some(quest);
        sqlx::query("INSERT INTO of_native_goal_claims VALUES($1,$2,$3)")
            .bind(uid)
            .bind(system)
            .bind(i64::from(id))
            .execute(&mut **tx)
            .await?;
    }
    rsp.status = 1;
    Ok(rsp)
}
pub(super) async fn handle(db: &PgPool, scene: &Scene, p: &Peer, req: &Packet) -> Result<bool> {
    if matches!(req.msg_id, 1871 | 1905 | 1907) {
        return regions::handle(db, scene, p, req).await;
    }
    if !matches!(req.msg_id, 1723 | 1725 | 1803 | 1901 | 1903) {
        return Ok(false);
    }
    let mut tx = store::lock(db, p).await?;
    let mut out = Vec::new();
    let mut gathered = false;
    match req.msg_id {
        1723 => {
            let rsp = accept(
                &mut tx,
                scene,
                p,
                pb::AcceptQuestReq::decode(req.body.clone())?,
            )
            .await?;
            out.push(native(1724, req.packet_id, rsp));
        }
        1725 => {
            let rsp = claim(
                &mut tx,
                scene,
                p,
                pb::ClaimQuestRewardReq::decode(req.body.clone())?,
                &mut out,
            )
            .await?;
            out.push(native(1726, req.packet_id, rsp));
        }
        1803 => {
            let q = pb::NpcTalkReq::decode(req.body.clone())?;
            let gathering = q.id == prologue::GATHER;
            let mut after = Vec::new();
            let status = if q.id == 11000311 {
                events::starter(&mut tx, scene, p, q, &mut out, &mut after).await?
            } else {
                events::talk(&mut tx, scene, p, q, &mut out).await?
            };
            gathered = gathering && status == 1;
            out.push(native(
                1804,
                req.packet_id,
                pb::NpcTalkRsp {
                    status,
                    ..Default::default()
                },
            ));
            out.extend(after);
        }
        _ => {
            return events::device(tx, scene, p, req).await;
        }
    }
    tx.commit().await?;
    if gathered {
        p.story_battle.finish(p)?;
    }
    if req.msg_id == 1725 {
        economy::gear::sync_rewarded_inscriptions(scene, p, &out)?;
    }
    send(p, out)?;
    Ok(true)
}
