use super::*;
use std::collections::BTreeSet;

impl Room {
    pub(super) fn watching_furniture(&self) -> bool {
        Arc::strong_count(&self.furniture_revision) > 1
    }

    pub(super) fn furniture_changed(&mut self) {
        if self.watching_furniture() {
            self.furniture_revision = Arc::new(());
        }
    }
}

fn empty(garden: &pb::SceneGardenData) -> bool {
    garden.garden_furniture_info_map.is_empty()
        && garden.player_handing_furniture_info_map.is_empty()
}

// A private visit updates counters even if no furniture has changed. Keep
// those and the visitor-specific like allowance out of the layout version.
fn same_layout(old: Option<&garden::Garden>, next: &garden::Garden) -> bool {
    if let Some(old) = old {
        if old.placed_characters != next.placed_characters
            || old.room_decor_list != next.room_decor_list
        {
            return false;
        }
    } else if !next.placed_characters.is_empty() || !next.room_decor_list.is_empty() {
        return false;
    }
    let blank = pb::SceneGardenData::default();
    let a = old
        .and_then(|g| g.scene_garden_data.as_ref())
        .unwrap_or(&blank);
    let b = next.scene_garden_data.as_ref().unwrap_or(&blank);
    a.garden_name == b.garden_name
        && a.furniture_current_point_num == b.furniture_current_point_num
        && a.player_handing_furniture_info_map == b.player_handing_furniture_info_map
        && a.garden_furniture_info_map == b.garden_furniture_info_map
        && a.furniture_player_map == b.furniture_player_map
        && a.other_player_furniture_info_map == b.other_player_furniture_info_map
}

// A staged load may just be another visitor reading the same committed
// layout. Only compare maps while someone is paused on this exact version.
// Dropping the old maps remains the caller's responsibility outside the lock.
pub(super) fn replace(
    room: &mut Room,
    key: Key,
    next: Box<garden::Garden>,
) -> Option<Box<garden::Garden>> {
    if room.watching_furniture()
        && crate::housing::furniture_scene(key.0)
        && !same_layout(room.garden.as_deref(), &next)
    {
        room.furniture_changed();
    }
    room.garden.replace(next)
}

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
        let data = room.garden.get_or_insert_with(Default::default).edit();
        edit(data);
        if public_channel(key.1) && data.scene_garden_data.as_ref().is_none_or(empty) {
            room.garden = None;
        }
        // Housing skips no-op receipts. Retain the version separately from
        // the optional layout so removing the last item also wakes a viewer.
        if crate::housing::furniture_scene(key.0) {
            room.furniture_changed();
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
