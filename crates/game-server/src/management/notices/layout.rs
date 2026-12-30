use super::{plain, Fault, Value};
use serde_json::json;

// Layout is additional metadata. The legacy body and image order must always be
// sufficient to display all of the same content, including after a downgrade.
pub(super) fn checked(value: &Value, body: &str, image_count: usize) -> Result<Value, Fault> {
    let blocks = value
        .as_array()
        .filter(|v| (1..=32).contains(&v.len()))
        .ok_or(Fault::bad())?;
    let mut result = Vec::with_capacity(blocks.len());
    let mut paragraphs = Vec::new();
    let mut image = 0;
    for block in blocks {
        if !block.as_object().is_some_and(|v| v.len() == 1) {
            return Err(Fault::bad());
        }
        if let Some(text) = plain(block, "text", 1600, true)? {
            result.push(json!({"text":text}));
            paragraphs.push(text);
        } else if image < image_count && block["image"].as_u64() == Some(image as u64) {
            result.push(json!({"image":image}));
            image += 1;
        } else {
            return Err(Fault::bad());
        }
    }
    if image != image_count || paragraphs.is_empty() || paragraphs.join("\n\n") != body {
        return Err(Fault::bad());
    }
    Ok(Value::Array(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interleaving_preserves_legacy_text_and_image_order() {
        let blocks = json!([{"image":0},{"text":" 首段\r\n第二行 "},{"image":1},{"text":"尾段"}]);
        let checked = checked(&blocks, "首段\n第二行\n\n尾段", 2).unwrap();
        assert_eq!(checked[1]["text"], "首段\n第二行");
        assert_eq!(checked[2]["image"], 1);
    }

    #[test]
    fn edits_cannot_hide_or_replace_attachments_via_layout() {
        for invalid in [
            json!([{"text":"A"}]),
            json!([{"image":0}]),
            json!([{"text":"A"},{"image":1}]),
            json!([{"text":"A"},{"image":0},{"image":0}]),
            json!([{"text":"A","image":0}]),
            json!([{"text":"B"},{"image":0}]),
            json!([{"text":"A"},{"image":0,"url":"other"}]),
            json!([{"text":"A"},{"image":"0"}]),
        ] {
            assert!(checked(&invalid, "A", 1).is_err(), "{invalid}");
        }
        let many = Value::Array(vec![json!({"text":"a"}); 33]);
        assert!(checked(&many, &["a"; 33].join("\n\n"), 0).is_err());
    }
}
