use crate::proto::ChatMsgData;
use serde_json::Value;
use sqlx::PgConnection;
use std::{collections::BTreeMap, sync::OnceLock};

enum Unlock {
    Default,
    Achievement { id: i64, count: i64 },
}

static EMOTES: OnceLock<BTreeMap<u32, Unlock>> = OnceLock::new();

pub(super) fn load(chat: &[Value], achievements: &[Value]) {
    EMOTES.get_or_init(|| {
        let requirements: BTreeMap<_, _> = achievements
            .iter()
            .filter_map(|row| Some((row["i_d"].as_i64()?, row["count_param"].as_i64()?)))
            .collect();
        chat.iter()
            .filter_map(|row| {
                let emote = row["i_d"].as_u64()? as u32;
                let unlock = if row["is_show"].as_bool().unwrap_or(false) {
                    Unlock::Default
                } else {
                    let id = row["achieve_condition_i_d"]
                        .as_i64()
                        .filter(|&id| id != 0)?;
                    let count = requirements.get(&id).copied().unwrap_or(1);
                    Unlock::Achievement { id, count }
                };
                Some((emote, unlock))
            })
            .collect()
    });
}

pub(super) async fn unlocked(db: &mut PgConnection, uid: i64, emote: u32) -> sqlx::Result<bool> {
    match EMOTES.get().and_then(|all| all.get(&emote)) {
        Some(Unlock::Default) => Ok(true),
        Some(Unlock::Achievement { id, count }) => sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM of_native_econ_achievements WHERE uid=$1 AND achievement=$2 AND count >= $3)",
        )
        .bind(uid)
        .bind(id)
        .bind(count)
        .fetch_one(db)
        .await,
        None => Ok(false),
    }
}

pub(super) fn missing_sprite(emote: u32) -> Option<&'static str> {
    match emote {
        622027 => Some("[莫 | 真相大白]"),
        622028 => Some("[莫 | 糟糕啦]"),
        612031..=612034 | 641027 | 641028 => Some("[此版本无表情图片]"),
        _ => None,
    }
}

fn inline_fallback(tag: &str) -> Option<&'static str> {
    let (digits, style) = tag
        .split_once(':')
        .map_or((tag, None), |(id, style)| (id, Some(style)));
    if !(1..=10).contains(&digits.len())
        || !digits.bytes().all(|c| c.is_ascii_digit())
        || style.is_some_and(|s| s.is_empty() || !s.bytes().all(|c| c.is_ascii_hexdigit()))
    {
        return None;
    }
    missing_sprite(digits.parse().ok()?)
}

/// Keep the original stored payload for the chat rate limit. Map known missing
/// sprites only when sending messages or a transcript to the player.
pub(super) fn display(message: &mut ChatMsgData) {
    let mut replacement = String::new();
    let mut copied = 0;
    for (start, prefix) in message.text.match_indices("[em:") {
        let tag_start = start + prefix.len();
        let Some((tag, _)) = message.text[tag_start..].split_once(']') else {
            break;
        };
        if let Some(fallback) = inline_fallback(tag) {
            replacement.push_str(&message.text[copied..start]);
            replacement.push_str(fallback);
            copied = tag_start + tag.len() + 1;
        }
    }
    if copied != 0 {
        replacement.push_str(&message.text[copied..]);
        message.text = replacement;
    }
    if let Some(fallback) = missing_sprite(message.expression) {
        if message.text.is_empty() {
            message.text = fallback.into();
        }
        message.expression = 0;
    }
}
