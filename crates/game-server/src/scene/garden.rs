//! One immutable, pre-encoded furniture section per staged room. This is a
//! view of committed data, never the source of truth or a full visitor packet.
#[cfg(test)]
mod tests;
use super::*;
use prost::encoding::{
    encode_key, encode_varint, encoded_len_varint, int64, key_len, uint32, WireType,
};
use std::cell::Cell;
use std::mem::take;
use std::sync::{
    atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
    LazyLock,
};

const MIN_ITEMS: usize = 128;
const MAX_BYTES: usize = 1024 * 1024;
const REALM_BYTES: usize = 32 * MAX_BYTES;
static POOL: LazyLock<Pool> = LazyLock::new(|| {
    let enabled = std::env::var_os("OFSF_GARDEN_CACHE").as_deref() != Some("0".as_ref());
    Pool::new(if enabled { REALM_BYTES } else { 0 })
});

struct Pool {
    limit: usize,
    used: AtomicUsize,
    prepared: AtomicU64,
    hits: AtomicU64,
    reused: AtomicU64,
    over_budget: AtomicU64,
}

impl Pool {
    const fn new(limit: usize) -> Self {
        Self {
            limit,
            used: AtomicUsize::new(0),
            prepared: AtomicU64::new(0),
            hits: AtomicU64::new(0),
            reused: AtomicU64::new(0),
            over_budget: AtomicU64::new(0),
        }
    }

    fn prepare(&self, garden: &mut pb::SceneGardenData) -> Option<Prepared<'_>> {
        if self.limit == 0 || garden.garden_furniture_info_map.len() < MIN_ITEMS {
            return None;
        }
        // Split off field 1 without cloning its map. Leave fields 2..=4 to the
        // per-visit encoder, then restore the full source even on budget failure.
        let head = pb::SceneGardenData {
            garden_furniture_info_map: take(&mut garden.garden_furniture_info_map),
            ..Default::default()
        };
        let likes = take(&mut garden.likes_num);
        let visits = take(&mut garden.access_player_num);
        let left = take(&mut garden.left_like_num);
        let prepared = self.prepare_parts(&head, garden);
        garden.garden_furniture_info_map = head.garden_furniture_info_map;
        garden.likes_num = likes;
        garden.access_player_num = visits;
        garden.left_like_num = left;
        prepared
    }

    fn prepare_parts(
        &self,
        head: &pb::SceneGardenData,
        tail: &pb::SceneGardenData,
    ) -> Option<Prepared<'_>> {
        // Charge only the immutable bytes actually retained by the layout.
        let split = head.encoded_len();
        let size = split + tail.encoded_len();
        if size > MAX_BYTES
            || self
                .used
                .fetch_update(Relaxed, Relaxed, |used| {
                    used.checked_add(size).filter(|&total| total <= self.limit)
                })
                .is_err()
        {
            self.over_budget.fetch_add(1, Relaxed);
            return None;
        }
        let mut prepared = Prepared {
            pool: self,
            bytes: Vec::new(),
            charge: size,
            split,
            served: Cell::new(false),
        };
        if prepared.bytes.try_reserve_exact(size).is_err() {
            return None;
        }
        head.encode_raw(&mut prepared.bytes);
        tail.encode_raw(&mut prepared.bytes);
        debug_assert_eq!(prepared.bytes.len(), size);
        self.prepared.fetch_add(1, Relaxed);
        Some(prepared)
    }
}

pub(crate) fn stats() -> serde_json::Value {
    serde_json::json!({
        "capacity_bytes": POOL.limit,
        "used_bytes": POOL.used.load(Relaxed),
        "prepared": POOL.prepared.load(Relaxed),
        "served": POOL.hits.load(Relaxed),
        "reused": POOL.reused.load(Relaxed),
        "over_budget": POOL.over_budget.load(Relaxed),
    })
}

struct Prepared<'a> {
    pool: &'a Pool,
    bytes: Vec<u8>,
    charge: usize,
    split: usize,
    // A single room mutex serializes all uses of this layout.
    served: Cell<bool>,
}

pub(super) struct Layout<'a> {
    prepared: &'a Prepared<'a>,
    garden: &'a pb::SceneGardenData,
}

impl Drop for Prepared<'_> {
    fn drop(&mut self) {
        self.pool.used.fetch_sub(self.charge, Relaxed);
    }
}

#[derive(Default)]
pub(super) struct Garden {
    data: pb::SceneData,
    prepared: Option<Prepared<'static>>,
}

impl Garden {
    pub(super) fn stage(mut data: pb::SceneData) -> Self {
        let prepared = data.scene_garden_data.as_mut().and_then(|garden| {
            // This field belongs exclusively to the caller's visit.
            garden.left_like_num = 0;
            POOL.prepare(garden)
        });
        Self { data, prepared }
    }

    pub(super) fn prepared(&self) -> Option<Layout<'_>> {
        Some(Layout {
            prepared: self.prepared.as_ref()?,
            garden: self.data.scene_garden_data.as_ref()?,
        })
    }

    pub(super) fn set_likes(&mut self, total: i64) {
        if let Some(garden) = &mut self.data.scene_garden_data {
            garden.likes_num = total;
        }
    }

    pub(super) fn edit(&mut self) -> &mut pb::SceneData {
        // A patch, hand preview or removal never waits for
        // re-encoding. Use the regular projection until the next staged load.
        self.prepared = None;
        &mut self.data
    }
}

