//! Authored OF 1.1.12 windmill, two plaza conversations and fixed first recruit.
mod field;
pub(crate) mod directory;
pub(crate) mod badges;
use crate::{economy, network::Peer, proto as pb, scene::Scene, wire::Packet};
use prost::Message;
use sqlx::{PgPool, Postgres, Row, Transaction};
use std::io;
use std::sync::OnceLock;

type Tx<'a> = Transaction<'a, Postgres>;
type Frames = Vec<(u32, u32, Vec<u8>)>;
const STORY: u32 = 1000001;
const STEPS: [u32; 3] = [100011, 100012, 100013];
const CONDITIONS: [u32; 3] = [11000111, 11000121, 11000131];
// Reward.world_level_pool -> reward_pool -> reward_item_pool, all deterministic at levels 1..100.
const INITIAL: &[(u32, i64)] = &[
    (100000021, 1),
    (100000000, 1),
    (100000001, 1),
    (100000002, 1),
    (100000003, 1),
    (100000006, 1),
    (100000009, 1),
    (100000010, 1),
    (100000011, 1),
    (101000003, 1),
    (101000001, 1),
    (100000025, 1),
    (4050, 1),
    (100000027, 1),
    (100000035, 1),
    (100000036, 1),
    (100000037, 1),
];
const APPLICATION: &[(u32, i64)] = &[(100000007, 1), (104, 1)]; // reward 650
const CHAPTER: &[(u32, i64)] = &[(1, 300), (102, 50), (101, 300), (190, 5), (104, 1)]; // 2010101
const JOURNAL: i64 = 100000021;
struct State {
    step: i32,
    awarded: bool,
    departed: bool,
    claimed: bool,
    phases: Vec<i32>,
    enrolled: bool,
}
pub async fn migrate(db: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::query("CREATE TABLE IF NOT EXISTS of_native_intro(
        uid bigint PRIMARY KEY REFERENCES of_native_players(uid) ON DELETE CASCADE,
        step int NOT NULL DEFAULT 0 CHECK(step BETWEEN 0 AND 4),awarded boolean NOT NULL DEFAULT false,
        departed boolean NOT NULL DEFAULT false,claimed boolean NOT NULL DEFAULT false,
        phases int[] NOT NULL DEFAULT '{}',device int)").execute(db).await?;
    sqlx::query("ALTER TABLE of_native_intro ADD COLUMN IF NOT EXISTS enrolled boolean NOT NULL DEFAULT true").execute(db).await?;
    sqlx::query("ALTER TABLE of_native_intro ADD COLUMN IF NOT EXISTS saved_steps boolean NOT NULL DEFAULT false").execute(db).await?;
    field::migrate(db).await?;
    directory::migrate(db).await.map_err(|e|sqlx::Error::Protocol(e.to_string()))?;
    Ok(())
}
fn quest(index: usize, step: i32) -> pb::Quest {
    let completed = step > index as i32 + 1;
    let status = if completed { 3 } else { 1 };
    pb::Quest {
        quest_id: STEPS[index],
        conditions: vec![pb::Condition {
            condition_id: CONDITIONS[index],
            progress: u32::from(completed),
            status,
        }],
        status,
        bonus_times: 1,
        complete_count: u32::from(index == 2 && completed),
        ..Default::default()
    }
}
fn native(id: u32, pid: u32, body: impl Message) -> (u32, u32, Vec<u8>) {
    (id, pid, body.encode_to_vec())
}
fn notice(q: Vec<pb::Quest>) -> (u32, u32, Vec<u8>) {
    native(
        1718,
        0,
        pb::QuestNotice {
            status: 1,
            quests: q,
            ..Default::default()
        },
    )
}
fn send(peer: &Peer, frames: Frames) -> io::Result<()> {
    for (id, packet, body) in frames {
        peer.send(id, packet, body.into())?
    }
    Ok(())
}
pub async fn pending_recruit(tx: &mut Tx<'_>, uid: i64) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_intro WHERE uid=$1 AND step=3)")
        .bind(uid)
        .fetch_one(&mut **tx)
        .await
}
pub async fn finish_recruit(tx: &mut Tx<'_>, uid: i64) -> Result<pb::QuestNotice, sqlx::Error> {
    sqlx::query_scalar::<_, i32>(
        "UPDATE of_native_intro SET step=4,saved_steps=false WHERE uid=$1 AND step=3 RETURNING step",
    )
    .bind(uid)
    .fetch_one(&mut **tx)
    .await?;
    Ok(pb::QuestNotice {
        status: 1,
        quests: vec![quest(2, 4)],
        ..Default::default()
    })
}
fn imported(main: &pb::PlayerMainDataRsp) -> (i32, bool) {
    let Some(detail) = main.quest_detail.as_ref() else {
        return (0, false);
    };
    let mut step = 0;
    for (idx, id) in STEPS.iter().enumerate() {
        if let Some(q) = detail.quests.iter().find(|q| {
            q.quest_id == *id
                && q.conditions.len() == 1
                && q.conditions[0].condition_id == CONDITIONS[idx]
        }) {
            if q.status == 3 {
                step = idx as i32 + 2;
            } else if q.status == 1 {
                step = idx as i32 + 1;
                break;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    (
        step,
        detail
            .chapters
            .iter()
            .any(|c| c.chapter_id == 10000 && c.rewarded_story_ids.contains(&STORY)),
    )
}
fn personal_step(detail:&pb::QuestDetail,claimed:bool)->i32{
    if claimed{return 4}
    STEPS.iter().enumerate().filter_map(|(i,id)|{
        let q=detail.quests.iter().find(|q|q.quest_id==*id)?;
        Some(i as i32+if q.status==3{2}else{1})
    }).max().unwrap_or(0)
}
pub(crate) async fn personal_intro(tx:&mut Tx<'_>,uid:i64,detail:&pb::QuestDetail)->Result<(),sqlx::Error>{
    let claimed=detail.chapters.iter().any(|c|c.chapter_id==10000&&c.rewarded_story_ids.contains(&STORY));
    sqlx::query("INSERT INTO of_native_intro(uid,step,claimed,saved_steps) VALUES($1,$2,$3,true) ON CONFLICT(uid) DO UPDATE SET step=excluded.step,claimed=excluded.claimed,saved_steps=true")
       .bind(uid).bind(personal_step(detail,claimed)).bind(claimed).execute(&mut **tx).await?;Ok(())
}
pub async fn import(tx: &mut Tx<'_>, uid: i64, intro: &serde_json::Value) -> anyhow::Result<()> {
    use anyhow::{ensure, Context};
    use base64::{engine::general_purpose::STANDARD, Engine};
    ensure!(intro.is_object(), "missing imported tutorial markers");
    let raw: Vec<u8> =
        sqlx::query_scalar("SELECT main_snapshot FROM of_native_players WHERE uid=$1")
            .bind(uid)
            .fetch_one(&mut **tx)
            .await?;
    let mut main = pb::PlayerMainDataRsp::decode(raw.as_slice())?;
    let detail = main.quest_detail.get_or_insert_with(Default::default);
    directory::import(tx,uid,intro,detail).await?;
    if let Some(quests) = intro["quests"].as_array() {
        detail.quests.retain(|q| !STEPS.contains(&q.quest_id));
        for raw in quests {
            let b = STANDARD.decode(raw.as_str().context("invalid tutorial quest bytes")?)?;
            let q = pb::Quest::decode(b.as_slice())?;
            ensure!(
                STEPS.contains(&q.quest_id)
                    && !detail.quests.iter().any(|r| r.quest_id == q.quest_id),
                "unexpected or duplicate first-story quest"
            );
            detail.quests.push(q);
        }
    }
    if let Some(raw) = intro["chapter"].as_str() {
        let b = STANDARD.decode(raw)?;
        let ch = pb::Chapter::decode(b.as_slice())?;
        ensure!(ch.chapter_id == 10000, "unexpected tutorial chapter");
        detail.chapters.retain(|c| c.chapter_id != 10000);
        detail.chapters.push(ch);
    }
    let (mut step, claimed) = imported(&main);
    let personal=intro["imported_save"].as_bool()==Some(true);
    // Refuse a noncanonical imported chain instead of making a finished
    // quest payable or fabricating missing NPC conversations.
    let detail = main.quest_detail.as_ref().unwrap();
    for (idx, id) in STEPS.iter().enumerate() {
        let q = detail.quests.iter().find(|q| q.quest_id == *id);
        if personal { continue; }
        if idx < step.min(3) as usize {
            let q = q.context("missing prior tutorial quest")?;
            ensure!(
                q.status == quest(idx, step).status
                    && q.conditions.len() == 1
                    && q.conditions[0].condition_id == CONDITIONS[idx],
                "conflicting tutorial quest"
            );
        } else {
            ensure!(q.is_none(), "out-of-order imported tutorial quest")
        }
    }
    ensure!(
        personal || !claimed || step == 4,
        "rewarded incomplete tutorial chapter"
    );
    if personal {
        step = personal_step(detail,claimed);
        for q in detail.quests.iter().filter(|q|STEPS.contains(&q.quest_id)){
            sqlx::query("INSERT INTO of_native_journal_quests VALUES($1,$2,$3) ON CONFLICT(uid,quest) DO UPDATE SET payload=excluded.payload")
                .bind(uid).bind(i64::from(q.quest_id)).bind(q.encode_to_vec()).execute(&mut **tx).await?;
        }
    }
    let enrollment = &intro["enrollment"];
    ensure!(
        enrollment.is_null() || matches!(enrollment.as_str(), Some("active" | "departed")),
        "unexpected tutorial enrollment"
    );
    let awarded = intro["awarded"]
        .as_bool()
        .context("missing tutorial award marker")?;
    let mut phases: Vec<i32> = serde_json::from_value(intro["phases"].clone())?;
    phases.sort_unstable();
    phases.dedup();
    let device: Option<i32> = serde_json::from_value(intro["device"].clone())?;
    ensure!(
        device.is_none_or(|v| v == 0 || v == 1),
        "invalid tutorial device"
    );
    let overlay = STANDARD.decode(
        intro["overlay"]
            .as_str()
            .context("missing intro field overlay")?,
    )?;
    let data = pb::SceneData::decode(overlay.as_slice())?;
    ensure!(
        data.treasure_boxes
            .iter()
            .all(|b| b.index <= 1 && b.box_id == 30001 + b.index)
            && data.collections.iter().all(|g| g.r#type == 8
                && g.item_map
                    .iter()
                    .all(|(id, item)| matches!(id, 10800001 | 10800002) && item.item_id == *id)),
        "invalid SceneGuide overlay"
    );
    sqlx::query("INSERT INTO of_native_intro(uid,step,awarded,departed,claimed,phases,device,enrolled,overlay,saved_steps) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
        .bind(uid).bind(step).bind(awarded).bind(enrollment=="departed").bind(claimed).bind(phases).bind(device).bind(!enrollment.is_null()).bind(overlay).bind(personal)
        .execute(&mut **tx).await?;
    let boxes: Vec<(u32, i32, bool, bool)> = serde_json::from_value(intro["intro_boxes"].clone())?;
    for (idx, id, opened, settled) in boxes {
        ensure!(
            idx > 0 && matches!(id, 3001 | 3002) && (!settled || opened),
            "invalid SceneGuide box"
        );
        sqlx::query("INSERT INTO of_native_intro_boxes(uid,idx,template,opened,claimed) VALUES($1,$2,$3,$4,$5)")
            .bind(uid).bind(i64::from(idx)).bind(id).bind(opened).bind(settled).execute(&mut **tx).await?;
    }
    Ok(())
}
async fn lock<'d>(db: &'d PgPool, p: &Peer) -> anyhow::Result<(Tx<'d>, State)> {
    let uid = i64::from(p.player.uid);
    let mut tx = db.begin().await?;
    sqlx::query_scalar::<_, i32>(
        "SELECT 1 FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE",
    )
    .bind(uid)
    .bind(p.player.epoch)
    .fetch_one(&mut *tx)
    .await?;
    let inserted =
        sqlx::query("INSERT INTO of_native_intro(uid) VALUES($1) ON CONFLICT DO NOTHING")
            .bind(uid)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    if inserted != 0 {
        let saved: Option<Vec<u8>> =
            sqlx::query_scalar("SELECT main_snapshot FROM of_native_players WHERE uid=$1")
                .bind(uid)
                .fetch_one(&mut *tx)
                .await?;
        if let Some(raw) = saved {
            let (step, claimed) = imported(&pb::PlayerMainDataRsp::decode(raw.as_slice())?);
            sqlx::query("UPDATE of_native_intro SET step=$2,claimed=$3 WHERE uid=$1")
                .bind(uid)
                .bind(step)
                .bind(claimed)
                .execute(&mut *tx)
                .await?;
        }
    }
    let r = sqlx::query(
        "SELECT step,awarded,departed,claimed,phases,enrolled FROM of_native_intro WHERE uid=$1 FOR UPDATE",
    )
    .bind(uid)
    .fetch_one(&mut *tx)
    .await?;
    Ok((
        tx,
        State {
            step: r.get(0),
            awarded: r.get(1),
            departed: r.get(2),
            claimed: r.get(3),
            phases: r.get(4),
            enrolled: r.get(5),
        },
    ))
}
async fn grant_start(
    tx: &mut Tx<'_>,
    uid: i64,
    s: &mut State,
    frames: &mut Frames,
) -> anyhow::Result<Vec<pb::ItemDetail>> {
    let mut gained = Vec::new();
    if !s.awarded {
        let raw:Option<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND NOT instance AND item_key=$2")
            .bind(uid).bind(JOURNAL).fetch_optional(&mut **tx).await?;
        let has_journal = if let Some(r) = raw {
            matches!(pb::ItemDetail::decode(r.as_slice())?.main_item.and_then(|i|i.item),Some(pb::item_info::Item::BaseItem(b)) if b.num>0)
        } else {
            false
        };
        if !has_journal {
            let (d, mut pack) = economy::story_grant(tx, uid, INITIAL, true).await?;
            gained = d;
            frames.append(&mut pack);
        }
        s.awarded = true;
        sqlx::query("UPDATE of_native_intro SET awarded=true WHERE uid=$1")
            .bind(uid)
            .execute(&mut **tx)
            .await?;
    }
    if s.step == 0 {
        s.step = 1;
        sqlx::query("UPDATE of_native_intro SET step=1 WHERE uid=$1")
            .bind(uid)
            .execute(&mut **tx)
            .await?;
        frames.push(notice(vec![quest(0, 1)]));
    }
    Ok(gained)
}
pub async fn profile(
    db: &PgPool,
    p: &Peer,
    main: &mut pb::PlayerMainDataRsp,
    full_save: bool,
) -> anyhow::Result<()> {
    let uid=i64::from(p.player.uid);
    // The normal tutorial synthesizes 100011 from its cursor. On a full save
    // keep the authoritative completed plaza gate, including complete_count.
    let row =
        sqlx::query_as::<_, (Option<i32>, Option<bool>,bool,Vec<Vec<u8>>,Vec<Vec<u8>>)>("SELECT t.step,t.claimed,coalesce(t.saved_steps,false),
          ARRAY(SELECT payload FROM of_native_journal_quests WHERE uid=$1 AND (t.saved_steps IS DISTINCT FROM false OR quest NOT BETWEEN 100011 AND 100013 OR ($2 AND quest=100011)) ORDER BY quest),
          ARRAY(SELECT payload FROM of_native_journal_chapters WHERE uid=$1 ORDER BY chapter)
          FROM (VALUES(1)) single(dummy) LEFT JOIN of_native_intro t ON t.uid=$1")
            .bind(uid)
            .bind(full_save)
            .fetch_optional(db)
            .await?;
    if let Some((step, claimed,saved_steps,qs,cs)) = row {
        let detail = main.quest_detail.get_or_insert_with(Default::default);
        if let Some(step) = step {
            detail.quests.retain(|q| !STEPS.contains(&q.quest_id));
            for i in 0..if saved_steps{0}else{step.min(3) as usize} {
                detail.quests.push(quest(i, step));
            }
        }
        directory::overlay(detail,qs,cs)?;
        if full_save {
            directory::repair_scene_gates(db, p, detail).await?;
        }
        directory::restore(db,p,detail).await?;
        if claimed==Some(true) {
            let ch = if let Some(index) = detail.chapters.iter().position(|c| c.chapter_id == 10000)
            {
                &mut detail.chapters[index]
            } else {
                detail.chapters.push(pb::Chapter {
                    chapter_id: 10000,
                    ..Default::default()
                });
                detail.chapters.last_mut().unwrap()
            };
            if !ch.rewarded_story_ids.contains(&STORY) {
                ch.rewarded_story_ids.push(STORY)
            }
        }
    }
    Ok(())
}

fn catalog() -> &'static serde_json::Value {
    static CATALOG: OnceLock<serde_json::Value> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!("story/catalog.json")).expect("authored tutorial data")
    })
}
pub fn tutorial_panels() -> &'static [u32] {
    static IDS: OnceLock<Vec<u32>> = OnceLock::new();
    IDS.get_or_init(|| {
        catalog()["panels"]
            .as_array()
            .unwrap()
            .iter()
            .map(|id| id.as_u64().unwrap() as u32)
            .collect()
    })
}
pub async fn entered_plaza(db: &PgPool, peer: &Peer) -> anyhow::Result<()> {
    let (mut tx, mut s) = lock(db, peer).await?;
    if s.departed || !s.enrolled {
        return Ok(());
    }
    let uid = i64::from(peer.player.uid);
    let mut frames = Vec::new();
    let previous = s.step;
    let items = grant_start(&mut tx, uid, &mut s, &mut frames).await?;
    if previous > 0 {
        frames.push(notice(vec![quest(0, previous)]));
    }
    let fresh: std::collections::HashSet<_> = items
        .iter()
        .filter_map(|i| i.main_item.as_ref().map(|m| m.item_id))
        .collect();
    let panels: Vec<i64> = tutorial_panels()
        .iter()
        .filter(|k| !fresh.contains(k))
        .map(|&k| i64::from(k))
        .collect();
    let rows:Vec<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND NOT instance AND item_key=ANY($2) ORDER BY item_key")
        .bind(uid).bind(panels).fetch_all(&mut *tx).await?;
    if !rows.is_empty() {
        let items = rows
            .iter()
            .map(|r| pb::ItemDetail::decode(r.as_slice()))
            .collect::<Result<Vec<_>, _>>()?;
        frames.push(native(
            1400,
            0,
            pb::PackNotice {
                status: 1,
                items,
                ..Default::default()
            },
        ));
    }
    let raw: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT main_snapshot FROM of_native_players WHERE uid=$1")
            .bind(uid)
            .fetch_one(&mut *tx)
            .await?;
    let mut main = pb::PlayerMainDataRsp::decode(
        raw.as_deref()
            .unwrap_or(include_bytes!("../content/starter-plaza-main.pb")),
    )?;
    crate::profile::configured_menu(&mut main, false);
    frames.push(native(
        1600,
        0,
        pb::PlayerUnlockFunctionNotice {
            status: 1,
            unlock_functions: main
                .unlock_functions
                .into_iter()
                .filter(|k| *k != 100000040 && !(101000000..101000006).contains(k))
                .collect(),
        },
    ));
    sqlx::query("UPDATE of_native_intro SET departed=true WHERE uid=$1")
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    send(peer, frames)?;
    Ok(())
}

