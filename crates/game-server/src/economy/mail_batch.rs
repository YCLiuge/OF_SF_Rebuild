use super::{catalog, has_reward, pets, Letter, Tx};
use crate::{proto::item_info::Item, wire::MAX_BODY};
use prost::Message;

// Leave room for the paired 1400 notices and other traffic in the 4 MiB
// peer queue. A full ordinary manager catalogue fits in one claim receipt.
pub(super) const OUTBOUND: usize = 3 * 1024 * 1024;
const CLAIM_ROWS: usize = 12_000;

fn length(m: &Letter) -> usize {
    let n = m.data.encoded_len();
    1 + prost::length_delimiter_len(n) + n
}

// GetMailsRsp replaces the client's entire snapshot. Keep pending mail first
// if many historical batches together exceed one native message. A refresh
// after claiming/deleting moves the next pending letters into view.
pub(super) fn visible(mut letters: Vec<Letter>) -> Vec<Letter> {
    if letters.iter().map(length).sum::<usize>() + 2 <= MAX_BODY {
        return letters;
    }
    letters.sort_by_key(|m| {
        let claimed = m.data.mail_state == 3 || !has_reward(&m.data);
        (
            claimed,
            !m.data.collect_status,
            std::cmp::Reverse(m.data.mail_id),
        )
    });
    let mut size = 2;
    letters.retain(|letter| {
        let next = size + length(letter);
        if next > MAX_BODY {
            return false;
        }
        size = next;
        true
    });
    letters.sort_by_key(|m| m.data.mail_id);
    letters
}

// Count instance copies, not currency units. Explicit native rewards can be
// supplied as a complete instance or as an unmaterialised BaseItem.
fn costs(letter: &Letter, cfg: &catalog::Catalog) -> (usize, u64) {
    let mut rows = 0usize;
    let mut slots = 0u64;
    let mut count = |id: u32, n: i64| {
        let tag = cfg.items.get(&id).map(|t| t.tag);
        let copies = if matches!(tag, Some(2 | 3 | 5 | 53 | 56)) {
            n.max(1) as u64
        } else {
            1
        };
        rows = rows.saturating_add(usize::try_from(copies).unwrap_or(usize::MAX));
        if tag == Some(56) {
            slots = slots.saturating_add(copies);
        }
    };
    for item in &letter.data.items {
        count(item.item_id, item.num);
    }
    for detail in &letter.data.reward {
        if let Some(main) = &detail.main_item {
            count(
                main.item_id,
                match &main.item {
                    Some(Item::BaseItem(b)) => b.num,
                    _ => 1,
                },
            );
        }
    }
    (rows, slots)
}

// The client applies exactly the letters acknowledged by 1126. A subsequent
// claim can pick up later letters. Never split a single letter's entitlement.
pub(super) async fn select<'a>(
    tx: &mut Tx<'_>,
    uid: i64,
    letters: &[&'a Letter],
) -> Result<Vec<&'a Letter>, sqlx::Error> {
    let cfg = catalog::get()?;
    let mut selected = Vec::new();
    let (mut rows, mut bytes, mut room) = (0usize, 0usize, None);
    for &letter in letters {
        let (entries, pets) = costs(letter, cfg);
        let next = rows.saturating_add(entries);
        let size = bytes + length(letter);
        if !selected.is_empty() && (next > CLAIM_ROWS || size > MAX_BODY / 3) {
            break;
        }
        if pets != 0 {
            let free = match room {
                Some(free) => free,
                None => pets::free_slots(tx, uid).await?,
            };
            room = Some(free);
            if free < pets {
                continue;
            }
            room = Some(free - pets);
        }
        selected.push(letter);
        rows = next;
        bytes = size;
    }
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{BaseItem, GetMailsRsp, MailBriefData};

    #[test]
    fn crowded_inbox_prioritises_unclaimed_and_fits_the_wire() {
        let large = |id, claimed| Letter {
            external: false,
            data: MailBriefData {
                mail_id: id,
                mail_state: if claimed { 3 } else { 0 },
                content: "x".repeat(MAX_BODY / 3),
                items: vec![BaseItem {
                    item_id: 101,
                    num: 1,
                }],
                ..Default::default()
            },
        };
        let page = visible(vec![
            large(1, false),
            large(2, true),
            large(3, true),
            large(4, false),
        ]);
        assert_eq!(
            page.iter().map(|m| m.data.mail_id).collect::<Vec<_>>(),
            [1, 4]
        );
        let rsp = GetMailsRsp {
            status: 1,
            mails: page.into_iter().map(|m| m.data).collect(),
        };
        assert!(rsp.encoded_len() <= MAX_BODY);
    }
}
