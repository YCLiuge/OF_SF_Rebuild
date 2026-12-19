use super::*;
use std::collections::BTreeSet;

// Moving to a different channel in the same scene can reuse Unity's furniture
// view. Clear the previous owners' layouts before sending the new scene.
// This is a view reset only. The authoritative placement and inventory of
// other players in the previous channel stay in that room.
pub(super) fn clear(room: &Room, peer: &Peer) {
    let Some(garden) = room.garden.as_ref().and_then(|data| data.scene_garden_data.as_ref()) else {
        return;
    };
    let owners: BTreeSet<_> = garden.furniture_player_map.values().copied().collect();
    for owner in owners {
        offer(
            peer,
            2614,
            &wire(pb::GardenFurnitureBatchUpdateNotice {
                status: 1,
                player_id: owner,
                ..Default::default()
            }),
        );
    }
}