enum Action {
    Tutorial(pb::TutorialReq),
    Device(u32, bool),
    Start(u32),
    Accept,
    Talk(pb::NpcTalkReq),
    Claim,
}
impl Action {
    fn parse(packet: &Packet) -> Result<Option<Self>, prost::DecodeError> {
        let b = packet.body.clone();
        Ok(match packet.msg_id {
            1589 => Some(Self::Tutorial(pb::TutorialReq::decode(b)?)),
            1901 | 1903 => {
                let id = pb::AreaUnlockReq::decode(b)?.area_id;
                (id == 101).then_some(Self::Device(id, packet.msg_id == 1903))
            }
            1723 => {
                let q = pb::AcceptQuestReq::decode(b)?;
                (q.quest_id == STORY && q.quest_type == 1).then_some(Self::Accept)
            }
            1803 => {
                let q = pb::NpcTalkReq::decode(b)?;
                CONDITIONS.contains(&q.id).then_some(Self::Talk(q))
            }
            1725 => {
                let q = pb::ClaimQuestRewardReq::decode(b)?;
                (q.quest_id == STORY && q.quest_type == 1).then_some(Self::Claim)
            }
            _ => None,
        })
    }
}
fn reached(index: usize, pos: pb::Vector3) -> bool {
    let (x, z) = (f64::from(pos.x) / 100.0, f64::from(pos.z) / 100.0);
    match index {
        0 => (x - 19.922000885).abs() <= 1.991453409 && (z + 26.661937714).abs() <= 2.670019150,
        1 => (x - 25.699059554).hypot(z + 21.873896962) <= 1.700000048,
        _ => false,
    }
}

