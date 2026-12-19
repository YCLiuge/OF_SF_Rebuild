use unicode_normalization::UnicodeNormalization;

const MAX_NAME: usize = 180;

fn marker_tail<'a>(text: &'a str, marker: &'static str) -> impl Iterator<Item = &'a str> {
    text.match_indices(marker)
        .filter(move |(offset, _)| {
            !text[..*offset]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
        })
        .map(move |(offset, _)| &text[offset + marker.len()..])
}

fn contains_credential(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    ["ofk_", "oft_", "ofp_", "ofh_"].iter().any(|marker| {
        marker_tail(&text, marker).any(|tail| {
            tail.as_bytes().get(..12).is_some_and(|key| {
                key.iter()
                    .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            })
        })
    }) || marker_tail(&text, "bearer")
        .any(|tail| tail.starts_with(char::is_whitespace) && !tail.trim_start().is_empty())
        || [
            "authorization",
            "login_token",
            "login-token",
            "logintoken",
            "access_token",
            "access-token",
            "accesstoken",
            "profile_key",
            "profile-key",
            "profilekey",
            "sdk_uid",
            "sdk-uid",
            "sdkuid",
        ]
        .iter()
        .any(|marker| {
            marker_tail(&text, marker).any(|tail| tail.trim_start().starts_with([':', '=']))
        })
}

pub(super) fn prepare(input: &str, permits: impl Fn(&str) -> bool) -> Option<String> {
    if input.chars().count() > MAX_NAME + 2 || !permits(input) || contains_credential(input) {
        return None;
    }

    // The Unity text editor can insert a caret placeholder and one submit line ending.
    let mut text = input.to_owned();
    if let Some(index) = text.find(['\r', '\n']) {
        let width = if text[index..].starts_with("\r\n") {
            2
        } else {
            1
        };
        text.replace_range(index..index + width, "");
    }
    if text.chars().count() > MAX_NAME {
        return None;
    }
    let text = text.replace(['\u{200b}', '\u{feff}'], "");
    let name: String = text.trim().nfc().collect();
    if name.is_empty()
        || name.encode_utf16().count() > MAX_NAME
        || name.chars().any(char::is_control)
        || (name != input && (!permits(&name) || contains_credential(&name)))
        || name.replace('_', "").parse::<f64>().is_ok()
        || name.chars().all(char::is_numeric)
    {
        return None;
    }

    // The UI displays pet names through a TextMeshPro component.
    Some(name.replace('<', "＜").replace('>', "＞"))
}
