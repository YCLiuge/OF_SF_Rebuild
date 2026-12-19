use super::*;
use anyhow::{anyhow, ensure, Context};
use prost::Message;
use std::collections::BTreeMap;

fn expand(old: Option<&Value>, patch: &Value, pk: &Value) -> Option<Value> {
    if patch.is_null() {
        return None;
    }
    let mut r = old.cloned().unwrap_or_else(|| pk.clone());
    if let (Some(dest), Some(cols)) = (r.as_object_mut(), patch.as_object()) {
        dest.extend(cols.clone());
    }
    Some(r)
}
fn team_blob(base: &Value, team: &Value) -> anyhow::Result<Value> {
    use crate::proto as pb;
    let str = base
        .as_str()
        .context("missing original PlayerMainData team")?;
    let hex = str.strip_prefix("\\x").context("missing bytea marker")?;
    ensure!(
        hex.is_ascii() && hex.len() % 2 == 0,
        "invalid personal-import snapshot"
    );
    let raw = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut main = pb::PlayerMainDataRsp::decode(raw.as_slice())?;
    let array = team.as_array().context("invalid original native team")?;
    ensure!(array.len() == 3, "invalid team length");
    let member = |i: usize| {
        array[i]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .context("invalid team ID")
    };
    main.team = Some(pb::Team {
        char1: member(0)?,
        char2: member(1)?,
        char3: member(2)?,
    });
    use std::fmt::Write;
    let mut b = String::from("\\x");
    for x in main.encode_to_vec() {
        write!(&mut b, "{x:02x}")?;
    }
    Ok(b.into())
}
pub(super) async fn undone(tx: &mut Tx<'_>, uid: i64) -> Result<()> {
    use crate::proto as pb;
    let raw: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT main_snapshot FROM of_native_players WHERE uid=$1 AND source_local_uid IS NOT NULL",
    )
    .bind(uid)
    .fetch_optional(&mut **tx)
    .await?
    .flatten();
    let Some(raw) = raw else { return Ok(()) };
    let mut main = pb::PlayerMainDataRsp::decode(raw.as_slice()).map_err(|_| bad())?;
    let starter = pb::PlayerMainDataRsp::decode(
        include_bytes!("../../../content/starter-main.pb").as_slice(),
    )
    .map_err(|_| bad())?;
    // The original first-entry path after undo supplies the ordinary starter roster.
    // Overlay every retained old character over that roster, including progress unrelated to this import.
    let mut roster: BTreeMap<_, _> = starter
        .characters
        .into_iter()
        .map(|r| (r.character_id, r))
        .collect();
    let actors: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT payload FROM of_native_econ_characters WHERE uid=$1")
            .bind(uid)
            .fetch_all(&mut **tx)
            .await?;
    for row in actors {
        let c = pb::Character::decode(row.as_slice()).map_err(|_| bad())?;
        roster.insert(c.character_id, c);
    }
    main.characters = roster.into_values().collect();
    let (ids, blobs): (Vec<_>, Vec<_>) = main
        .characters
        .iter()
        .map(|c| (i64::from(c.character_id), c.encode_to_vec()))
        .unzip();
    sqlx::query("INSERT INTO of_native_econ_characters SELECT $1,* FROM unnest($2::bigint[],$3::bytea[]) ON CONFLICT(uid,character_id) DO NOTHING")
        .bind(uid).bind(ids).bind(blobs).execute(&mut **tx).await?;
    let detail = main.quest_detail.get_or_insert_with(Default::default);
    let changes:Vec<(String,i64,Option<Vec<u8>>)>=sqlx::query_as("SELECT d.entity,coalesce((d.k->>'quest')::bigint,(d.k->>'chapter')::bigint),CASE d.entity WHEN 'of_native_journal_chapters' THEN c.payload ELSE q.payload END FROM of_native_import_delta d LEFT JOIN of_native_journal_quests q ON q.uid=d.uid AND q.quest=(d.k->>'quest')::bigint LEFT JOIN of_native_journal_chapters c ON c.uid=d.uid AND c.chapter=(d.k->>'chapter')::bigint WHERE d.uid=$1 AND d.entity IN ('of_native_journal_quests','of_native_journal_chapters')").bind(uid).fetch_all(&mut **tx).await?;
    for (entity, id, data) in changes {
        if entity == "of_native_journal_quests" {
            detail.quests.retain(|q| i64::from(q.quest_id) != id);
            if let Some(v) = data {
                detail
                    .quests
                    .push(pb::Quest::decode(v.as_slice()).map_err(|_| bad())?);
            }
        } else {
            detail.chapters.retain(|c| i64::from(c.chapter_id) != id);
            if let Some(v) = data {
                detail
                    .chapters
                    .push(pb::Chapter::decode(v.as_slice()).map_err(|_| bad())?);
            }
        }
    }
    crate::story::personal_intro(tx, uid, detail).await?;
    sqlx::query("UPDATE of_native_players SET main_snapshot=$2 WHERE uid=$1")
        .bind(uid)
        .bind(main.encode_to_vec())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(crate) async fn restore_cold(tx: &mut Tx<'_>, uid: i64, data: &Value) -> anyhow::Result<()> {
    ensure!(data.is_object(), "invalid original personal import record");
    if data["pristine"] == true {
        sqlx::query("UPDATE of_native_players SET import_pristine=true WHERE uid=$1")
            .bind(uid)
            .execute(&mut **tx)
            .await?;
    }
    if let Some(p) = data.get("preview") {
        let mut plan = p["plan"].clone();
        if plan.get("history_repair_uid").is_none() {
            // Python's normalized stack rows are pairs. The Rust inventory writer also records their catalog tag.
            let c = CATALOG
                .get()
                .context("personal import catalog not initialized")?;
            if let Some(rows) = plan["stacks"].as_array_mut() {
                for row in rows {
                    if let Some(r) = row.as_array_mut().filter(|r| r.len() == 2) {
                        let tag = c
                            .row(
                                "Item",
                                "item",
                                r[0].as_u64().context("invalid prior stack id")? as u32,
                            )
                            .and_then(|v| v["new_bag_item_tag"].as_u64())
                            .unwrap_or(0);
                        r.push(tag.into());
                    }
                }
            }
        }
        sqlx::query("INSERT INTO of_native_import_previews SELECT $1,$2,$3::jsonb,$4::jsonb,to_timestamp($5::double precision) WHERE to_timestamp($5::double precision)>now()").bind(uid).bind(p["id"].as_str().context("missing preview id")?).bind(plan.to_string()).bind(p["counts"].to_string()).bind(p["expires"].as_i64().context("missing preview expiry")? as f64).execute(&mut **tx).await?;
    }
    let Some(receipt) = data.get("receipt") else {
        return Ok(());
    };
    let state = receipt["state"].as_str().context("invalid receipt state")?;
    ensure!(
        matches!(state, "applied" | "undone"),
        "unknown personal import receipt state"
    );
    sqlx::query("INSERT INTO of_native_personal_receipts VALUES($1,$2,$3::jsonb,$4,$5)")
        .bind(uid)
        .bind(receipt["id"].as_str().context("missing receipt id")?)
        .bind(receipt["counts"].to_string())
        .bind(state)
        .bind(receipt["sealed"].as_bool().context("invalid seal")?)
        .execute(&mut **tx)
        .await?;
    let Some(changes) = data["journal"].as_array().filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    ensure!(
        !receipt["sealed"].as_bool().unwrap_or(true) && state == "applied",
        "sealed undo journal"
    );
    let ts = tables();
    let observed: Vec<(String, String, String)> =
        sqlx::query_as("SELECT entity,k::text,v::text FROM of_native_personal_snapshot($1,$2,$3)")
            .bind(uid)
            .bind(&ts)
            .bind(FIELDS)
            .fetch_all(&mut **tx)
            .await?;
    let mut current = BTreeMap::new();
    for (t, k, v) in observed {
        current.insert(
            (t, serde_json::from_str::<Value>(&k)?.to_string()),
            serde_json::from_str::<Value>(&v)?,
        );
    }
    let mut delta = BTreeMap::<(String, String), (Option<Value>, Option<Value>)>::new();
    for d in changes {
        ensure!(
            d.as_array().is_some_and(|v| v.len() == 5),
            "bad original undo entry"
        );
        let mut table = d[0].as_str().context("missing personal table")?;
        let mut key = d[1].clone();
        let team = table == "@team";
        if team {
            table = "of_native_players";
            key = "main_snapshot".into();
        }
        let scalar = table == "of_native_players";
        if scalar {
            ensure!(
                key.as_str().is_some_and(|k| FIELDS.contains(&k)),
                "unknown personal column"
            );
        } else {
            ensure!(
                ts.iter().any(|t| t == table),
                "unsupported personal table {table}"
            );
            let pk = key.as_object_mut().context("bad original journal key")?;
            if table != "of_native_home_furniture" {
                pk.insert("uid".into(), uid.into());
            }
        }
        let id = (table.to_owned(), key.to_string());
        let actual = current.get(&id);
        let paired = delta
            .entry(id)
            .or_insert((actual.cloned(), actual.cloned()));
        let side = |base: Option<&Value>, v: &Value| -> anyhow::Result<Option<Value>> {
            if team {
                Ok(Some(team_blob(
                    base.context("original role has no stored main data")?,
                    v,
                )?))
            } else if scalar {
                Ok(Some(v.clone()))
            } else {
                Ok(expand(base, v, &key))
            }
        };
        paired.0 = side(paired.0.as_ref().or(actual), &d[2])?;
        if !d[4]
            .as_bool()
            .ok_or_else(|| anyhow!("invalid journal comparison"))?
        {
            paired.1 = side(paired.1.as_ref().or(actual), &d[3])?;
        }
    }
    let (mut entities, mut keys, mut prior, mut applied) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for ((t, k), (b, a)) in delta {
        if b != a {
            entities.push(t);
            keys.push(k);
            prior.push(b.map(|v| v.to_string()));
            applied.push(a.map(|v| v.to_string()));
        }
    }
    sqlx::query("INSERT INTO of_native_import_delta SELECT $1,t,k::jsonb,b::jsonb,a::jsonb FROM unnest($2::text[],$3::text[],$4::text[],$5::text[]) d(t,k,b,a)").bind(uid).bind(entities).bind(keys).bind(prior).bind(applied).execute(&mut **tx).await?;
    Ok(())
}