impl Room {
    pub(super) fn rename_garden(&mut self, name: &str) {
        let Some(home) = self.garden.as_mut() else {
            return;
        };
        let Some(garden) = &mut home.data.scene_garden_data else {
            return;
        };
        // Field 5 is in the pre-encoded tail. A birthday-only change
        // leaves both the name and the prepared bytes intact.
        if garden.garden_name != name {
            home.prepared = None;
            name.clone_into(&mut garden.garden_name);
            self.furniture_changed();
        }
    }
}

impl Scene {
    // The caller holds the owner's housing gate. A home can still have
    // visitors while its owner is elsewhere, offline or in an instance.
    fn edit_home(&self, owner: u32, edit: impl FnOnce(&mut Room)) {
        if public_channel(owner) {
            return;
        }
        let Some(room) = self.existing_room((9999, owner)) else {
            return;
        };
        edit(&mut room.lock().unwrap());
    }

    pub(crate) fn rename_garden(&self, owner: u32, name: &str) {
        self.edit_home(owner, |room| room.rename_garden(name));
    }

    // Both vectors belong to SceneData, outside the cached SceneGardenData.
    // Restrict each edit to its own vector so it cannot stale the layout.
    fn edit_home_rows<T: Clone + PartialEq>(
        &self,
        owner: u32,
        rows: fn(&mut pb::SceneData) -> &mut Vec<T>,
        edit: impl FnOnce(&mut Vec<T>),
    ) {
        self.edit_home(owner, |room| {
            let watched = room.watching_furniture();
            let Some(garden) = room.garden.as_mut() else {
                return;
            };
            let rows = rows(&mut garden.data);
            // Only compare the edited list, and only while a round is
            // watching this version. Outfit requests can be idempotent.
            let before = watched.then(|| rows.clone());
            edit(rows);
            if before.is_some_and(|old| old != *rows) {
                room.furniture_changed();
            }
        });
    }

    pub(crate) fn patch_residents(
        &self,
        owner: u32,
        edit: impl FnOnce(&mut Vec<pb::ScenePlacedCharacter>),
    ) {
        self.edit_home_rows(owner, |data| &mut data.placed_characters, edit);
    }

    pub(crate) fn patch_room_decor(
        &self,
        owner: u32,
        edit: impl FnOnce(&mut Vec<pb::RoomDecorData>),
    ) {
        self.edit_home_rows(owner, |data| &mut data.room_decor_list, edit);
    }
}

impl std::ops::Deref for Garden {
    type Target = pb::SceneData;
    fn deref(&self) -> &Self::Target {
        &self.data
    }
}

// These are protobuf field numbers. Keep exactly one nested message for both
// the scene and the garden (some client decoders replace duplicate fields).
const NOTICE_DATA: u32 = 2;
const SCENE_GARDEN: u32 = 19;
const LIKES: u32 = 2;
const VISITS: u32 = 3;
const LEFT_LIKES: u32 = 4;

fn field_size(tag: u32, len: usize) -> usize {
    key_len(tag) + encoded_len_varint(len as u64) + len
}

fn prefix(tag: u32, len: usize, buf: &mut Vec<u8>) {
    encode_key(tag, WireType::LengthDelimited, buf);
    encode_varint(len as u64, buf);
}

// Size the scene once. Prost's outer encode_to_vec otherwise walks all
// actors and furniture again when it writes the nested length prefix.
fn encode_scene(status: i32, scene: &pb::SceneData, extra: usize) -> Vec<u8> {
    let header = pb::SceneDataNotice { status, data: None };
    let scene_size = scene.encoded_len() + extra;
    let total = header.encoded_len() + field_size(NOTICE_DATA, scene_size);
    let mut bytes = Vec::with_capacity(total);
    header.encode_raw(&mut bytes);
    prefix(NOTICE_DATA, scene_size, &mut bytes);
    scene.encode_raw(&mut bytes);
    debug_assert_eq!(bytes.len() + extra, total);
    bytes
}

pub(super) fn encode_uncached(notice: &pb::SceneDataNotice) -> Vec<u8> {
    match &notice.data {
        Some(scene) => encode_scene(notice.status, scene, 0),
        None => notice.encode_to_vec(),
    }
}

impl Layout<'_> {
    /// Keep native IDs here. Peer::send still performs the final ID mapping,
    /// capability checks, queue accounting and delivery in the usual order.
    pub(super) fn encode(&self, notice: &pb::SceneDataNotice, left: u32) -> Vec<u8> {
        let scene = notice.data.as_ref().expect("1016 projection");
        debug_assert!(scene.scene_garden_data.is_none());
        let prepared = self.prepared;
        let totals = [
            (LIKES, self.garden.likes_num),
            (VISITS, self.garden.access_player_num),
        ];
        let mut size = prepared.bytes.len();
        for (tag, value) in totals {
            if value != 0 {
                size += int64::encoded_len(tag, &value);
            }
        }
        if left != 0 {
            size += uint32::encoded_len(LEFT_LIKES, &left);
        }
        let extra = field_size(SCENE_GARDEN, size);
        let mut bytes = encode_scene(notice.status, scene, extra);
        let total = bytes.len() + extra;
        prefix(SCENE_GARDEN, size, &mut bytes);
        let (head, tail) = prepared.bytes.split_at(prepared.split);
        bytes.extend_from_slice(head);
        for (tag, value) in totals {
            if value != 0 {
                int64::encode(tag, &value, &mut bytes);
            }
        }
        if left != 0 {
            uint32::encode(LEFT_LIKES, &left, &mut bytes);
        }
        bytes.extend_from_slice(tail);
        debug_assert_eq!(bytes.len(), total);
        prepared.pool.hits.fetch_add(1, Relaxed);
        if prepared.served.replace(true) {
            prepared.pool.reused.fetch_add(1, Relaxed);
        }
        bytes
    }
}
