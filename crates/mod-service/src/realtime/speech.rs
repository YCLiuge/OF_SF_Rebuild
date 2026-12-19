//! MSG multiplexes ordinary speech, a legacy emoji encoding and gameplay.
//! Classify before IPC so a home transfer or boat update never spends chat quota.
use super::{home_frame, lower_hash, Post};
use base64::{engine::general_purpose::STANDARD, Engine};
use sha2::{Digest, Sha256};

fn boat_frame(text: &str) -> bool {
    if matches!(text, "boat stop" | "boatB%") {
        return true;
    }
    let Some(encoded) = text.strip_prefix("boatB%") else {
        return false;
    };
    // BoatShapeController emits a 3-byte header and 18 bytes per boat.
    // Both are multiples of three, so the body has no padding. Check the
    // entire wire shape without allocating a second copy on each update.
    let Some((header, body)) = encoded.as_bytes().split_at_checked(4) else {
        return false;
    };
    let mut bytes = [0; 3];
    if STANDARD.decode_slice(header, &mut bytes) != Ok(3) || bytes[0] != 1 {
        return false;
    }
    let count = i16::from_le_bytes([bytes[1], bytes[2]]);
    count > 0
        && body.len() == 24 * count as usize
        && body
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
}

impl Post<'_> {
    pub(super) fn fingerprint(&self) -> Option<[u8; 32]> {
        let digest = match *self {
            Self::Emoji { hash, .. } => hash,
            Self::Message(text) => {
                // LocalHome already has an exclusive subscriber-only path.
                // Unlike boat data, these frames never enter ordinary chat.
                if matches!(text, "LHP1:on" | "LHP1:off") || home_frame(text) || boat_frame(text) {
                    return None;
                }
                let legacy = ["[mod-emoji:v1:]", "[mod-emoji:v2:n:]", "[mod-emoji:v2:w:]"]
                    .into_iter()
                    .find_map(|marker| text.strip_prefix(marker))
                    .filter(|hash| lower_hash(hash));
                let Some(hash) = legacy else {
                    let normalized: String = text
                        .chars()
                        .filter(|c| {
                            !c.is_whitespace()
                                && !c.is_control()
                                && !matches!(c, '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{feff}')
                        })
                        .flat_map(char::to_lowercase)
                        .collect();
                    return Some(Sha256::digest(normalized.as_bytes()).into());
                };
                hash
            }
        };
        // Both paths validate a 64-digit hex hash. Use the same fingerprint
        // across EMOJI name changes, tabs and all legacy MSG representations.
        let mut hash = [0; 32];
        hex::decode_to_slice(digest, &mut hash).expect("validated emoji hash");
        Some(hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gameplay_exceptions_do_not_match_arbitrary_chat() {
        let mut boat = [0; 21];
        boat[0] = 1;
        boat[1] = 1;
        let encoded = format!("boatB%{}", STANDARD.encode(boat));
        for data in [
            "boat stop",
            "boatB%",
            &encoded,
            "LHP1:on",
            "LHP1:off",
            "LH1:{}",
            "LH2:{}",
            "LHM1:data",
            "LHMH1:2:1",
        ] {
            assert!(Post::Message(data).fingerprint().is_none(), "{data}");
        }
        for text in [
            "boat stop!",
            "boatB%abc",
            "boatB%AQAA",
            "boatB%AQEA",
            "boatB%AgEAAAAAAAAAAAAAAAAAAAAAAAAA",
            "boatB%AQEAAAAAAAAAAAAAAAAAAAAAAAA!",
            "LHP1:on?",
            "LHP1:off ",
            " LH1:message",
            "LH2",
            "LHM:hello",
            "hello",
        ] {
            assert!(Post::Message(text).fingerprint().is_some(), "{text}");
        }
    }

    #[test]
    fn normalized_text_and_legacy_stickers_have_stable_fingerprints() {
        assert_eq!(
            Post::Message(" H e\u{200b}Llo\n").fingerprint(),
            Post::Message("hello").fingerprint()
        );
        let hash = "a".repeat(64);
        let expected = Post::Emoji {
            hash: &hash,
            name: "微笑",
        }
        .fingerprint();
        assert_eq!(expected, Some([0xaa; 32]));
        for marker in ["[mod-emoji:v1:]", "[mod-emoji:v2:n:]", "[mod-emoji:v2:w:]"] {
            let text = format!("{marker}{hash}");
            assert_eq!(Post::Message(&text).fingerprint(), expected);
            assert_ne!(Post::Message(&format!("{text}!")).fingerprint(), expected);
        }
    }
}