async fn tutorial(
    tx: &mut Tx<'_>,
    uid: i64,
    s: &mut State,
    map: u32,
    q: pb::TutorialReq,
    frames: &mut Frames,
) -> anyhow::Result<i32> {
    let phase = q.tutorial_id;
    let star = (100..=126).contains(&phase) || matches!(phase, 144 | 145);
    if !star {
        if !(1..=24).contains(&phase) {
            return Ok(3);
        }
        let label = catalog()["phases"][(phase - 1) as usize].as_str().unwrap();
        if !q.tutorial_name.is_empty() && q.tutorial_name != label {
            return Ok(3);
        }
    }
    if s.phases.contains(&(phase as i32)) {
        return Ok(1);
    }
    if !star {
        let valid = match phase {
            1..=10 => {
                (map == 100 && s.enrolled)
                    || (map == 9999
                        && (phase == 9 || phase == 10)
                        && s.departed
                        && s.phases.iter().any(|v| (1..=9).contains(v)))
            }
            11 | 12 => {
                map == 9999 && s.step >= 1 && (phase != 12 || s.step != 1 || s.phases.contains(&11))
            }
            13 | 14 => s.step >= 1,
            15 | 16 => s.step >= 2,
            _ => s.step >= 3,
        };
        if !valid {
            return Ok(3);
        }
        if phase == 9 {
            grant_start(tx, uid, s, frames).await?;
        }
    }
    sqlx::query("UPDATE of_native_intro SET phases=array_append(phases,$2) WHERE uid=$1")
        .bind(uid)
        .bind(phase as i32)
        .execute(&mut **tx)
        .await?;
    Ok(1)
}
pub async fn handle(db: &PgPool, scene: &Scene, p: &Peer, packet: &Packet) -> anyhow::Result<bool> {
    if matches!(packet.msg_id,1613|1631|1633|1635|1637){return badges::handle(db,p,packet).await;}
    if packet.msg_id==1725 && crate::dungeon::part_time::claim(db,p,packet).await?{return Ok(true);}
    if packet.msg_id==1725 && crate::economy::prayer::claim(db,p,packet).await? {return Ok(true);}
    if field::handle(db, scene, p, packet).await? {
        return Ok(true);
    }
    let action = if packet.msg_id == 1451 {
        // Field chests have already been handled in scene 100. In other
        // scenes a template number by itself is not a completed game event.
        let reward = pb::GamePlayRewardReq::decode(packet.body.clone())?;
        if reward.reward_id != 1003 {
            let status = match reward.reward_id {
                1001 | 1002 => pb::StatusCode::BadReq,
                _ => pb::StatusCode::CfgNotFound,
            };
            send(p, vec![native(1452, packet.packet_id, pb::GamePlayRewardRsp {
                status: status as i32,
                ..Default::default()
            })])?;
            return Ok(true);
        }
        Action::Start(reward.num)
    } else if let Some(action) = Action::parse(packet)? {
        action
    } else {
        return directory::handle(db,scene,p,packet).await;
    };
    let (map, _, position, _) = scene
        .pose(p)
        .ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
    let uid = i64::from(p.player.uid);
    let (mut tx, mut s) = lock(db, p).await?;
    let pid = packet.packet_id;
    let mut frames = Vec::new();
    let mut device = None;
    match action {
        Action::Tutorial(q) => {
            let status = tutorial(&mut tx, uid, &mut s, map, q, &mut frames).await?;
            frames.push(native(1590, pid, pb::TutorialRsp { status }));
        }
        Action::Device(id, open) => {
            let mut area = None;
            if map == 100 {
                let state = i32::from(open);
                device = Some(state);
                sqlx::query("UPDATE of_native_intro SET device=$2 WHERE uid=$1")
                    .bind(uid)
                    .bind(state)
                    .execute(&mut *tx)
                    .await?;
                area = Some(pb::AreaData {
                    area_id: id,
                    level: 1,
                    area_state: state,
                    ..Default::default()
                });
            }
            let status = if area.is_some() { 1 } else { 3 };
            frames.push(native(
                if open { 1904 } else { 1902 },
                pid,
                pb::AreaUnlockRsp { status, area },
            ));
        }
        Action::Start(num) => {
            let mut rsp = pb::GamePlayRewardRsp {
                status: 3,
                ..Default::default()
            };
            if map == 9999 && num == 1 {
                rsp.items = grant_start(&mut tx, uid, &mut s, &mut frames).await?;
                rsp.status = 1;
            }
            frames.push(native(1452, pid, rsp));
        }
        Action::Accept => {
            let mut rsp = pb::AcceptQuestRsp {
                status: 3,
                ..Default::default()
            };
            if map != 100 || s.step > 0 {
                if s.step == 0 {
                    sqlx::query("UPDATE of_native_intro SET step=1 WHERE uid=$1")
                        .bind(uid)
                        .execute(&mut *tx)
                        .await?;
                    s.step = 1;
                }
                rsp.status = 1;
                rsp.quest = Some(quest((s.step.min(3) - 1) as usize, s.step));
            }
            frames.push(native(1724, pid, rsp));
        }
        Action::Talk(q) => {
            let idx = CONDITIONS.iter().position(|id| *id == q.id).unwrap();
            let mut status = 3;
            if q.talk_type == 0 && map == 9999 && idx < 2 {
                if s.step > idx as i32 + 1 {
                    status = 1
                } else if s.step == idx as i32 + 1 && reached(idx, pb::Vector3::decode(position)?) {
                    s.step += 1;
                    if idx == 1 {
                        let (_, mut advanced) =
                            economy::story_grant(&mut tx, uid, APPLICATION, false).await?;
                        frames.append(&mut advanced);
                    }
                    sqlx::query("UPDATE of_native_intro SET step=$2,saved_steps=false WHERE uid=$1")
                        .bind(uid)
                        .bind(s.step)
                        .execute(&mut *tx)
                        .await?;
                    frames.push(notice(vec![quest(idx, s.step), quest(idx + 1, s.step)]));
                    status = 1;
                }
            }
            frames.push(native(
                1804,
                pid,
                pb::NpcTalkRsp {
                    status,
                    ..Default::default()
                },
            ));
        }
        Action::Claim => {
            let mut rsp = pb::ClaimQuestRewardRsp {
                status: 3,
                ..Default::default()
            };
            if s.step == 4 {
                if s.claimed {
                        if p.skipped_stories.lock().unwrap().contains(&STORY){rsp.status=1;rsp.quest=Some(quest(2,4));}else{rsp.status=207;}
                } else {
                    let (items, mut pack) =
                        economy::story_grant(&mut tx, uid, CHAPTER, false).await?;
                    frames.append(&mut pack);
                    sqlx::query("UPDATE of_native_intro SET claimed=true WHERE uid=$1")
                        .bind(uid)
                        .execute(&mut *tx)
                        .await?;
                    rsp.status = 1;
                    rsp.items = items;
                    rsp.quest = Some(quest(2, 4));
                }
            }
            frames.push(native(1726, pid, rsp));
        }
    }
    tx.commit().await?;
    if let Some(state) = device {
        scene.remember_intro_device(p, state)?
    }
    send(p, frames)?;
    Ok(true)
}
