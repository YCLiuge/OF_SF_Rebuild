//! Owner-only recovery of sealed personal imports. All writes use the same
//! PostgreSQL session that holds the exclusive realm maintenance lease.
use super::{assets, progress, Catalog, Tx};
use crate::proto as pb;
use anyhow::{bail, ensure, Context, Result};
use prost::Message;
use serde_json::{json, Value};
use sqlx::{Connection, PgConnection};
use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    fs,
    io::Read,
    path::{Path, PathBuf},
};
mod archive;
mod proof;
pub(crate) const SCHEMA: &str = include_str!("fishing_recovery/schema.sql");

pub(crate) async fn restore(tx: &mut Tx<'_>, uid: i64, data: &Value) -> Result<()> {
    let Some(source) = data.get("fishing_recovery") else {
        return Ok(());
    };
    let receipt = data["receipt"]["id"]
        .as_str()
        .context("missing fishing receipt")?;
    let inserted=sqlx::query("INSERT INTO of_native_fishing_receipts(uid,receipt,floor,source_checked)
        SELECT uid,id,$3,true FROM of_native_personal_receipts WHERE uid=$1 AND id=$2
        ON CONFLICT(uid,receipt) DO UPDATE SET floor=CASE WHEN of_native_fishing_receipts.source_checked
            THEN coalesce(of_native_fishing_receipts.floor,excluded.floor)
            ELSE coalesce(excluded.floor,of_native_fishing_receipts.floor) END,source_checked=true
        WHERE NOT of_native_fishing_receipts.source_checked OR (of_native_fishing_receipts.floor IS NULL AND excluded.floor IS NOT NULL)")
        .bind(uid).bind(receipt).bind(source["floor"].as_i64()).execute(&mut **tx).await?;
    if inserted.rows_affected() > 0 {
        for marker in source["rods"]
            .as_array()
            .context("missing historical rod markers")?
        {
            sqlx::query("INSERT INTO of_native_fishing_rod_repairs VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING")
                .bind(uid).bind(receipt).bind(marker[0].as_i64().context("rod instance")?)
                .bind(marker[1].as_i64().context("repair delta")?).execute(&mut **tx).await?;
        }
    }
    Ok(())
}

async fn numbered_floor(tx: &mut Tx<'_>, catalog: &Catalog, uid: i64) -> Result<i64> {
    // Stopped-realm recovery only considers numbered quests. Anonymous daily
    // claims are handled separately when the original personal file is imported.
    let daily = Default::default();
    let mut minimum = 1;
    let mut observe = |q: pb::Quest| {
        if q.quest_id > 0 {
            let conditions = q
                .conditions
                .iter()
                .map(|c| vec![c.condition_id, c.status as u32, c.progress])
                .collect::<Vec<_>>();
            minimum = minimum.max(progress::catch_floor(
                catalog,
                &daily,
                q.quest_id,
                q.status as u64,
                &conditions,
            ));
        }
    };
    let snapshot: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT main_snapshot FROM of_native_players WHERE uid=$1")
            .bind(uid)
            .fetch_one(&mut **tx)
            .await?;
    let mut native = BTreeMap::new();
    if let Some(raw) = snapshot {
        if let Some(detail) = pb::PlayerMainDataRsp::decode(raw.as_slice())?.quest_detail {
            native.extend(detail.quests.into_iter().map(|q| (q.quest_id, q)));
        }
    }
    for (key, raw) in sqlx::query_as::<_, (i64, Vec<u8>)>(
        "SELECT quest,payload FROM of_native_journal_quests WHERE uid=$1",
    )
    .bind(uid)
    .fetch_all(&mut **tx)
    .await?
    {
        let q = pb::Quest::decode(raw.as_slice())?;
        if i64::from(q.quest_id) == key {
            native.insert(q.quest_id, q);
        }
    }
    native.into_values().for_each(&mut observe);
    for (key, raw) in sqlx::query_as::<_, (i64, Vec<u8>)>(
        "SELECT quest,payload FROM of_native_import_quest_history WHERE uid=$1",
    )
    .bind(uid)
    .fetch_all(&mut **tx)
    .await?
    {
        let q = pb::Quest::decode(raw.as_slice())?;
        if i64::from(q.quest_id) == key {
            observe(q);
        }
    }
    Ok(i64::from(minimum))
}

async fn save_floor(tx: &mut Tx<'_>, uid: i64, receipt: &str, level: i64) -> Result<()> {
    sqlx::query("INSERT INTO of_native_fishing_receipts(uid,receipt,floor) VALUES($1,$2,$3) ON CONFLICT(uid,receipt) DO UPDATE SET floor=excluded.floor")
        .bind(uid).bind(receipt).bind(level).execute(&mut **tx).await?;
    Ok(())
}

pub(super) async fn prepare(
    tx: &mut Tx<'_>,
    catalog: &Catalog,
    uid: i64,
    receipt: &str,
) -> Result<()> {
    let level = numbered_floor(tx, catalog, uid).await?;
    save_floor(tx, uid, receipt, level).await
}

pub(crate) async fn upgrade(db: &sqlx::PgPool) -> Result<()> {
    let catalog = super::CATALOG.get().context("missing import resources")?;
    let uncached=sqlx::query_as::<_,(i64,String)>("SELECT r.uid,r.id FROM of_native_personal_receipts r LEFT JOIN of_native_fishing_receipts f ON f.uid=r.uid AND f.receipt=r.id WHERE r.state='applied' AND f.floor IS NULL").fetch_all(db).await?;
    // Only previous converters lack this cache. Amortize durable commits during
    // that one-time upgrade and leave damaged role evidence for offline repair.
    for group in uncached.chunks(128) {
        let mut tx = db.begin().await?;
        for (uid, receipt) in group {
            if let Err(error) = prepare(&mut tx, catalog, *uid, receipt).await {
                if error.is::<prost::DecodeError>() {
                    eprintln!("unable to read historical fishing quests for uid={uid}: {error}");
                    continue;
                }
                return Err(error);
            }
        }
        tx.commit().await?;
    }
    Ok(())
}

async fn floor(
    tx: &mut Tx<'_>,
    catalog: &Catalog,
    uid: i64,
    receipt: &str,
    apply: bool,
) -> Result<Value> {
    let cache: Option<i64> = sqlx::query_scalar(
        "SELECT floor FROM of_native_fishing_receipts WHERE uid=$1 AND receipt=$2",
    )
    .bind(uid)
    .bind(receipt)
    .fetch_optional(&mut **tx)
    .await?
    .flatten();
    let level = if let Some(level) = cache {
        level
    } else {
        let level = numbered_floor(tx, catalog, uid).await?;
        if apply {
            save_floor(tx, uid, receipt, level).await?;
        }
        level
    };
    let previous: i64 =
        sqlx::query_scalar("SELECT level FROM of_native_life_base WHERE uid=$1 AND kind=2")
            .bind(uid)
            .fetch_optional(&mut **tx)
            .await?
            .unwrap_or(0);
    if apply && level > 1 && previous < level {
        sqlx::query("INSERT INTO of_native_life_base(uid,kind,level,proficiency) VALUES($1,2,$2,0) ON CONFLICT(uid,kind) DO UPDATE SET level=excluded.level")
            .bind(uid).bind(level).execute(&mut **tx).await?;
    }
    Ok(
        json!({"previous":previous,"confirmed_minimum":level,"result":if apply {level.max(previous)}else{previous}}),
    )
}

fn weapon(d: &pb::ItemDetail) -> Option<&pb::WeaponInstance> {
    match d.main_item.as_ref()?.item.as_ref()? {
        pb::item_info::Item::Weapon(w) => Some(w),
        _ => None,
    }
}

async fn rods(
    tx: &mut Tx<'_>,
    uid: i64,
    receipt: &str,
    proof: &proof::Proof,
    archived: archive::Inventory,
    apply: bool,
) -> Result<Value> {
    let mut changes = Vec::new();
    let mut already = 0;
    let mut skipped = 0;
    for &[index, template, level, star, source_wear] in &proof.rods {
        let (iid, old) = &archived[&index];
        let raw: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT payload FROM of_native_econ_items WHERE uid=$1 AND instance AND item_key=$2",
        )
        .bind(uid)
        .bind(i64::from(*iid))
        .fetch_optional(&mut **tx)
        .await?;
        let Some(mut raw) = raw else {
            skipped += 1;
            continue;
        };
        let current = pb::ItemDetail::decode(raw.as_slice())?;
        let matches = |w: &&pb::WeaponInstance| {
            (w.instance_id, w.weapon_id, w.level, w.star) == (*iid, template, level, star)
        };
        let Some(w) = weapon(&current).filter(matches) else {
            skipped += 1;
            continue;
        };
        if !weapon(old)
            .filter(matches)
            .is_some_and(|w| w.durability == 100)
        {
            skipped += 1;
            continue;
        }
        let done:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_fishing_rod_repairs WHERE uid=$1 AND receipt=$2 AND instance=$3)")
            .bind(uid).bind(receipt).bind(i64::from(*iid)).fetch_one(&mut **tx).await?;
        if done {
            already += 1;
            continue;
        }
        if w.durability > 100 || source_wear <= 100 {
            skipped += 1;
            continue;
        }
        let delta = source_wear - 100;
        let repaired = w.durability + delta;
        changes.push([template, w.durability, repaired]);
        if apply {
            // Protobuf merges repeated singular embedded messages. Append only the
            // changed leaf so third-party fields in the original item survive.
            let patch = pb::ItemDetail {
                main_item: Some(pb::ItemInfo {
                    item: Some(pb::item_info::Item::Weapon(pb::WeaponInstance {
                        durability: repaired,
                        ..Default::default()
                    })),
                    ..Default::default()
                }),
                ..Default::default()
            };
            patch.encode(&mut raw)?;
            let mut expected = current;
            if let Some(pb::item_info::Item::Weapon(w)) = expected
                .main_item
                .as_mut()
                .and_then(|item| item.item.as_mut())
            {
                w.durability = repaired;
            }
            ensure!(
                pb::ItemDetail::decode(raw.as_slice())? == expected,
                "could not preserve equipment fields"
            );
            sqlx::query("UPDATE of_native_econ_items SET payload=$3 WHERE uid=$1 AND instance AND item_key=$2")
                .bind(uid).bind(i64::from(*iid)).bind(raw).execute(&mut **tx).await?;
            sqlx::query("INSERT INTO of_native_fishing_rod_repairs VALUES($1,$2,$3,$4)")
                .bind(uid)
                .bind(receipt)
                .bind(i64::from(*iid))
                .bind(i64::from(delta))
                .execute(&mut **tx)
                .await?;
        }
    }
    Ok(json!({"changes":changes,"already_applied":already,"skipped":skipped}))
}

