use super::{decode, invalid, ItemDetail, MailBriefData, Tx};
use crate::proto::item_info::Item;
use base64::{engine::general_purpose::STANDARD, Engine};
use prost::Message;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::{
    collections::{BTreeMap, HashSet},
    sync::OnceLock,
};

struct Seed {
    ids: Vec<i64>,
    kinds: Vec<bool>,
    items: Vec<Vec<u8>>,
    mail: Vec<(MailBriefData, bool)>,
}
struct Starter {
    version: String,
    mails: Vec<(MailBriefData, bool)>,
    items: BTreeMap<(bool, i64), ItemDetail>,
}
static STARTER: OnceLock<Starter> = OnceLock::new();

pub fn starter_version() -> Result<&'static str, sqlx::Error> {
    STARTER
        .get()
        .map(|s| s.version.as_str())
        .ok_or_else(|| invalid("fresh native starter not loaded"))
}

pub(super) fn starter_instances() -> Option<impl Iterator<Item = &'static ItemDetail>> {
    STARTER.get().map(|s| {
        s.items
            .range((true, i64::MIN)..=(true, i64::MAX))
            .map(|(_, v)| v)
    })
}

pub(super) fn positive(detail: &ItemDetail) -> Option<u32> {
    let m = detail.main_item.as_ref()?;
    match m.item.as_ref()? {
        Item::BaseItem(b) if b.num <= 0 => None,
        _ => Some(m.item_id),
    }
}
pub(super) fn starter_owned() -> impl Iterator<Item = u32> {
    STARTER
        .get()
        .into_iter()
        .flat_map(|s| s.items.values().filter_map(positive))
}

pub(super) fn record(row: &Value) -> Result<(u32, Vec<u8>), sqlx::Error> {
    let id = row[0]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .filter(|id| *id > 0)
        .ok_or_else(|| invalid("invalid native save key"))?;
    let raw = STANDARD
        .decode(
            row[1]
                .as_str()
                .ok_or_else(|| invalid("missing native save bytes"))?,
        )
        .map_err(|_| invalid("invalid native save base64"))?;
    Ok((id, raw))
}

pub(super) fn instance_id(kind: &Item) -> Option<u32> {
    match kind {
        Item::Weapon(v) => Some(v.instance_id),
        Item::Armor(v) => Some(v.instance_id),
        Item::Poster(v) => Some(v.instance_id),
        Item::Treasure(v) => Some(v.instance_id),
        Item::Pet(v) => Some(v.instance_id),
        _ => None,
    }
}

fn parse(seed: &Value) -> Result<Seed, sqlx::Error> {
    let mut result = Seed {
        ids: vec![],
        kinds: vec![],
        items: vec![],
        mail: vec![],
    };
    for (field, instance) in [("items", false), ("instances", true)] {
        let mut distinct = HashSet::new();
        for row in seed[field]
            .as_array()
            .ok_or_else(|| invalid("missing native inventory table"))?
        {
            let (key, raw) = record(row)?;
            let msg: ItemDetail = decode(&raw)?;
            let info = msg
                .main_item
                .as_ref()
                .ok_or_else(|| invalid("inventory row missing main item"))?;
            let kind = info
                .item
                .as_ref()
                .ok_or_else(|| invalid("missing inventory payload"))?;
            if !distinct.insert(key)
                || (if instance {
                    instance_id(kind) != Some(key)
                } else {
                    info.item_id != key
                })
                || matches!(kind,Item::BaseItem(b) if b.num<0 || (b.item_id!=0 && b.item_id!=info.item_id))
            {
                return Err(invalid("native inventory key or payload mismatch"));
            }
            result.ids.push(i64::from(key));
            result.kinds.push(instance);
            result.items.push(raw);
        }
    }
    let mut distinct = HashSet::new();
    for row in seed["mails"]
        .as_array()
        .ok_or_else(|| invalid("missing native mailbox"))?
    {
        let (id, raw) = record(row)?;
        let m: MailBriefData = decode(&raw)?;
        let external = row[2]
            .as_bool()
            .ok_or_else(|| invalid("missing mail settlement kind"))?;
        if !distinct.insert(id) || m.mail_id != id {
            return Err(invalid("native mail key mismatch"));
        }
        result.mail.push((m, external));
    }
    Ok(result)
}

