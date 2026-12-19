use super::*;
use anyhow::{ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::Value;

#[derive(Deserialize, Default)]
struct History {
    #[serde(default)]
    chest_fragment_checks: Vec<(i64,i32,i64,i64)>,
    #[serde(default)]
    investigation: super::super::investigation::Imported,
    #[serde(default)]
    beacons: Vec<(i64, i64, i64, i64, String)>,
    #[serde(default)]
    sweep: Vec<(i64, i32)>,
    claims: Vec<(String, i64)>,
    receipts: Vec<(String, String)>,
    counters: Vec<(i64, String, i64, i64)>,
    collections: Vec<(i64, i32, String)>,
    challenges: Vec<(i64, i64, String)>,
    boxes: Vec<(i64, bool, i64, i64, Option<String>, bool, i64)>,
    activity: Vec<(i64, i32, i64, i32, i64, i64, i64, i64)>,
    riddle: Option<(String, i64)>,
}

pub(crate) async fn import(tx: &mut Tx<'_>, uid: i64, value: &Value) -> Result<()> {
    if value.is_null() {
        return Ok(());
    }
    let h: History = serde_json::from_value(value.clone())?;
    h.investigation.apply(tx, uid).await?;
    for (scene,kind,index,cycle) in h.chest_fragment_checks{
        sqlx::query("INSERT INTO of_native_chest_fragment_checks VALUES($1,$2,$3,$4,$5)").bind(uid).bind(scene).bind(kind!=0).bind(index).bind(cycle).execute(&mut **tx).await?;
    }
    if !h.beacons.is_empty() {
        for (id, s, c, e, b) in h.beacons {
            let data = STANDARD.decode(b)?;
            let spot = pb::MoonSpotData::decode(data.as_slice())?;
            ensure!(
                i64::from(spot.instance_id) == id,
                "invalid source wish beacon"
            );
            sqlx::query("INSERT INTO of_native_moon_spots(id,owner,scene,channel,expires,payload) VALUES($1,$2,$3,$4,$5,$6)").bind(id).bind(uid).bind(s).bind(c).bind(e).bind(data).execute(&mut **tx).await?;
        }
        sqlx::query("SELECT setval(pg_get_serial_sequence('of_native_moon_spots','id'),(SELECT max(id) FROM of_native_moon_spots))").execute(&mut **tx).await?;
    }
    let (d, m): (Vec<_>, Vec<_>) = h.sweep.into_iter().unzip();
    sqlx::query(
        "INSERT INTO of_native_dungeon_multiplier SELECT $1,* FROM unnest($2::bigint[],$3::int[])",
    )
    .bind(uid)
    .bind(d)
    .bind(m)
    .execute(&mut **tx)
    .await?;
    for (scene, kind, idx, count) in h.counters {
        sqlx::query("INSERT INTO of_native_field_counters VALUES($1,$2,$3,$4,$5)")
            .bind(uid)
            .bind(scene)
            .bind(kind)
            .bind(idx)
            .bind(count)
            .execute(&mut **tx)
            .await?;
    }
    let (k, v): (Vec<_>, Vec<_>) = h.claims.into_iter().unzip();
    sqlx::query("INSERT INTO of_native_goal_claims SELECT $1,* FROM unnest($2::text[],$3::bigint[]) ON CONFLICT DO NOTHING").bind(uid).bind(k).bind(v).execute(&mut **tx).await?;
    let (k, v): (Vec<_>, Vec<_>) = h.receipts.into_iter().unzip();
    // Older projection streams put archaeology illustrations in both economy and
    // field history. Each receipt is a set member with no mutable payload.
    sqlx::query(
        "INSERT INTO of_native_world_receipts SELECT $1,* FROM unnest($2::text[],$3::text[]) ON CONFLICT (uid,kind,key) DO NOTHING",
    )
    .bind(uid)
    .bind(k)
    .bind(v)
    .execute(&mut **tx)
    .await?;
    let mut keys = vec![];
    let mut kinds = vec![];
    let mut blobs = vec![];
    for (id, kind, raw) in h.collections {
        let b = STANDARD.decode(raw)?;
        let row = pb::PbCollectionRewardData::decode(b.as_slice())?;
        ensure!(
            i64::from(row.item_id) == id,
            "stored collection id mismatch"
        );
        keys.push(id);
        kinds.push(kind);
        blobs.push(b);
    }
    sqlx::query("INSERT INTO of_native_world_collections SELECT $1,* FROM unnest($2::bigint[],$3::int[],$4::bytea[])").bind(uid).bind(keys).bind(kinds).bind(blobs).execute(&mut **tx).await?;
    let mut scenes = vec![];
    let mut keys = vec![];
    let mut blobs = vec![];
    for (scene, id, raw) in h.challenges {
        let b = STANDARD.decode(raw)?;
        let row = pb::ChallengeData::decode(b.as_slice())?;
        ensure!(
            i64::from(row.challenge_id) == id,
            "stored challenge id mismatch"
        );
        scenes.push(scene);
        keys.push(id);
        blobs.push(b);
    }
    sqlx::query("INSERT INTO of_native_challenges SELECT $1,* FROM unnest($2::bigint[],$3::bigint[],$4::bytea[])").bind(uid).bind(scenes).bind(keys).bind(blobs).execute(&mut **tx).await?;
    for dynamic in [false, true] {
        let mut scenes = vec![];
        let mut ids = vec![];
        let mut templates = vec![];
        let mut contents = vec![];
        let mut claims = vec![];
        let mut refresh = vec![];
        for (s, _, id, t, d, claimed, when) in h.boxes.iter().filter(|v| v.1 == dynamic) {
            let data = d.as_ref().map(|raw| STANDARD.decode(raw)).transpose()?;
            if let Some(b) = &data {
                pb::TreasureBoxData::decode(b.as_slice())?;
            }
            scenes.push(*s);
            ids.push(*id);
            templates.push(*t);
            contents.push(data);
            claims.push(*claimed);
            refresh.push(*when);
        }
        let table = if dynamic {
            "of_native_field_prizes"
        } else {
            "of_native_field_boxes"
        };
        sqlx::query(&format!("INSERT INTO {table}(uid,scene,idx,template,payload,claimed,refresh) SELECT $1,* FROM unnest($2::bigint[],$3::bigint[],$4::bigint[],$5::bytea[],$6::boolean[],$7::bigint[])"))
            .bind(uid).bind(scenes).bind(ids).bind(templates).bind(contents).bind(claims).bind(refresh).execute(&mut **tx).await?;
    }
    for (s, k, id, state, wins, started, available, chest) in h.activity {
        sqlx::query("INSERT INTO of_native_field_activity(uid,scene,kind,point,state,wins,started,available,chest) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
            .bind(uid).bind(s).bind(k).bind(id).bind(state).bind(wins).bind(started).bind(available).bind(chest).execute(&mut **tx).await?;
    }
    if let Some((day, count)) = h.riddle {
        sqlx::query("INSERT INTO of_native_riddle_daily VALUES($1,$2,$3)")
            .bind(uid)
            .bind(day)
            .bind(count)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}
