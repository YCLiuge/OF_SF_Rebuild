//! The manager publishes one immutable batch. Its cursor and every physical
//! letter for a recipient are written together under that player's row lock.
use super::{directory, io, pb, Value};
use prost::Message;
use sqlx::{Postgres, Transaction};

const PER_LETTER: usize = 256;
const PET_SLOTS: usize = 20;

// Stacks cost a single inventory row regardless of quantity. An individually
// generated weapon, pet, etc. costs one row for each copy.
fn weight(item: &pb::BaseItem) -> (bool, usize) {
    match crate::economy::item_tag(item.item_id).ok().flatten() {
        Some(56) => (true, item.num as usize),
        Some(2 | 3 | 5 | 53) => (false, item.num as usize),
        _ => (false, 1),
    }
}

fn split(items: &[pb::BaseItem]) -> Vec<&[pb::BaseItem]> {
    let mut out = Vec::new();
    let (mut start, mut used, mut pets) = (0, 0usize, false);
    for (i, item) in items.iter().enumerate() {
        let (pet, count) = weight(item);
        let capacity = if pet { PET_SLOTS } else { PER_LETTER };
        if start != i && (pets != pet || used.saturating_add(count) > capacity) {
            out.push(&items[start..i]);
            start = i;
            used = 0;
        }
        used = used.saturating_add(count);
        pets = pet;
    }
    // Plain messages with no attachments are still one real letter.
    out.push(&items[start..]);
    out
}

// Old, already committed campaigns must not block the cursor when a later
// catalogue removes a template from the picker. Validate the persisted shape
// independently of the current authoring permissions, never drop an item.
pub(super) fn stored(payload: &Value) -> io::Result<Vec<pb::BaseItem>> {
    let invalid = || io::Error::other("invalid stored campaign attachment");
    let mut items = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for row in payload["rewards"].as_array().ok_or_else(invalid)? {
        let item_id = row["item"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|id| *id != 0 && seen.insert(*id))
            .ok_or_else(invalid)?;
        let num = row["quantity"]
            .as_i64()
            .filter(|&n| (1..=i64::from(u32::MAX)).contains(&n))
            .ok_or_else(invalid)?;
        if directory::lookup(item_id).is_some_and(|r| r.3 == 20 && num > 20) {
            return Err(invalid());
        }
        items.push(pb::BaseItem { item_id, num });
    }
    Ok(items)
}

pub(super) fn count(payload: &Value) -> io::Result<usize> {
    Ok(split(&stored(payload)?).len())
}

pub(super) fn compose(payload: &Value, time: i64, days: u32) -> io::Result<Vec<pb::MailBriefData>> {
    let text = |key: &str| {
        payload[key]
            .as_str()
            .ok_or_else(|| io::Error::other("invalid campaign text"))
    };
    let (sender, title, body) = (text("sender")?, text("title")?, text("body")?);
    let items = stored(payload)?;
    let parts = split(&items);
    let total = parts.len();
    let mut letters = Vec::with_capacity(total);
    for (index, part) in parts.into_iter().enumerate() {
        let label = if total == 1 {
            String::new()
        } else {
            format!("[{}/{}] ", index + 1, total)
        };
        letters.push(pb::MailBriefData {
            sender: sender.into(),
            title: label.chars().chain(title.chars()).take(100).collect(),
            // A 2000-character body need not be repeated over 100 times.
            content: if index == 0 {
                body
            } else {
                "同批附件，正文见第 1 封邮件。"
            }
            .into(),
            send_time: time,
            overdue_day: days,
            content_type: 1,
            items: part.to_vec(),
            ..Default::default()
        });
    }
    Ok(letters)
}

pub(super) async fn insert(
    tx: &mut Transaction<'_, Postgres>,
    uid: i64,
    letters: &mut [pb::MailBriefData],
) -> Result<(), sqlx::Error> {
    if letters.is_empty() {
        return Ok(());
    }
    let count = letters.len() as i64;
    // Include old claims too. A player may delete the last imported or starter
    // letter before a sequence row has ever been allocated for this inbox.
    let high: i64 = sqlx::query_scalar(
        "INSERT INTO of_native_econ_mail_sequence AS seq(uid,high)
         SELECT $1,$2::bigint+greatest(
            coalesce((SELECT max(mail_id) FROM of_native_econ_mail WHERE uid=$1),0),
            coalesce((SELECT max(mail_id) FROM of_native_econ_claims WHERE uid=$1),0))
         ON CONFLICT(uid) DO UPDATE SET high=greatest(seq.high+$2,EXCLUDED.high)
         RETURNING high",
    )
    .bind(uid)
    .bind(count)
    .fetch_one(&mut **tx)
    .await?;
    let high = u32::try_from(high)
        .map_err(|_| sqlx::Error::Protocol("mail identifier exhausted".into()))?;
    let mut ids = Vec::with_capacity(letters.len());
    let mut payloads = Vec::with_capacity(letters.len());
    for (i, letter) in letters.iter_mut().enumerate() {
        letter.mail_id = high - (count as u32 - 1 - i as u32);
        ids.push(i64::from(letter.mail_id));
        payloads.push(letter.encode_to_vec());
    }
    sqlx::query(
        "INSERT INTO of_native_econ_mail(uid,mail_id,payload,external_settlement)
         SELECT $1,id,bytes,false FROM unnest($2::bigint[],$3::bytea[]) AS parts(id,bytes)",
    )
    .bind(uid)
    .bind(ids)
    .bind(payloads)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
