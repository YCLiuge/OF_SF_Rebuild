use super::*;
use std::{collections::HashSet, sync::LazyLock};
mod posters;
pub(crate) use posters::SentPosters;

pub(super) const FURNITURE: u32 = 100000040;
pub(super) fn panel(id: u32) -> bool {
    static PANELS: LazyLock<HashSet<u32>> =
        LazyLock::new(|| crate::story::tutorial_panels().iter().copied().collect());
    PANELS.contains(&id)
}
pub(crate) fn menu(main: &mut pb::PlayerMainDataRsp, tutorial: bool) {
    static CONFIGURED: LazyLock<Vec<u32>> = LazyLock::new(|| {
        pb::PlayerMainDataRsp::decode(PLAZA)
            .expect("native menu config")
            .unlock_functions
    });
    let mut seen: HashSet<u32> = main.unlock_functions.iter().copied().collect();
    main.unlock_functions
        .extend(CONFIGURED.iter().filter(|&&id| seen.insert(id)));
    main.unlock_functions
        .retain(|k| *k != FURNITURE && (!tutorial || (101000000..101000006).contains(k)));
}
pub(super) fn publish(
    peer: &Peer,
    mut items: Vec<pb::ItemDetail>,
    tutorial: bool,
    initial: bool,
) -> io::Result<SentPosters> {
    // Project before splitting poster pages and recording their replay keys.
    roster::inventory_view(&mut items, &peer.resource_version);
    let mut indices = HashMap::new();
    let mut groups = Vec::<Vec<_>>::new();
    for item in items {
        if let Some(m) = &item.main_item {
            if !economy::poster_compat::deliver(&item) || (tutorial && panel(m.item_id)) {
                continue;
            }
            let group = indices.entry(m.item_tag).or_insert_with(|| {
                groups.push(Vec::new());
                groups.len() - 1
            });
            groups[*group].push(item);
        }
    }
    let mut batch = if initial { 1024 } else { 128 };
    if groups
        .iter()
        .map(|g| g.len().div_ceil(batch))
        .sum::<usize>()
        > 116
    {
        let target = 80usize.saturating_sub(groups.len()).max(1);
        batch = batch.max(groups.iter().map(Vec::len).sum::<usize>().div_ceil(target));
    }
    let mut sent = SentPosters::default();
    for mut group in groups {
        if initial && !tutorial && group.first().and_then(|d| d.main_item.as_ref()).is_some_and(|i| i.item_tag == 5) {
            if let Some((page, keys)) = posters::split(&mut group, economy::plain_poster) {
                send(peer, 1406, 0, page)?;
                sent = keys;
            }
        }
        for items in group.chunks(batch) {
            part(peer, items)?
        }
    }
    Ok(sent)
}
fn part(peer: &Peer, items: &[pb::ItemDetail]) -> io::Result<()> {
    let packet = pb::PackNotice {
        status: 1,
        items: items.to_vec(),
        ..Default::default()
    };
    if packet.encoded_len() <= crate::wire::MAX_BODY {
        return send(peer, 1400, 0, packet);
    }
    if items.len() <= 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "warehouse item exceeds native frame",
        ));
    }
    let (a, b) = items.split_at(items.len() / 2);
    part(peer, a)?;
    part(peer, b)
}
pub(super) async fn replay(pool: &PgPool, peer: &Peer, tutorial: bool, sent: SentPosters) -> io::Result<()> {
    let mut items = economy::inventory(pool, i64::from(peer.player.uid))
        .await
        .map_err(io::Error::other)?;
    let reserved=crate::housing::reserved(pool,i64::from(peer.player.uid)).await.map_err(io::Error::other)?;
    crate::housing::add_reserved(&mut items,&reserved);
    sent.retain_changes(&mut items);
    publish(peer, items, tutorial, false).map(|_| ())
}
