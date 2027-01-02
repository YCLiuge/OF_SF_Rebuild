//! Replace only protocol fields whose values change. Preserve all other bytes, including mod fields.
use super::*;
use prost::encoding::{
    decode_key, decode_varint, encode_varint, skip_field, DecodeContext, WireType,
};

fn malformed() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid identity-bearing protobuf field",
    )
}
fn varint(data: &mut &[u8]) -> io::Result<u64> {
    decode_varint(data).map_err(|_| malformed())
}
fn encoded(n: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(10);
    encode_varint(n, &mut out);
    out
}
fn delimited(bytes: Vec<u8>) -> Vec<u8> {
    let mut out = encoded(bytes.len() as u64);
    out.extend(bytes);
    out
}
fn rewrite_packed(
    mut src: &[u8],
    labels: &Labels,
    is_label: bool,
    dir: Direction,
) -> io::Result<Option<Vec<u8>>> {
    let all = src;
    let mut copied = 0;
    let mut result = None;
    while !src.is_empty() {
        let start = all.len() - src.len();
        let old = varint(&mut src)?;
        let Some(value) = u32::try_from(old)
            .ok()
            .map(|n| labels.number(n, is_label, dir))
        else {
            continue;
        };
        if u64::from(value) != old {
            let out = result.get_or_insert_with(Vec::new);
            out.extend_from_slice(&all[copied..start]);
            encode_varint(u64::from(value), out);
            copied = all.len() - src.len();
        }
    }
    if let Some(out) = result.as_mut() {
        out.extend_from_slice(&all[copied..]);
    }
    Ok(result)
}
fn wire_text(src: &[u8], labels: &Labels, dir: Direction) -> Option<Vec<u8>> {
    if src.is_empty() || src.len() > 10 || !src.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let value = std::str::from_utf8(src).ok()?.parse::<u32>().ok()?;
    let translated = labels.number(value, false, dir);
    (value != translated).then(|| translated.to_string().into_bytes())
}
pub(super) fn message(
    index: usize,
    data: &[u8],
    labels: &Labels,
    dir: Direction,
    depth: usize,
) -> io::Result<Option<Vec<u8>>> {
    if depth > 100 {
        return Err(malformed());
    }
    let plan = fields::FIELDS[index];
    let mut src = data;
    let mut result = None;
    let mut copied = 0;
    while !src.is_empty() {
        let (tag, kind) = decode_key(&mut src).map_err(|_| malformed())?;
        let start = data.len() - src.len();
        let rule = plan
            .binary_search_by_key(&tag, |r| r.0)
            .ok()
            .map(|i| plan[i].1);
        let replacement = match (kind, rule) {
            (WireType::Varint, Some(action @ (Field::Wire | Field::Label))) => {
                let old = varint(&mut src)?;
                u32::try_from(old)
                    .ok()
                    .map(|n| labels.number(n, matches!(action, Field::Label), dir))
                    .filter(|&n| u64::from(n) != old)
                    .map(|n| encoded(u64::from(n)))
            }
            (WireType::LengthDelimited, Some(action)) => {
                let len = usize::try_from(varint(&mut src)?).map_err(|_| malformed())?;
                let (part, rest) = src.split_at_checked(len).ok_or_else(malformed)?;
                src = rest;
                match action {
                    // When only public labels differ, a nested wire-only section
                    // (notably a large furniture map in 1016) cannot change. Keep
                    // validating its length above. Never skip inbound translation.
                    Field::Nested(child) if dir == Direction::Output
                        && labels.different_wire == 0 && !fields::CONTAINS_LABEL[child] => None,
                    Field::Nested(child) => message(child, part, labels, dir, depth + 1)?,
                    Field::Wire | Field::Label => {
                        rewrite_packed(part, labels, matches!(action, Field::Label), dir)?
                    }
                    Field::WireText => wire_text(part, labels, dir),
                }
                .map(delimited)
            }
            _ => {
                skip_field(kind, tag, &mut src, DecodeContext::default())
                    .map_err(|_| malformed())?;
                None
            }
        };
        if let Some(value) = replacement {
            let out = result.get_or_insert_with(Vec::new);
            out.extend_from_slice(&data[copied..start]);
            out.extend(value);
            copied = data.len() - src.len();
        }
    }
    if let Some(out) = result.as_mut() {
        out.extend_from_slice(&data[copied..]);
    }
    Ok(result)
}
