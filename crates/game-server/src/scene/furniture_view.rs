use super::*;
use std::collections::BTreeSet;

impl Scene {

    /// Called under the housing publication gate, after PostgreSQL commit.
    /// Eject riders and update what a scene reload sees under one room lock.
    pub(crate) fn patch_garden(
        &self,
        key: Key,
        retired: &[i64],
        edit: impl FnOnce(&mut pb::SceneData),
    ) {
        let Some(room) = self.existing_room(key) else {
            return;
        };
        let mut room = room.lock().unwrap();
        chairs::vacate(&mut room, retired);
        let data = room.garden.get_or_insert_with(Default::default);
        edit(data);
        if public_channel(key.1)
            && data.scene_garden_data.as_ref().is_none_or(|garden| {
                garden.garden_furniture_info_map.is_empty()
                    && garden.player_handing_furniture_info_map.is_empty()
            })
        {
            room.garden = None;
        }
    }
}

// Moving to a different channel in the same scene can reuse Unity's furniture
// view. Clear the previous owners' layouts before sending the new scene.
// This is a view reset only. The authoritative placement and inventory of
// other players in the previous channel stay in that room.
pub(super) fn clear(room: &Room, peer: &Peer) {
    let Some(garden) = room
        .garden
        .as_ref()
        .and_then(|data| data.scene_garden_data.as_ref())
    else {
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
