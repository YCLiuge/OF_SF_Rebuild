use super::*;
use std::{collections::HashSet, sync::LazyLock};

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
    items: Vec<pb::ItemDetail>,
    tutorial: bool,
    initial: bool,
) -> io::Result<()> {
    let mut indices = HashMap::new();
    let mut groups = Vec::<Vec<_>>::new();
    for item in items {
        if let Some(m) = &item.main_item {
            if tutorial && panel(m.item_id) {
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
    for group in groups {
        for items in group.chunks(batch) {
            part(peer, items)?
        }
    }
    Ok(())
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
pub(super) async fn replay(pool: &PgPool, peer: &Peer, tutorial: bool) -> io::Result<()> {
    let mut items = economy::inventory(pool, i64::from(peer.player.uid))
        .await
        .map_err(io::Error::other)?;
    let reserved=crate::housing::reserved(pool,i64::from(peer.player.uid)).await.map_err(io::Error::other)?;
    crate::housing::add_reserved(&mut items,&reserved);
    publish(peer, items, tutorial, false)
}
