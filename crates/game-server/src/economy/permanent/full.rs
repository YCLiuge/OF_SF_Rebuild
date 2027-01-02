use super::*;
use crate::{network::Peer, wire::Packet};
use anyhow::{Context, Result};
use sqlx::{PgPool, Row};
use tokio::sync::Semaphore;
static HEAVY: Semaphore = Semaphore::const_new(3);

pub(crate) async fn try_full(db: &PgPool, p: &Peer, packet: &Packet) -> Result<Option<Frames>> {
    if packet.msg_id != 2151 {
        return Ok(None);
    }
    let q = pb::UseRedemptionCodeReq::decode(packet.body.clone())?;
    if !q.code.trim().eq_ignore_ascii_case("OFFULLSAVE") {
        return Ok(None);
    }
    // Limit simultaneous bulk redemptions before acquiring a normal gameplay SQL connection.
    let _permit = HEAVY.acquire().await?;
    let uid = i64::from(p.player.uid);
    let pid = packet.packet_id;
    let input = q.encode_to_vec();
    let mut tx = db.begin().await?;
    let session = super::super::operation_session(&mut tx, uid, p.player.epoch).await?;
    let custom: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_codes WHERE code='OFFULLSAVE')")
            .fetch_one(&mut *tx)
            .await?;
    if custom {
        return Ok(None);
    }
    if pid != 0 {
        let old:Option<Vec<u8>>=sqlx::query_scalar("SELECT reply FROM of_native_econ_cmd_receipts WHERE uid=$1 AND session=$2 AND cmd=2151 AND packet=$3 AND request=$4")
            .bind(uid).bind(session).bind(i64::from(pid)).bind(&input).fetch_optional(&mut *tx).await?;
        if let Some(bytes) = old {
            return Ok(Some(vec![(2152, pid, bytes)]));
        }
    }
    let inserted = sqlx::query(
        "INSERT INTO of_native_permanent_codes VALUES($1,'OFFULLSAVE') ON CONFLICT DO NOTHING",
    )
    .bind(uid)
    .execute(&mut *tx)
    .await?;
    let mut frames = vec![];
    let mut skipped = vec![];
    let mut cache = None;
    let effects:Result<i32>=async{Ok(if inserted.rows_affected()==0{891}else{
        let enrolled:bool=sqlx::query_scalar("SELECT coalesce((SELECT enrolled AND NOT departed FROM of_native_intro WHERE uid=$1),true)").bind(uid).fetch_one(&mut *tx).await?;
        let (quests,claims)=crate::story::directory::complete(&mut tx,uid).await?;skipped=claims;
        if !quests.is_empty(){frames.push((1718,0,pb::QuestNotice{status:1,quests,..Default::default()}.encode_to_vec()));}
        profile(&mut tx,uid,enrolled,&mut frames).await?;
        world::save(&mut tx,uid,&mut frames).await?;
        let restored = restore_owned(&mut tx, uid).await?;
        packs(&mut frames, &restored)?;
        frames.extend(crate::economy::prayer::unlock_for_full_save(&mut tx, p).await?);
        let (areas, challenges) = world::scene_cache(&mut tx, uid).await?;
        let collections = crate::economy::life::field::read_collections(&mut tx, uid).await?;
        cache = Some((areas, challenges, collections));
        mail(&mut tx,uid,&mut frames,"永久进度已解锁","永久任务、地图探索和成就已补全，对应奖励已标为已领取。全解需同步大量存档数据，游戏可能短暂卡顿，请等待加载完成。重新登录可刷新剧情章节和其余页面。",vec![]).await?;
        1
    })}.await;
    let code = match effects {
        Ok(code) => code,
        Err(e) => {
            tx.rollback().await?;
            eprintln!("OFFULLSAVE effects rolled back for {uid}: {e:#}");
            return Ok(Some(vec![(
                2152,
                pid,
                pb::UseRedemptionCodeRsp {
                    status: pb::StatusCode::ItemGetFail as i32,
                    ..Default::default()
                }
                .encode_to_vec(),
            )]));
        }
    };
    let response = pb::UseRedemptionCodeRsp {
        status: code,
        code: if code == 1 { q.code } else { String::new() },
        ..Default::default()
    }
    .encode_to_vec();
    if pid != 0 && code == 1 {
        sqlx::query("INSERT INTO of_native_econ_cmd_receipts VALUES($1,$2,2151,$3,$4,$5)")
            .bind(uid)
            .bind(session)
            .bind(i64::from(pid))
            .bind(input)
            .bind(&response)
            .execute(&mut *tx)
            .await?;
    }
    frames.push((2152, pid, response));
    anyhow::ensure!(
        frames.iter().all(|f| f.2.len() <= crate::wire::MAX_BODY),
        "permanent completion response exceeds native frame"
    );
    tx.commit().await?;
    if let Some((areas, challenges, collections)) = cache {
        p.story_battle.clear_events();
        p.field_data.lock().unwrap().collections = collections;
        *p.region_devices.lock().unwrap() = areas;
        *p.field_bests.lock().unwrap() = challenges;
    }
    if !skipped.is_empty() {
        p.skipped_stories.lock().unwrap().extend(skipped);
    }
    Ok(Some(frames))
}

