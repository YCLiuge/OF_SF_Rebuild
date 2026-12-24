use crate::proto::{self as pb, item_info::Item};
use prost::Message;
use std::collections::HashSet;

const MIN_POSTERS: usize = 256;
const MAX_GROUP: usize = 16_384;
const PAGE_BYTES: usize = 256 * 1024;

// The HUD keeps this sorted index only until its one ready replay. No player
// data or acknowledgement is persisted, and packed items are not retained.
#[derive(Default)]
pub(crate) struct SentPosters(Box<[(u32, u32, u32)]>);

fn plain(d: &pb::ItemDetail) -> Option<pb::PosterInstance> {
    let i = d.main_item.as_ref()?;
    let Item::Poster(p) = i.item.as_ref()? else {
        return None;
    };
    (d.pack_type == 0
        && d.transformed_item.is_empty()
        && d.extras.is_empty()
        && i.item_tag == 5
        && !i.is_new
        && i.temp_pack_index == 0
        && i.item_id != 0
        && p.poster_id == i.item_id
        && p.instance_id != 0
        && p.wearer_id == 0
        && p.star == 1)
        .then_some(*p)
}

impl SentPosters {
    pub(super) fn retain_changes(mut self, items: &mut Vec<pb::ItemDetail>) {
        if self.0.is_empty() {
            return;
        }
        items.retain(|d| {
            let Some(p) = plain(d) else { return true };
            let Ok(index) = self.0.binary_search_by_key(&p.instance_id, |k| k.0) else {
                return true;
            };
            let old = &mut self.0[index];
            if old.1 != p.poster_id || old.2 != d.extra_quality {
                return true;
            }
            // Consume at most one matching row, keeping the sort key intact.
            old.1 = 0;
            false
        });
    }
}