async fn insert_mails(
    tx: &mut Tx<'_>,
    uid: i64,
    mail: &[(MailBriefData, bool)],
    fresh: bool,
) -> Result<(), sqlx::Error> {
    let now: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch FROM transaction_timestamp()))::bigint")
            .fetch_one(&mut **tx)
            .await?;
    let mut ids = Vec::new();
    let mut payloads = Vec::new();
    let mut special = Vec::new();
    for (m, external) in mail {
        let mut m = m.clone();
        if fresh {
            m.send_time = now;
        }
        ids.push(i64::from(m.mail_id));
        payloads.push(m.encode_to_vec());
        special.push(*external);
    }
    sqlx::query(
        "INSERT INTO of_native_econ_mail(uid,mail_id,payload,external_settlement)
        SELECT $1,* FROM unnest($2::bigint[],$3::bytea[],$4::boolean[])",
    )
    .bind(uid)
    .bind(ids)
    .bind(payloads)
    .bind(special)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn prepare_starter(pool: &PgPool, seed: &Value) -> Result<(), sqlx::Error> {
    let version = format!("{:x}", Sha256::digest(seed.to_string().as_bytes()));
    let parsed = parse(seed)?;
    let mut items = BTreeMap::new();
    for ((&kind, &key), raw) in parsed.kinds.iter().zip(&parsed.ids).zip(&parsed.items) {
        items.insert((kind, key), decode(raw)?);
    }
    let mut tx = pool.begin().await?;
    let inserted =
        sqlx::query("INSERT INTO of_native_econ_starters VALUES($1) ON CONFLICT DO NOTHING")
            .bind(&version)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    if inserted > 0 {
        sqlx::query(
            "INSERT INTO of_native_econ_starter_items(version,item_key,instance,payload)
            SELECT $1,* FROM unnest($2::bigint[],$3::boolean[],$4::bytea[])",
        )
        .bind(&version)
        .bind(parsed.ids)
        .bind(parsed.kinds)
        .bind(parsed.items)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    if let Some(old) = STARTER.get() {
        if old.version != version {
            return Err(invalid("starter content differs in the same runtime"));
        }
    } else {
        STARTER
            .set(Starter {
                version,
                mails: parsed.mail,
                items,
            })
            .map_err(|_| invalid("concurrent starter initialization"))?;
    }
    Ok(())
}

pub(super) async fn cached_inventory(
    pool: &PgPool,
    uid: i64,
) -> Result<Option<Vec<ItemDetail>>, sqlx::Error> {
    let Some(starter) = STARTER.get() else {
        return Ok(None);
    };
    // Root versions are immutable for a live role. An older starter is still
    // available in PostgreSQL and uses the ordinary versioned view.
    let root: Option<Option<String>> =
        sqlx::query_scalar("SELECT version FROM of_native_econ_roots WHERE uid=$1")
            .bind(uid)
            .fetch_optional(pool)
            .await?;
    if root.flatten().as_deref() != Some(starter.version.as_str()) {
        return Ok(None);
    }
    let rows:Vec<(bool,i64,Option<Vec<u8>>)>=sqlx::query_as("SELECT instance,item_key,payload FROM of_native_econ_items WHERE uid=$1
        UNION ALL SELECT instance,item_key,NULL::bytea FROM of_native_econ_removed d WHERE d.uid=$1 AND NOT EXISTS
        (SELECT 1 FROM of_native_econ_items i WHERE i.uid=d.uid AND i.instance=d.instance AND i.item_key=d.item_key)")
        .bind(uid).fetch_all(pool).await?;
    if rows.is_empty() {
        return Ok(Some(starter.items.values().cloned().collect()));
    }
    let mut updates = BTreeMap::new();
    for (kind, id, bytes) in rows {
        updates.insert(
            (kind, id),
            bytes.as_deref().map(decode::<ItemDetail>).transpose()?,
        );
    }
    let mut values: BTreeMap<_, _> = starter
        .items
        .iter()
        .filter(|(k, _)| !updates.contains_key(k))
        .map(|(k, v)| (*k, v.clone()))
        .collect();
    values.extend(updates.into_iter().filter_map(|(k, v)| v.map(|v| (k, v))));
    Ok(Some(values.into_values().collect()))
}

pub async fn enroll_starter(tx: &mut Tx<'_>, uid: i64) -> Result<(), sqlx::Error> {
    let starter = STARTER
        .get()
        .ok_or_else(|| invalid("fresh native starter not loaded"))?;
    let inserted =
        sqlx::query("INSERT INTO of_native_econ_roots VALUES($1,$2) ON CONFLICT DO NOTHING")
            .bind(uid)
            .bind(&starter.version)
            .execute(&mut **tx)
            .await?
            .rows_affected();
    if inserted > 0 {
        insert_mails(tx, uid, &starter.mails, true).await?;
        crate::scene::actions::enroll(tx,uid).await?;
    }
    Ok(())
}

pub async fn seed_role(tx: &mut Tx<'_>, uid: i64, seed: &Value) -> Result<(), sqlx::Error> {
    let parsed = parse(seed)?;
    sqlx::query("INSERT INTO of_native_econ_roots VALUES($1,NULL)")
        .bind(uid)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "INSERT INTO of_native_econ_items(uid,item_key,instance,payload)
        SELECT $1,* FROM unnest($2::bigint[],$3::boolean[],$4::bytea[])",
    )
    .bind(uid)
    .bind(parsed.ids)
    .bind(parsed.kinds)
    .bind(parsed.items)
    .execute(&mut **tx)
    .await?;
    insert_mails(tx, uid, &parsed.mail, false).await?;
    super::history::import(tx, uid, seed).await
}
