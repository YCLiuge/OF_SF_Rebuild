use super::*;
use crate::network::Broadcast;
use std::collections::BTreeSet;

// 5044006 is the slowdown trigger, not the visually similar speed-up ring.
// Older mobile builds can crash while materialising this prefab. Never mutate
// the shared layout, inventory, capacity or saved schemes to work around it.
const SLOW_RING: u32 = 5044006;

#[derive(Default, Clone, Copy)]
pub(crate) struct FurnitureView {
    skip_slow_ring: bool,
}

impl FurnitureView {
    pub(crate) fn for_login(login: &pb::PlayerLoginReq) -> Self {
        // The Android bridge fills a missing OS name. Stock older bridges may
        // carry just the Android resource label. Do not guess from silence.
        let mobile = |s: &str| {
            s.split(|c: char| !c.is_ascii_alphabetic()).any(|part| {
                ["android", "harmonyos", "iphone", "ios", "ipad", "ipados"]
                    .iter()
                    .any(|name| part.eq_ignore_ascii_case(name))
            })
        };
        Self {
            skip_slow_ring: mobile(&login.os_name)
                || mobile(&login.os_ver)
                || (login.os_name.trim().is_empty()
                    && matches!(
                        login.resource_version.as_str(),
                        "4871-10-24-08-17-48" | "2026-11-25-10-26-52" | "2026-10-21-14-08-39"
                    )),
        }
    }

    pub(crate) fn allows(self, item: u32) -> bool {
        !self.skip_slow_ring || item != SLOW_RING
    }

    pub(super) fn project(self, g: &mut pb::SceneGardenData) {
        if !self.skip_slow_ring {
            return;
        }
        g.garden_furniture_info_map.retain(|fid, detail| {
            if self.allows(detail.furniture_item_id) {
                return true;
            }
            g.furniture_player_map.remove(fid);
            g.other_player_furniture_info_map.remove(fid);
            false
        });
        g.player_handing_furniture_info_map.retain(|_, hand| {
            hand.furniture_info
                .is_none_or(|item| self.allows(item.furniture_item_id))
        });
    }
}

impl Scene {
    pub(crate) fn publish_furniture(
        &self,
        key: Key,
        id: u32,
        item: u32,
        body: Bytes,
        except: Option<u32>,
    ) {
        if item == SLOW_RING {
            self.publish_furniture_views(key, id, body, None, except);
        } else {
            self.publish_room(key, id, body, except);
        }
    }

    pub(crate) fn publish_layout(
        &self,
        key: Key,
        mut layout: pb::GardenFurnitureBatchUpdateNotice,
    ) {
        if !layout
            .new_furniture_list
            .iter()
            .any(|d| d.furniture_item_id == SLOW_RING)
        {
            return self.publish_room(key, 2614, wire(layout), None);
        }
        let full = layout.encode_to_vec().into();
        layout
            .new_furniture_list
            .retain(|d| d.furniture_item_id != SLOW_RING);
        // The empty batch is significant: it removes the owner's old layout.
        self.publish_furniture_views(key, 2614, full, Some(wire(layout)), None);
    }

    fn publish_furniture_views(
        &self,
        key: Key,
        id: u32,
        full: Bytes,
        safe: Option<Bytes>,
        except: Option<u32>,
    ) {
        let Some(room) = self.existing_room(key) else {
            return;
        };
        let Ok(full) = Broadcast::new(id, full) else {
            return;
        };
        let mobile = safe.and_then(|body| Broadcast::new(id, body).ok());
        let mut offers = 0;
        for member in room.lock().unwrap().audience(0, except) {
            let frame = if member.peer.furniture_view.skip_slow_ring {
                let Some(frame) = &mobile else { continue };
                frame
            } else {
                &full
            };
            frame.offer(&member.peer);
            offers += 1;
        }
        crate::telemetry::room_fanout(key.1, id, offers);
    }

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
