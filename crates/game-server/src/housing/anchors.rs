//! Fixed ChairController indices are local to a scene. Positions in a prefab's
//! Seats array are zero-based. Furniture and outfit seats are resolved separately.
use super::{private, Key, LIVE_STAGE, PLAZA};
use std::collections::HashMap;

pub(super) struct Anchors {
    home: HashMap<i64, i32>,
}

impl Anchors {
    pub(super) fn new(home: HashMap<i64, i32>) -> Self {
        Self { home }
    }

    pub(super) fn home_ids(&self) -> impl Iterator<Item = i64> + '_ {
        self.home.keys().copied()
    }

    pub(super) fn seats(&self, key: Key, id: i64) -> Option<i32> {
        if key.0 == PLAZA {
            return self.home.get(&id).copied().or_else(|| theme(key, id));
        }
        // CN scenes, 2026-10-21 through 2026-11-25. Use instantiated IDs,
        // not the uninstantiated shared furniture prefabs.
        match (key.0, id) {
            (1 | 3, 1) | (4, 6) => Some(1),
            (2, 1) | (4, 1..=5) => Some(3),
            (5, 1..=13) => Some([1, 1, 3, 1, 1, 2, 3, 1, 2, 1, 2, 3, 2][id as usize - 1]),
            (5, 10005) => Some(2),
            (LIVE_STAGE, 1..=24) | (1002, 1..=23) => Some(1),
            (1001, 10001..=10004) => Some([3, 2, 3, 1][id as usize - 10001]),
            (1003, 7) => Some(2),
            (1003, 1..=64) => Some(1),
            _ => None,
        }
    }
}

// A home uses the plaza base scene but none of the public festivities.
// The cake's single seats 10084..10089 also identify four-seat gondolas.
fn theme(key: Key, id: i64) -> Option<i32> {
    if private(key.1) {
        return None;
    }
    match id {
        10016 | 10017 => Some(3),
        30001 | 30004 | 130001 => Some(2),
        10015
        | 10018
        | 10075..=10078
        | 20025
        | 30002
        | 30003
        | 130002..=130004
        | 210001..=210003
        | 220001..=220005
        | 230001..=230008
        | 240001..=240015 => Some(1),
        _ => ferris_wheel_seats(key, id),
    }
}

// HomeChairSeats covers only the base map. The CN HomeStage/摩天轮 bundle
// (a8fa12ad6f1622f2cd6a0da2d3a8cda9) has seven prefabs, each with 15 four-seat
// gondolas followed by six single chairs. Preserve the prefab's full Index on
// the wire and in room snapshots, including across changes of the daily stage.
fn ferris_wheel_seats(key: Key, chair_id: i64) -> Option<i32> {
    const FIRST: i64 = 10_084;
    const PER_STAGE: i64 = 21;
    if key.0 != PLAZA || !(FIRST..FIRST + 7 * PER_STAGE).contains(&chair_id) || private(key.1) {
        return None;
    }
    let index = (chair_id - FIRST) % PER_STAGE;
    Some(if index < 15 { 4 } else { 1 })
}

#[test]
fn ferris_wheel_chair_limits_match_the_seven_plaza_prefabs() {
    let plaza = (PLAZA, 1);
    // Base, day 1, day 2, days 3–6, day 7, day 8, day 9.
    for first in [10084, 10189, 10147, 10210, 10168, 10105, 10126] {
        for chair in first..first + 15 {
            assert_eq!(ferris_wheel_seats(plaza, chair), Some(4));
        }
        for chair in first + 15..first + 21 {
            assert_eq!(ferris_wheel_seats(plaza, chair), Some(1));
        }
    }
    for id in [i64::MIN, -10126, 0, 83, 10083, 10231, i64::MAX] {
        assert_eq!(ferris_wheel_seats(plaza, id), None);
    }
    assert_eq!(ferris_wheel_seats((LIVE_STAGE, 1), 10126), None);
    assert_eq!(ferris_wheel_seats((PLAZA, 1_000_001), 10126), None);
}

#[test]
fn anchors_are_scoped_to_the_scene_and_theme() {
    let catalog = Anchors::new([(1, 2), (58, 3)].into());
    for (scene, count) in [
        (1, 1),
        (2, 3),
        (3, 1),
        (4, 3),
        (5, 1),
        (1000, 1),
        (1002, 1),
        (1003, 1),
        (PLAZA, 2),
    ] {
        assert_eq!(catalog.seats((scene, 1), 1), Some(count));
    }
    assert_eq!(catalog.seats((1001, 1), 1), None);
    assert_eq!(catalog.seats((1003, 1), 7), Some(2));
    assert_eq!(catalog.seats((1000, 1), 58), None);
    assert_eq!(catalog.seats((PLAZA, 1000001), 58), Some(3));
    for (id, count) in [
        (10017, 3),
        (10075, 1),
        (20025, 1),
        (30004, 2),
        (130001, 2),
        (210003, 1),
        (220005, 1),
        (230008, 1),
        (240015, 1),
    ] {
        assert_eq!(catalog.seats((PLAZA, 1), id), Some(count));
        assert_eq!(catalog.seats((PLAZA, 1000001), id), None);
    }
}
