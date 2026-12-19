//! Daily visible emotion points, independent of permanent fragment pickups.
use super::{scene_from_moon_id, world};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    sync::{LazyLock, RwLock},
};

const FIXED_EMOTION_SCENE: u32 = 1003;
const DAILY_EMOTION_COUNT: usize = 6;

static EMOTION_POOLS: LazyLock<BTreeMap<u32, Vec<u32>>> = LazyLock::new(|| {
    let mut pools: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for &(id, kind) in &world::DIRECTORY.collections {
        if kind == 11 {
            if let Some(scene) = scene_from_moon_id(id) {
                pools.entry(scene).or_default().push(id);
            }
        }
    }
    pools
});

fn rotation_order(day: i64, group: &[u8], id: u32) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"emotion-moon:");
    hash.update(day.to_be_bytes());
    hash.update(group);
    hash.update(id.to_be_bytes());
    hash.finalize().into()
}

fn rotating_scene(day: i64) -> Option<u32> {
    EMOTION_POOLS
        .iter()
        .filter(|&(&scene, ids)| scene != FIXED_EMOTION_SCENE && ids.len() >= DAILY_EMOTION_COUNT)
        .map(|(&scene, _)| scene)
        .min_by_key(|&scene| rotation_order(day, b"scene", scene))
}

struct Rotation {
    day: i64,
    scene: Option<u32>,
    ids: Vec<u32>,
}

impl Rotation {
    fn new(day: i64) -> Self {
        let scene = rotating_scene(day);
        let mut ids = scene
            .and_then(|id| EMOTION_POOLS.get(&id))
            .cloned()
            .unwrap_or_default();
        ids.sort_by_cached_key(|&id| rotation_order(day, b"point", id));
        ids.truncate(DAILY_EMOTION_COUNT);
        ids.sort_unstable();
        Self { day, scene, ids }
    }

    fn points(&self, scene: u32) -> Vec<u32> {
        if self.scene == Some(scene) {
            self.ids.clone()
        } else {
            Vec::new()
        }
    }
}

// One schedule per realm day. Only the calling player's interactions are private.
pub(super) fn active_emotion_ids(scene: u32, day: i64) -> Vec<u32> {
    if scene == FIXED_EMOTION_SCENE {
        return EMOTION_POOLS.get(&scene).cloned().unwrap_or_default();
    }
    static ACTIVE: RwLock<Option<Rotation>> = RwLock::new(None);
    {
        let current = ACTIVE.read().unwrap();
        if let Some(rotation) = current.as_ref().filter(|r| r.day == day) {
            return rotation.points(scene);
        }
    }
    let mut current = ACTIVE.write().unwrap();
    if current.as_ref().is_none_or(|r| r.day != day) {
        *current = Some(Rotation::new(day));
    }
    current.as_ref().unwrap().points(scene)
}