async fn profile(tx: &mut Tx<'_>, uid: i64, enrolled: bool, frames: &mut Frames) -> Result<()> {
    let c = &*world::DIRECTORY;
    let row = sqlx::query("SELECT level,main_snapshot,scene FROM of_native_players WHERE uid=$1")
        .bind(uid)
        .fetch_one(&mut **tx)
        .await?;
    let levels = &catalog::get()?.levels;
    let mut level: i32 = row.get("level");
    let highest = *levels.keys().last().context("empty player levels")?;
    if level < highest {
        if !levels.contains_key(&level) {
            level = *levels.keys().next().unwrap();
            sqlx::query("UPDATE of_native_players SET level=$2 WHERE uid=$1")
                .bind(uid)
                .bind(level)
                .execute(&mut **tx)
                .await?;
        }
        let cost = levels.range(level..highest).map(|(_, n)| *n).sum();
        if let Some(n) = crate::economy::grants::experience(tx, uid, cost).await? {
            frames.push((1520, 0, n.encode_to_vec()));
        }
    }
    let current: Option<Vec<u8>> = row.get("main_snapshot");
    let main = pb::PlayerMainDataRsp::decode(current.as_deref().unwrap_or_else(|| {
        if enrolled && row.get::<i32, _>("scene") == 100 {
            include_bytes!("../../../content/starter-main.pb")
        } else {
            include_bytes!("../../../content/starter-plaza-main.pb")
        }
    }))?;
    let had: BTreeSet<_> = main.unlock_functions.iter().copied().collect();
    let added: Vec<u32> = c
        .functions
        .iter()
        .copied()
        .filter(|f| !had.contains(f))
        .collect();
    if !added.is_empty() {
        frames.push((
            1600,
            0,
            pb::PlayerUnlockFunctionNotice {
                status: 1,
                unlock_functions: added,
            }
            .encode_to_vec(),
        ));
    }
    let mut bag = Trade::load(tx, uid, &c.unlock_items).await?;
    for &i in &c.unlock_items {
        if bag.balance(i as u32) == 0 {
            bag.change(i as u32, 1)
                .map_err(|s| anyhow::anyhow!("invalid player unlock item {i}: {s}"))?;
        }
    }
    let mut rewards = bag.save(tx, uid).await?.items;
    rewards.extend(
        roster(tx, uid)
            .await?
            .map_err(|s| anyhow::anyhow!("missing permanent roster items: {s}"))?,
    );
    packs(frames, &rewards)?;
    let max = c.tiers.last().copied().context("empty world tiers")?;
    sqlx::query("UPDATE of_native_players SET world_highest=greatest(world_highest,$2),world_selected=coalesce(world_selected,$3),
        full_departure_epoch=CASE WHEN $4 AND scene=100 THEN epoch ELSE full_departure_epoch END,
        position=CASE WHEN $4 AND scene=100 THEN ''::bytea ELSE position END,
        rotation=CASE WHEN $4 AND scene=100 THEN ''::bytea ELSE rotation END,
        scene=CASE WHEN $4 AND scene=100 THEN 9999 ELSE scene END WHERE uid=$1")
        .bind(uid).bind(max).bind(main.world_level as i32).bind(enrolled).execute(&mut **tx).await?;
    sqlx::query("UPDATE of_native_intro SET phases=ARRAY(SELECT DISTINCT v FROM unnest(phases||$2::int[]) AS v ORDER BY v) WHERE uid=$1").bind(uid).bind(&c.phases).execute(&mut **tx).await?;
    Ok(())
}

pub(crate) fn functions(main: &mut pb::PlayerMainDataRsp) {
    let mut known: BTreeSet<_> = main.unlock_functions.iter().copied().collect();
    main.unlock_functions.extend(
        world::DIRECTORY
            .functions
            .iter()
            .copied()
            .filter(|key| known.insert(*key)),
    );
}
