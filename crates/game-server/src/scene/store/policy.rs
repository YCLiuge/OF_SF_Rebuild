//! This runs after locking the sender row, and after looking up a Mod
//! command's receipt. No scan of the rotating 100-message transcript.
use super::*;
use crate::moderation;
use sha2::{Digest, Sha256};

fn fingerprint(text: &str, expression: u32) -> [u8; 32] {
    // Never use the comparison key as the displayed or persisted message.
    let key = crate::accounts::case_fold(text.nfkc().filter(|c| {
        !c.is_whitespace()
            && !matches!(
                *c,
                '\u{00ad}' | '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{feff}' | '\u{fe0f}'
            )
    }));
    let mut hash = Sha256::new();
    hash.update(expression.to_le_bytes());
    hash.update(key);
    hash.finalize().into()
}

pub(super) async fn check(tx: &mut sqlx::PgConnection, job: &Append) -> sqlx::Result<Option<i32>> {
    let uid = job.peer.player.uid;
    let kind = job.stream.kind;
    let limits = moderation::config::chat();
    let gap = match kind {
        0 => limits.nearby_ms,
        1 => limits.world_ms,
        _ => limits.private_ms,
    };
    let hash = (kind != 2).then(|| fingerprint(&job.message.text, job.message.expression));
    // Use the database clock after acquiring the author lock. In particular
    // a delayed writer cannot publish a burst based on old client timestamps.
    let code: i32 = sqlx::query_scalar(
        "WITH moment AS MATERIALIZED (
             SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint AS t),
         prior AS (
             SELECT t, p.sent, CASE WHEN $3::bytea IS NOT NULL AND p.fingerprint=$3
               AND p.sent>t-$5 THEN p.run+1 ELSE 1 END AS run
             FROM moment LEFT JOIN of_native_chat_pace p ON p.uid=$1 AND p.kind=$2),
         decision AS MATERIALIZED (
             SELECT t,run, CASE
               WHEN EXISTS(SELECT FROM of_native_mutes m WHERE m.uid=$1 AND
                    (m.expires IS NULL OR m.expires>clock_timestamp())) THEN 1
               WHEN EXISTS(SELECT FROM of_native_bans b WHERE b.uid=$1 AND
                    (b.expires IS NULL OR b.expires>clock_timestamp())) THEN 1
               WHEN sent>t-$4 THEN 2
               WHEN run>$6 THEN 3 ELSE 0 END AS outcome FROM prior),
         accepted AS (
             INSERT INTO of_native_chat_pace(uid,kind,sent,fingerprint,run)
             SELECT $1,$2,t,$3,run FROM decision WHERE outcome=0
             ON CONFLICT(uid,kind) DO UPDATE SET sent=excluded.sent,
                fingerprint=excluded.fingerprint,run=excluded.run)
         SELECT outcome FROM decision",
    )
    .bind(i64::from(uid))
    .bind(kind)
    .bind(hash.as_ref().map(|bytes| bytes.as_slice()))
    .bind(i64::from(gap))
    .bind(i64::from(limits.repeat_seconds) * 1000)
    .bind(limits.repeat_max as i32)
    .fetch_one(tx)
    .await?;
    Ok(match code {
        0 => None,
        1 => Some(pb::StatusCode::MutedPlayerChatFail as i32),
        _ => {
            if code == 3 {
                job.peer.moderation.repeat(uid, 1933);
            }
            Some(pb::StatusCode::RequestsTooFrequent as i32)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn comparison_is_not_display_formatting() {
        assert_eq!(
            fingerprint("Ｈello 世 界", 0),
            fingerprint("he\u{200b}LL o世界", 0)
        );
        assert_ne!(fingerprint("", 31), fingerprint("", 32));
        assert_ne!(fingerprint("确定", 0), fingerprint("不确定", 0));
    }
}
