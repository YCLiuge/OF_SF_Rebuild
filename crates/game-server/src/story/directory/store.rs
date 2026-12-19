use super::*;
use anyhow::Context;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::Value;

pub(in crate::story) async fn migrate(db: &PgPool) -> anyhow::Result<()> {
    sqlx::raw_sql("CREATE TABLE IF NOT EXISTS of_native_journal_quests(
        uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,quest bigint NOT NULL,payload bytea NOT NULL,PRIMARY KEY(uid,quest));
        CREATE TABLE IF NOT EXISTS of_native_journal_chapters(
        uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,chapter bigint NOT NULL,payload bytea NOT NULL,PRIMARY KEY(uid,chapter));
        CREATE TABLE IF NOT EXISTS of_native_region_devices(
        uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,scene bigint NOT NULL,area bigint NOT NULL,payload bytea NOT NULL,PRIMARY KEY(uid,scene,area));
        CREATE TABLE IF NOT EXISTS of_native_map_markers(uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,scene bigint NOT NULL,kind bigint NOT NULL,point bigint NOT NULL,PRIMARY KEY(uid,scene,kind,point));
        ALTER TABLE of_native_players ADD COLUMN IF NOT EXISTS journal_ready boolean NOT NULL DEFAULT false;
        ALTER TABLE of_native_players ADD COLUMN IF NOT EXISTS imported_quest_receipt boolean NOT NULL DEFAULT false;
        ALTER TABLE of_native_players ADD COLUMN IF NOT EXISTS story_repair_due boolean NOT NULL DEFAULT true;
        ALTER TABLE of_native_players ALTER COLUMN story_repair_due SET DEFAULT false;
        ALTER TABLE of_native_players ALTER COLUMN journal_ready SET DEFAULT true;").execute(db).await?;
    Ok(())
}
pub(super) async fn save_quests(
    tx: &mut Tx<'_>,
    uid: i64,
    list: &[pb::Quest],
) -> anyhow::Result<()> {
    if list.is_empty() {
        return Ok(());
    }
    let keys: Vec<i64> = list.iter().map(|q| i64::from(q.quest_id)).collect();
    let raw: Vec<_> = list.iter().map(Message::encode_to_vec).collect();
    sqlx::query("INSERT INTO of_native_journal_quests AS j SELECT $1,* FROM unnest($2::bigint[],$3::bytea[])
        ON CONFLICT(uid,quest) DO UPDATE SET payload=excluded.payload WHERE j.payload<>excluded.payload")
        .bind(uid).bind(keys).bind(raw).execute(&mut **tx).await?;
    Ok(())
}
pub(super) async fn save_chapters(
    tx: &mut Tx<'_>,
    uid: i64,
    list: &[pb::Chapter],
) -> anyhow::Result<()> {
    if list.is_empty() {
        return Ok(());
    }
    let ids: Vec<i64> = list.iter().map(|c| i64::from(c.chapter_id)).collect();
    let raw: Vec<_> = list.iter().map(Message::encode_to_vec).collect();
    sqlx::query("INSERT INTO of_native_journal_chapters AS j SELECT $1,* FROM unnest($2::bigint[],$3::bytea[])
        ON CONFLICT(uid,chapter) DO UPDATE SET payload=excluded.payload WHERE j.payload<>excluded.payload")
        .bind(uid).bind(ids).bind(raw).execute(&mut **tx).await?;
    Ok(())
}
pub(super) async fn quests(
    tx: &mut Tx<'_>,
    uid: i64,
    ids: &[u32],
) -> anyhow::Result<Map<u32, pb::Quest>> {
    let rows: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT payload FROM of_native_journal_quests WHERE uid=$1 AND quest=ANY($2)",
    )
    .bind(uid)
    .bind(ids.iter().map(|&i| i64::from(i)).collect::<Vec<_>>())
    .fetch_all(&mut **tx)
    .await?;
    let mut out = Map::new();
    for raw in rows {
        let q = pb::Quest::decode(raw.as_slice())?;
        out.insert(q.quest_id, q);
    }
    if ids.iter().any(|id| STEPS.contains(id)) {
        let step: Option<i32> = sqlx::query_scalar("SELECT step FROM of_native_intro WHERE uid=$1")
            .bind(uid)
            .fetch_optional(&mut **tx)
            .await?;
        for i in 0..step.unwrap_or(0).min(3) as usize {
            let q = super::super::quest(i, step.unwrap());
            out.entry(q.quest_id).or_insert(q);
        }
    }
    Ok(out)
}
pub(super) async fn chapter(tx: &mut Tx<'_>, uid: i64, id: u32) -> anyhow::Result<pb::Chapter> {
    let raw: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT payload FROM of_native_journal_chapters WHERE uid=$1 AND chapter=$2",
    )
    .bind(uid)
    .bind(i64::from(id))
    .fetch_optional(&mut **tx)
    .await?;
    let mut c = match raw {
        Some(v) => pb::Chapter::decode(v.as_slice())?,
        None => pb::Chapter {
            chapter_id: id,
            ..Default::default()
        },
    };
    if id == 10000
        && !c.rewarded_story_ids.contains(&STORY)
        && sqlx::query_scalar::<_, bool>("SELECT claimed FROM of_native_intro WHERE uid=$1")
            .bind(uid)
            .fetch_optional(&mut **tx)
            .await?
            == Some(true)
    {
        c.rewarded_story_ids.push(STORY);
    }
    Ok(c)
}
pub(super) async fn lock<'a>(db: &'a PgPool, p: &Peer) -> anyhow::Result<Tx<'a>> {
    let uid = i64::from(p.player.uid);
    let mut tx = db.begin().await?;
    sqlx::query("SELECT uid FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE")
        .bind(uid)
        .bind(p.player.epoch)
        .fetch_one(&mut *tx)
        .await?;
    Ok(tx)
}
/// Backfill older native databases before accepting sessions so a gameplay
/// event cannot race a deferred import and overwrite a newly advanced quest.
pub(crate) async fn restore_existing(db: &PgPool) -> anyhow::Result<()> {
    let mut last = 0_i64;
    loop {
        let mut tx = db.begin().await?;
        let batch:Vec<(i64,Option<Vec<u8>>)>=sqlx::query_as("SELECT uid,main_snapshot FROM of_native_players WHERE NOT journal_ready AND uid>$1 ORDER BY uid LIMIT 32 FOR NO KEY UPDATE")
            .bind(last).fetch_all(&mut *tx).await?;
        if batch.is_empty() {
            return Ok(());
        }
        let mut empty = Vec::new();
        for (uid, raw) in batch {
            last = uid;
            let detail = raw
                .as_deref()
                .map(pb::PlayerMainDataRsp::decode)
                .transpose()?
                .and_then(|m| m.quest_detail);
            if let Some(detail) = detail {
                import(&mut tx, uid, &Value::Null, &detail).await?;
            } else {
                empty.push(uid);
            }
        }
        if !empty.is_empty() {
            sqlx::query("UPDATE of_native_players SET journal_ready=true WHERE uid=ANY($1)")
                .bind(empty)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
    }
}
pub(crate) async fn import(
    tx: &mut Tx<'_>,
    uid: i64,
    data: &Value,
    source: &pb::QuestDetail,
) -> anyhow::Result<()> {
    fn decoded<M: Message + Default>(v: &Value, default: &[M]) -> anyhow::Result<Vec<M>>
    where
        M: Clone,
    {
        let Some(rows) = v.as_array() else {
            return Ok(default.to_vec());
        };
        rows.iter()
            .map(|b| {
                Ok(M::decode(
                    STANDARD
                        .decode(b.as_str().context("invalid journal bytes")?)?
                        .as_slice(),
                )?)
            })
            .collect()
    }
    let mut qs = decoded(&data["all_quests"], &source.quests)?;
    qs.retain(|q| {
        config::cfg().steps.contains_key(&q.quest_id)
            && !STEPS.contains(&q.quest_id)
            && config::cfg().steps[&q.quest_id].new_type != 7
    });
    save_quests(tx, uid, &qs).await?;
    save_chapters(tx, uid, &decoded(&data["all_chapters"], &source.chapters)?).await?;
    if let Some(claims) = data["story_claims"].as_array() {
        let mut systems = Vec::new();
        let mut keys = Vec::new();
        for claim in claims {
            systems.push(claim[0].as_str().context("story claim system")?);
            keys.push(claim[1].as_i64().context("story claim ID")?);
        }
        sqlx::query("INSERT INTO of_native_goal_claims SELECT $1,* FROM unnest($2::text[],$3::bigint[]) ON CONFLICT DO NOTHING").bind(uid).bind(systems).bind(keys).execute(&mut **tx).await?;
    }
    if let Some(rows) = data["region_areas"].as_array() {
        let mut scenes = Vec::new();
        let mut ids = Vec::new();
        let mut raws = Vec::new();
        for row in rows {
            let raw = STANDARD.decode(row[1].as_str().context("device bytes")?)?;
            let a = pb::AreaData::decode(raw.as_slice())?;
            scenes.push(row[0].as_i64().context("device scene")?);
            ids.push(i64::from(a.area_id));
            raws.push(raw);
        }
        sqlx::query("INSERT INTO of_native_region_devices SELECT $1,* FROM unnest($2::bigint[],$3::bigint[],$4::bytea[])").bind(uid).bind(scenes).bind(ids).bind(raws).execute(&mut **tx).await?;
    }
    if let Some(v) = data.get("area_goals") {
        let goals: Vec<(i64, i64, i64)> = serde_json::from_value(v.clone())?;
        let (mut scenes, mut keys, mut counts) = (vec![], vec![], vec![]);
        for (scene, key, n) in goals {
            scenes.push(scene);
            keys.push(key);
            counts.push(n);
        }
        sqlx::query("INSERT INTO of_native_scoped_area_goals SELECT $1,* FROM unnest($2::bigint[],$3::bigint[],$4::bigint[]) ON CONFLICT(uid,scene,goal) DO UPDATE SET progress=excluded.progress")
            .bind(uid).bind(scenes).bind(keys).bind(counts).execute(&mut **tx).await?;
    }
    if let Some(v) = data.get("map_markers") {
        let markers: Vec<(i64, i64, i64)> = serde_json::from_value(v.clone())?;
        let (mut maps, mut groups, mut points) = (vec![], vec![], vec![]);
        for (s, g, p) in markers {
            maps.push(s);
            groups.push(g);
            points.push(p);
        }
        sqlx::query("INSERT INTO of_native_map_markers SELECT $1,* FROM unnest($2::bigint[],$3::bigint[],$4::bigint[]) ON CONFLICT DO NOTHING").bind(uid).bind(maps).bind(groups).bind(points).execute(&mut **tx).await?;
    }
    sqlx::query(
        "UPDATE of_native_players SET journal_ready=true,imported_quest_receipt=$2,story_repair_due=NOT ($2 OR $3) WHERE uid=$1",
    )
    .bind(uid)
    .bind(data["imported_save"].as_bool().unwrap_or(false))
    .bind(data["story_repaired"].as_bool().unwrap_or(false))
    .execute(&mut **tx)
    .await?;
    Ok(())
}
pub(in crate::story) fn overlay(
    d: &mut pb::QuestDetail,
    qs: Vec<Vec<u8>>,
    cs: Vec<Vec<u8>>,
) -> anyhow::Result<()> {
    fn merge<M: Message + Default>(
        list: &mut Vec<M>,
        raw: Vec<Vec<u8>>,
        id: impl Fn(&M) -> u32,
    ) -> anyhow::Result<()> {
        let mut updates = Map::new();
        for r in raw {
            let item = M::decode(r.as_slice())?;
            updates.insert(id(&item), item);
        }
        for item in list.iter_mut() {
            if let Some(v) = updates.remove(&id(item)) {
                *item = v;
            }
        }
        list.extend(updates.into_values());
        Ok(())
    }
    merge(&mut d.quests, qs, |q| q.quest_id)?;
    merge(&mut d.chapters, cs, |c| c.chapter_id)
}
