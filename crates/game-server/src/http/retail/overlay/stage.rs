//! Select the same prefab in every SHA-verified UnityFS recipe, including
//! earlier Steam recipes that shipped without a Scene offset table.
use crate::management::calendar::DATA;
use anyhow::{ensure, Context, Result};
use prost::Message;

#[derive(Message)]
struct Scene {
    #[prost(message, optional, tag = "4")]
    themes: Option<Themes>,
}
#[derive(Message)]
struct Themes {
    #[prost(message, repeated, tag = "1")]
    rows: Vec<Theme>,
}
#[derive(Message)]
struct Theme {
    #[prost(uint32, tag = "1")]
    id: u32,
    #[prost(string, tag = "2")]
    path: String,
    #[prost(string, tag = "3")]
    opens: String,
    #[prost(string, tag = "4")]
    closes: String,
}

pub(super) fn apply(node: &mut [u8], stage: u32) -> Result<()> {
    let path = DATA["stage_paths"][stage.to_string()]
        .as_str()
        .context("unknown canonical stage")?;
    const MARKER: &[u8; 12] = b"\x05\0\0\0Scene\0\0\0";
    let mut positions = node.chunks_exact(4).enumerate().filter_map(|(i, bytes)| {
        (bytes == &MARKER[..4] && node[i * 4..].starts_with(MARKER)).then_some(i * 4 + MARKER.len())
    });
    let pos = positions.next().context("missing Scene TextAsset")?;
    ensure!(positions.next().is_none(), "ambiguous Scene TextAsset");
    let n =
        u32::from_le_bytes(node.get(pos..pos + 4).context("Scene length")?.try_into()?) as usize;
    let data = node
        .get_mut(pos + 4..pos + 4 + n)
        .context("Scene payload")?;
    let themes = Scene::decode(&*data)?
        .themes
        .context("missing stage table")?;
    let dated = themes
        .rows
        .iter()
        .filter(|r| !r.opens.is_empty() || !r.closes.is_empty());
    // ID 1 is the native default. An unavailable prefab (e.g. the first
    // anniversary on Steam) also leaves all dated rows disabled.
    let selected = dated
        .clone()
        .filter(|r| r.path == path)
        .min_by_key(|r| r.id != stage)
        .map(|r| r.id);
    let mut tail = data;
    for row in dated {
        ensure!(
            row.opens.len() == 19 && row.closes.len() == 19,
            "invalid stage dates"
        );
        let bytes = row.encode_to_vec();
        // Only edit known fixed-width rows. Never reserialize the surrounding
        // table, which also contains unrelated client-only fields.
        let offset = tail
            .windows(bytes.len())
            .position(|v| v == bytes)
            .context("unrecognized Scene theme layout")?;
        let end = offset + bytes.len();
        let (opens, closes) = if Some(row.id) == selected {
            (b"2020-01-01 00:00:00", b"2099-12-31 23:59:59")
        } else {
            (b"2000-01-01 00:00:00", b"2000-01-01 00:00:01")
        };
        tail[end - 40..end - 21].copy_from_slice(opens);
        tail[end - 19..end].copy_from_slice(closes);
        tail = &mut tail[end..];
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_same_prefab_even_when_ids_conflict() {
        let make = |id, logical: u32| Theme {
            id,
            path: DATA["stage_paths"][logical.to_string()]
                .as_str()
                .unwrap()
                .into(),
            opens: "2026-12-01 00:00:00".into(),
            closes: "2026-12-31 23:59:59".into(),
        };
        let data = Scene {
            themes: Some(Themes {
                rows: vec![make(20, 47), make(47, 16), make(60, 16), make(67, 4)],
            }),
        }
        .encode_to_vec();
        let mut node = b"\x05\0\0\0Scene\0\0\0".to_vec();
        node.extend((data.len() as u32).to_le_bytes());
        node.extend(data);
        for (requested, expected) in [(47, vec![20]), (4, vec![67]), (24, vec![]), (1, vec![])] {
            apply(&mut node, requested).unwrap();
            let rows = Scene::decode(&node[16..]).unwrap().themes.unwrap().rows;
            assert_eq!(
                rows.iter()
                    .filter(|r| r.closes.starts_with("2099"))
                    .map(|r| r.id)
                    .collect::<Vec<_>>(),
                expected
            );
        }
        assert!(apply(&mut node, 999).is_err());
    }
}