/// Only modify the original 1400 group after the entire page is known to fit.
/// A single complete page never invites the client to fetch a synthetic tail.
pub(super) fn split(
    group: &mut Vec<pb::ItemDetail>,
    valid: impl Fn(u32, u32) -> bool,
) -> Option<(pb::GetPosterRsp, SentPosters)> {
    if !(MIN_POSTERS..=MAX_GROUP).contains(&group.len()) {
        return None;
    }
    let mut seen = HashSet::with_capacity(group.len());
    let mut posters = Vec::new();
    let mut keys = Vec::new();
    for d in group.iter() {
        if let Some(Item::Poster(p)) = d.main_item.as_ref().and_then(|i| i.item.as_ref()) {
            if !seen.insert(p.instance_id) {
                return None;
            }
        }
        if let Some(p) = plain(d) {
            if valid(p.poster_id, d.extra_quality) {
                posters.push(p);
                keys.push((p.instance_id, p.poster_id, d.extra_quality));
            }
        }
    }
    if posters.len() < MIN_POSTERS {
        return None;
    }
    let count = posters.len() as u32;
    let page = pb::GetPosterRsp {
        status: 1,
        posters,
        total_num: count,
        end_index: count,
    };
    if page.encoded_len() > PAGE_BYTES.min(crate::wire::MAX_BODY) {
        return None;
    }
    keys.sort_unstable();
    let sent = SentPosters(keys.into_boxed_slice());
    group.retain(|d| {
        plain(d).is_none_or(|p| {
            sent.0
                .binary_search_by_key(&p.instance_id, |k| k.0)
                .is_err()
        })
    });
    Some((page, sent))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: u32) -> pb::ItemDetail {
        pb::ItemDetail {
            main_item: Some(pb::ItemInfo {
                item_tag: 5,
                item_id: 10010,
                item: Some(Item::Poster(pb::PosterInstance {
                    poster_id: 10010,
                    instance_id: id,
                    wearer_id: 0,
                    star: 1,
                })),
                ..Default::default()
            }),
            extra_quality: 4,
            ..Default::default()
        }
    }

    fn row(d: &mut pb::ItemDetail) -> &mut pb::ItemInfo {
        d.main_item.as_mut().unwrap()
    }
    fn poster(d: &mut pb::ItemDetail) -> &mut pb::PosterInstance {
        let Some(Item::Poster(p)) = row(d).item.as_mut() else {
            panic!()
        };
        p
    }
    fn valid(id: u32, quality: u32) -> bool {
        id == 10010 && quality == 4
    }

    #[test]
    fn sample_batch_keeps_every_new_flag_and_replays_the_exceptions() {
        let mut group: Vec<_> = (1..=6423).map(entry).collect();
        for d in &mut group[..79] {
            row(d).is_new = true;
        }
        let mut replay = group.clone();
        let (page, sent) = split(&mut group, valid).unwrap();
        let bytes = page.encode_to_vec();
        assert!(bytes.len() <= PAGE_BYTES && bytes.len() <= crate::wire::MAX_BODY);
        let got = pb::GetPosterRsp::decode(bytes.as_slice()).unwrap();
        assert_eq!(
            (got.status, got.posters.len(), got.total_num, got.end_index),
            (1, 6344, 6344, 6344)
        );
        assert!(got.posters.iter().map(|p| p.instance_id).eq(80..=6423));
        assert_eq!(group, &replay[..79]);
        replay.reverse();
        sent.retain_changes(&mut replay);
        assert!(group.iter().rev().eq(replay.iter()));
    }

    #[test]
    fn metadata_is_preserved_and_changed_rows_are_never_filtered() {
        let mut group: Vec<_> = (1..=1100).map(entry).collect();
        row(&mut group[0]).is_new = true;
        poster(&mut group[1]).wearer_id = 101001;
        poster(&mut group[2]).star = 2;
        group[3].pack_type = 1;
        group[4].transformed_item.push(Default::default());
        group[5].extras.push(Default::default());
        group[6].extra_quality = 3;
        row(&mut group[7]).temp_pack_index = 4;
        row(&mut group[8]).item_id = 123;
        poster(&mut group[9]).instance_id = 0;
        poster(&mut group[10]).poster_id = 11150;
        row(&mut group[10]).item_id = 11150;
        let original = group.clone();
        let (page, sent) = split(&mut group, valid).unwrap();
        assert_eq!(page.posters.len(), 1089);
        assert_eq!(group, &original[..11]);
        let mut live = original;
        row(&mut live[11]).is_new = true;
        poster(&mut live[12]).wearer_id = 101001;
        poster(&mut live[13]).star = 3;
        live[14].extra_quality = 2;
        row(&mut live[15]).item_id = 10030;
        poster(&mut live[15]).poster_id = 10030;
        live[16].extras.push(Default::default());
        live[17].pack_type = 2;
        let mut expected = live[..18].to_vec();
        let extra = vec![entry(2200), entry(1100), pb::ItemDetail::default()];
        expected.extend(extra.clone());
        live.extend(extra);
        sent.retain_changes(&mut live);
        assert_eq!(live, expected);
    }

    #[test]
    fn page_threshold_and_untrusted_counts_fall_back_without_mutation() {
        for size in [0, 1, MIN_POSTERS - 1, MIN_POSTERS, MAX_GROUP, MAX_GROUP + 1] {
            let mut group: Vec<_> = (1..=size as u32).map(entry).collect();
            let old = group.clone();
            if let Some((page, _)) = split(&mut group, valid) {
                assert!(size == MIN_POSTERS || size == MAX_GROUP);
                assert!(group.is_empty());
                assert_eq!(page.posters.len(), size);
            } else {
                assert!(size < MIN_POSTERS || size > MAX_GROUP);
                assert_eq!(old, group);
            }
        }
        let mut group: Vec<_> = (1..=MIN_POSTERS as u32).map(entry).collect();
        row(&mut group[0]).is_new = true;
        assert!(split(&mut group, valid).is_none());
        group.push(entry(1));
        let copy = group.clone();
        assert!(split(&mut group, valid).is_none());
        assert_eq!(copy, group);
    }

    #[test]
    fn threshold_counts_only_eligible_rows_and_preserves_a_new_backlog() {
        let mut group: Vec<_> = (1..=2_255).map(entry).collect();
        for d in &mut group[..2_000] {
            row(d).is_new = true;
        }
        let mut original = group.clone();
        assert!(split(&mut group, valid).is_none());
        assert_eq!(group, original);
        group.push(entry(2_256));
        let mut replay = group.clone();
        let (page, sent) = split(&mut group, valid).unwrap();
        assert_eq!(page.posters.len(), 256);
        original.truncate(2_000);
        assert_eq!(group, original);
        row(&mut replay[2_255]).is_new = true;
        original.push(replay[2_255].clone());
        sent.retain_changes(&mut replay);
        assert_eq!(replay, original);
    }

    #[test]
    fn maximum_length_varints_cannot_exceed_wire_budget() {
        let mut group: Vec<_> = (1..=MAX_GROUP as u32)
            .map(|i| {
                let mut d = entry(u32::MAX - i);
                row(&mut d).item_id = u32::MAX;
                poster(&mut d).poster_id = u32::MAX;
                d
            })
            .collect();
        let original = group.clone();
        assert!(split(&mut group, |_, _| true).is_none());
        assert_eq!(group, original);
    }
}