pub(crate) async fn command(name: &str, mut args: impl Iterator<Item = OsString>) -> Result<()> {
    let mut flags = BTreeMap::new();
    let mut apply = false;
    while let Some(raw) = args.next() {
        let key = raw
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid option"))?;
        if key == "--apply" && name != "fishing-rod-proof" {
            apply = true;
            continue;
        }
        let allowed = match name {
            "fishing-rod-proof" => &["--source", "--out"][..],
            "recover-fishing-level" => &["--uid"][..],
            _ => &["--proof", "--before"][..],
        };
        ensure!(
            key == "--resources" || allowed.contains(&key.as_str()),
            "unknown option {key}"
        );
        let value = args
            .next()
            .with_context(|| format!("missing value for {key}"))?;
        ensure!(flags.insert(key, value).is_none(), "duplicate option");
    }
    let root = flags
        .remove("--resources")
        .or_else(|| env::var_os("OFSF_RESOURCES"))
        .unwrap_or_else(|| "resources".into());
    let catalog = Catalog::new(Path::new(&root));
    let arg = |key: &str| -> Result<PathBuf> {
        Ok(flags
            .get(key)
            .with_context(|| format!("missing {key}"))?
            .into())
    };
    if name == "fishing-rod-proof" {
        let proof = proof::export(&arg("--source")?, &catalog)?;
        let file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(arg("--out")?)?;
        serde_json::to_writer(file, &proof)?;
        println!("{}", json!({"rods":proof.rods.len()}));
        return Ok(());
    }
    let proof = if name == "recover-fishing-rods" {
        let mut bytes = Vec::new();
        fs::File::open(arg("--proof")?)?
            .take(256 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 256 * 1024, "proof exceeds 256 KiB");
        let proof: proof::Proof = serde_json::from_slice(&bytes)?;
        proof.validate(&catalog)?;
        Some(proof)
    } else {
        None
    };
    let public = match &proof {
        Some(proof) => proof.uid,
        None => arg("--uid")?
            .to_str()
            .context("invalid public UID")?
            .parse::<u32>()?,
    };
    ensure!(public > 0, "expected a public player UID");
    let mut db =
        PgConnection::connect(&env::var("OFSF_DATABASE_URL").context("missing OFSF_DATABASE_URL")?)
            .await?;
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(6177445104)")
        .fetch_one(&mut db)
        .await?;
    ensure!(locked, "stop the realm before offline recovery");
    let mut tx = db.begin().await?;
    sqlx::raw_sql(SCHEMA).execute(&mut *tx).await?;
    let (uid,slot,source,receipt,counts):(i64,String,Option<i64>,String,Value)=sqlx::query_as("SELECT p.uid,p.slot,p.source_local_uid,r.id,r.counts FROM of_native_players p JOIN of_native_personal_receipts r USING(uid) WHERE coalesce(p.public_label,p.uid)=$1 AND r.sealed AND r.state='applied'")
        .bind(i64::from(public)).fetch_optional(&mut *tx).await?.context("expected a sealed import for this public UID")?;
    let report = if let Some(proof) = proof {
        ensure!(
            counts.get("探索员鱼竿").is_none()
                && counts["装备"].as_u64() == Some(proof.count as u64),
            "expected an old sealed equipment receipt matching this proof"
        );
        let checked = sqlx::query_scalar::<_, bool>(
            "SELECT source_checked FROM of_native_fishing_receipts WHERE uid=$1 AND receipt=$2",
        )
        .bind(uid)
        .bind(&receipt)
        .fetch_optional(&mut *tx)
        .await?
        .unwrap_or(false);
        if source.is_some() && !checked {
            bail!(
                "replay the original cold backup with this converter to restore rod repair markers"
            )
        }
        let inventory = archive::load(
            &arg("--before")?,
            source.unwrap_or(uid),
            &slot,
            &receipt,
            &proof,
        )?;
        if apply {
            sqlx::query("INSERT INTO of_native_fishing_receipts(uid,receipt) VALUES($1,$2) ON CONFLICT DO NOTHING").bind(uid).bind(&receipt).execute(&mut *tx).await?;
        }
        rods(&mut tx, uid, &receipt, &proof, inventory, apply).await?
    } else {
        floor(&mut tx, &catalog, uid, &receipt, apply).await?
    };
    if apply {
        tx.commit().await?
    } else {
        tx.rollback().await?
    }
    println!("{report}");
    Ok(())
}
