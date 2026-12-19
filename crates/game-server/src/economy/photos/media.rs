use sha2::{Digest, Sha256};

/// Verify the original client's single-frame WebP container and strip optional private metadata.
pub(super) fn public_image(raw: &[u8]) -> Option<Vec<u8>> {
    fn int(b: &[u8]) -> u32 {
        u32::from_le_bytes(b.try_into().unwrap())
    }
    if !(21..=2 * 1024 * 1024).contains(&raw.len())
        || &raw[..4] != b"RIFF"
        || &raw[8..12] != b"WEBP"
        || int(&raw[4..8]) as usize != raw.len() - 8
    {
        return None;
    }
    let mut pos = 12;
    let mut canvas = None;
    let mut frame = None;
    let mut result = raw[..12].to_vec();
    while pos < raw.len() {
        let h = raw.get(pos..pos + 8)?;
        let size = int(&h[4..]) as usize;
        let data = raw.get(pos + 8..pos + 8 + size)?;
        let next = pos + 8 + size + (size & 1);
        if next > raw.len() {
            return None;
        }
        match &h[..4] {
            b"VP8X" if size == 10 && data[0] & 2 == 0 && canvas.is_none() => {
                let n = |i| 1 + int(&[data[i], data[i + 1], data[i + 2], 0]);
                canvas = Some((n(4), n(7)));
                let offset = result.len();
                result.extend_from_slice(&raw[pos..next]);
                result[offset + 8] &= !0x2c;
            }
            b"VP8 "
                if frame.is_none()
                    && size > 10
                    && data[0] & 1 == 0
                    && data[3..6] == [0x9d, 1, 0x2a] =>
            {
                if int(&[data[0], data[1], data[2], 0]) as usize >> 5 > size - 10 {
                    return None;
                }
                frame = Some((
                    (u16::from_le_bytes([data[6], data[7]]) & 16383) as u32,
                    (u16::from_le_bytes([data[8], data[9]]) & 16383) as u32,
                ));
                result.extend_from_slice(&raw[pos..next]);
            }
            b"VP8L" if frame.is_none() && size >= 6 && data[0] == 0x2f => {
                let bits = int(&data[1..5]);
                if bits >> 29 != 0 {
                    return None;
                }
                frame = Some((1 + (bits & 16383), 1 + ((bits >> 14) & 16383)));
                result.extend_from_slice(&raw[pos..next]);
            }
            b"ALPH" => result.extend_from_slice(&raw[pos..next]),
            b"ICCP" | b"XMP " | b"EXIF" => {}
            _ => return None,
        }
        pos = next;
    }
    let shape = frame?;
    if canvas.is_some_and(|c| c != shape)
        || shape.0 == 0
        || shape.1 == 0
        || shape.0 * shape.1 > 4096 * 4096
    {
        return None;
    }
    let size = (result.len() - 8) as u32;
    result[4..8].copy_from_slice(&size.to_le_bytes());
    Some(result)
}
pub(super) fn digest(raw: &[u8], scope: (u32, i64)) -> Vec<u8> {
    let mut digest = Sha256::new();
    digest.update(raw);
    if scope.1 == 0 {
        digest.update(scope.0.to_be_bytes())
    } else {
        digest.update(format!("{}@{}", scope.0, scope.1))
    }
    digest.finalize().to_vec()
}
