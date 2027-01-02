use super::*;

const PLAZA: Key = (9999, 1);
const OWNER: u32 = 1000001;

fn chair(id: i64, x: i32) -> pb::FurnitureDetailsInfo {
    pb::FurnitureDetailsInfo {
        furniture_id: id,
        furniture_item_id: 5043910,
        pos: Some(pb::Vector3 {
            x,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn layout(x: i32) -> pb::SceneData {
    pb::SceneData {
        scene_garden_data: Some(pb::SceneGardenData {
            garden_furniture_info_map: [(7, chair(7, x))].into(),
            furniture_player_map: [(7, OWNER)].into(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn snapshot(out: &mut TestOutbox) -> pb::SceneData {
    let mut packets = drain(out).into_iter().filter(|p| p.msg_id == 1016);
    let first = packets.next().unwrap();
    assert!(packets.next().is_none());
    assert_eq!(first.packet_id, 0);
    pb::SceneDataNotice::decode(first.body)
        .unwrap()
        .data
        .unwrap()
}

fn x(data: &pb::SceneData) -> i32 {
    data.scene_garden_data
        .as_ref()
        .unwrap()
        .garden_furniture_info_map[&7]
        .pos
        .unwrap()
        .x
}

#[test]
fn pause_between_edit_and_broadcast_repairs_only_the_outdated_view() {
    let scene = Scene::new();
    let (owner, _owner_out) = peer(OWNER, 1, 1);
    let (viewer, mut out) = peer(OWNER + 1, 2, 1);
    let (fresh, mut reload) = peer(OWNER + 2, 3, 1);
    scene.stage_house(PLAZA, &owner, layout(10), 0);
    for p in [&owner, &viewer, &fresh] {
        scene.join(p).unwrap();
    }
    assert_eq!(x(&snapshot(&mut out)), 10);
    drain(&mut reload);

    // The housing writer releases the membership lock before the owner's
    // response. Both viewers pause in that gap, but one reloads via 1337.
    scene.patch_garden(PLAZA, &[], |d| *d = layout(20));
    scene.set_round_room(&viewer, 37);
    scene.set_round_room(&fresh, 38);
    scene.end_instance(&fresh).unwrap();
    assert_eq!(x(&snapshot(&mut reload)), 20);
    scene.publish_room(
        PLAZA,
        1696,
        wire(pb::SceneGardenFurnitureUpdateNotice {
            status: 1,
            furniture_info: Some(chair(7, 20)),
        }),
        None,
    );
    assert!(drain(&mut out).is_empty());
    scene.set_round_room(&viewer, 0);
    assert_eq!(x(&snapshot(&mut out)), 20);
    scene.set_round_room(&fresh, 0);
    assert!(drain(&mut reload).iter().all(|p| p.msg_id != 1016));
    scene.set_round_room(&viewer, 37);
    scene.set_round_room(&viewer, 0);
    assert!(drain(&mut out).iter().all(|p| p.msg_id != 1016));
}

#[test]
fn native_home_round_tracks_layout_and_outer_lists_but_ignores_visit_counters() {
    let key = (9999, OWNER);
    for size in [127, 128] {
        let scene = Scene::new();
        let (owner, _owner_out) = peer(OWNER, 1, OWNER);
        let (visitor, mut out) = peer(OWNER + 1, 2, OWNER);
        let mut data = layout(10);
        let g = data.scene_garden_data.as_mut().unwrap();
        g.garden_name = "庭院".into();
        for id in 8..(7 + size) {
            g.garden_furniture_info_map.insert(id, chair(id, 10));
            g.furniture_player_map.insert(id, OWNER);
        }
        scene.stage_house(key, &visitor, data.clone(), 7);
        scene.join(&visitor).unwrap();
        scene.join(&owner).unwrap();
        assert_eq!(x(&snapshot(&mut out)), 10);
        scene.set_round_room(&visitor, 37);
        let g = data.scene_garden_data.as_mut().unwrap();
        g.access_player_num += 1;
        g.likes_num += 1;
        scene.stage_house(key, &owner, data, 0);
        scene.patch_room_decor(OWNER, |_| {});
        scene.patch_residents(OWNER, |_| {});
        scene.rename(&owner, "庭院", true);
        scene.set_round_room(&visitor, 0);
        assert!(drain(&mut out).iter().all(|p| p.msg_id != 1016));

        // Updating the separate decor list must keep the prepared layout
        // usable while the returning player's like budget stays private.
        let decor = pb::RoomDecorData {
            pos_id: 1,
            item_id: 3,
            decor_id: 3,
        };
        scene.patch_room_decor(OWNER, |rows| rows.push(decor));
        scene.set_round_room(&visitor, 37);
        let notice = pb::RoomDecorNotice {
            status: 1,
            decor_list: vec![decor],
        };
        scene.publish_room(key, 2750, wire(notice), None);
        scene.set_round_room(&visitor, 0);
        let returned = snapshot(&mut out);
        assert_eq!(returned.room_decor_list, [decor]);
        let g = returned.scene_garden_data.unwrap();
        assert_eq!(g.left_like_num, 7);
        assert_eq!((g.likes_num, g.access_player_num), (1, 1));

        // A new 1016 resets the notice baseline. Subsequent edits still
        // require a repair even if no observer notice is sent.
        scene.set_round_room(&visitor, 37);
        scene.end_instance(&visitor).unwrap();
        snapshot(&mut out);
        let resident = pb::ScenePlacedCharacter {
            character_id: 102001,
            furniture_id: -7,
            ..Default::default()
        };
        scene.patch_residents(OWNER, |rows| rows.push(resident.clone()));
        scene.set_round_room(&visitor, 0);
        assert_eq!(snapshot(&mut out).placed_characters, [resident]);
        scene.set_round_room(&visitor, 37);
        scene.patch_garden(key, &[], |d| {
            let g = d.scene_garden_data.as_mut().unwrap();
            g.garden_furniture_info_map.insert(7, chair(7, 30));
        });
        scene.set_round_room(&visitor, 0);
        assert_eq!(x(&snapshot(&mut out)), 30);
        scene.set_round_room(&visitor, 37);
        scene.rename(&owner, "新庭院", false);
        scene.set_round_room(&visitor, 0);
        let renamed = snapshot(&mut out).scene_garden_data.unwrap();
        assert_eq!(renamed.garden_name, "新庭院");
    }
}

#[test]
fn queued_logout_does_not_restore_public_presence_or_start_a_new_load() {
    let scene = Scene::new();
    let (owner, mut public) = peer(OWNER, 1, 1);
    let (viewer, mut out) = peer(OWNER + 1, 2, 1);
    scene.stage_house(PLAZA, &owner, layout(10), 0);
    scene.join(&owner).unwrap();
    scene.join(&viewer).unwrap();
    scene.set_round_room(&viewer, 37);
    drain(&mut public);
    drain(&mut out);
    scene.patch_garden(PLAZA, &[], |d| *d = layout(20));
    viewer.send(1010, 0, Bytes::new()).unwrap();
    scene.set_round_room(&viewer, 0);
    assert_eq!(viewer.room_team(), 37);
    assert!(drain(&mut public).is_empty());
    let packets = drain(&mut out);
    assert_eq!(packets.iter().map(|p| p.msg_id).collect::<Vec<_>>(), [1010]);
    let entry = scene.entry(&viewer).unwrap();
    assert_eq!(entry.cursor.lock().unwrap().partner_phase(), 3);
}

#[test]
fn last_removal_repairs_only_the_returning_viewer_once() {
    let scene = Scene::new();
    let (owner, mut public) = peer(OWNER, 1, 1);
    let (viewer, mut out) = peer(OWNER + 1, 2, 1);
    let (hidden, mut other) = peer(OWNER + 2, 3, 1);
    scene.stage_house(PLAZA, &owner, layout(10), 0);
    for p in [&owner, &viewer, &hidden] {
        scene.join(p).unwrap();
    }
    assert_eq!(x(&snapshot(&mut out)), 10);
    scene.set_round_room(&viewer, 37);
    scene.set_round_room(&hidden, 38);
    drain(&mut public);
    drain(&mut other);
    scene.patch_garden(PLAZA, &[-7], |d| {
        d.scene_garden_data = Some(Default::default())
    });
    scene.publish_room(
        PLAZA,
        1698,
        wire(pb::SceneGardenFurnitureRemoveNotice {
            status: 1,
            furniture_id: 7,
            item_id: 5043910,
            ..Default::default()
        }),
        None,
    );
    assert!(drain(&mut out).is_empty());
    assert_eq!(drain(&mut public)[0].msg_id, 1698);
    scene.set_round_room(&viewer, 39);
    scene.set_round_room(&viewer, 0);
    let returned = drain(&mut out);
    assert_eq!(
        returned.iter().map(|p| p.msg_id).collect::<Vec<_>>(),
        [1016, 1208]
    );
    let data = pb::SceneDataNotice::decode(returned[0].body.clone())
        .unwrap()
        .data
        .unwrap();
    assert!(data
        .scene_garden_data
        .unwrap()
        .garden_furniture_info_map
        .is_empty());
    assert_eq!(
        data.players.iter().map(|p| p.player_id).collect::<Vec<_>>(),
        [viewer.player.uid, OWNER]
    );
    let enter = pb::ServerSceneSyncDataNotice::decode(returned[1].body.clone()).unwrap();
    assert_eq!(enter.data.len(), 1);
    assert_eq!(enter.data[0].player_id, OWNER);
    // The partner projection must see the new loading window. An unchanged
    // local roster should not replay its ENTER a second time on readiness.
    {
        let entry = scene.entry(&viewer).unwrap();
        let cursor = entry.cursor.lock().unwrap();
        assert_eq!(cursor.partner_phase(), 0);
        let (key, room) = cursor.location.as_ref().unwrap();
        cursor.ready(&room.lock().unwrap(), *key, &viewer).unwrap();
        assert_eq!(cursor.partner_phase(), 3);
    }
    assert!(drain(&mut other).is_empty());
    assert_eq!(
        drain(&mut public)
            .iter()
            .map(|p| p.msg_id)
            .collect::<Vec<_>>(),
        [1208]
    );
    scene.set_round_room(&viewer, 0);
    assert!(drain(&mut out).is_empty());
    scene.set_round_room(&hidden, 0);
    assert!(snapshot(&mut other)
        .scene_garden_data
        .unwrap()
        .furniture_player_map
        .is_empty());
}

#[test]
fn restaging_identical_furniture_is_not_a_change_and_each_pause_has_its_own_version() {
    let scene = Scene::new();
    let (owner, mut a) = peer(OWNER, 1, 1);
    let (viewer, mut b) = peer(OWNER + 1, 2, 1);
    scene.stage_house(PLAZA, &owner, layout(10), 0);
    scene.join(&owner).unwrap();
    scene.join(&viewer).unwrap();
    drain(&mut b);
    scene.set_round_room(&viewer, 37);
    scene.stage_house(PLAZA, &owner, layout(10), 0);
    scene.set_round_room(&viewer, 0);
    assert!(drain(&mut b).is_empty());
    assert_eq!(
        scene
            .entry(&viewer)
            .unwrap()
            .cursor
            .lock()
            .unwrap()
            .partner_phase(),
        3
    );
    scene.set_round_room(&viewer, 37);
    scene.stage_house(PLAZA, &owner, layout(20), 0);
    scene.set_round_room(&owner, 38);
    drain(&mut a);
    scene.set_round_room(&viewer, 0);
    assert_eq!(x(&snapshot(&mut b)), 20);
    scene.set_round_room(&owner, 0);
    assert!(drain(&mut a).iter().all(|p| p.msg_id != 1016));
}

#[test]
fn a_mid_round_snapshot_replaces_the_old_channel_and_starts_tracking_the_new_one() {
    let scene = Scene::new();
    let (viewer, mut out) = peer(OWNER + 1, 2, 1);
    let (owner, _owner_out) = peer(OWNER, 1, 1);
    let stage = (1000, 1);
    scene.join(&owner).unwrap();
    scene.join(&viewer).unwrap();
    scene.set_round_room(&viewer, 37);
    scene.patch_garden(PLAZA, &[], |d| *d = layout(10));
    scene.stage_house(stage, &viewer, layout(20), 0);
    drain(&mut out);
    scene.transfer_selected(&viewer, 42, stage, 1, 0).unwrap();
    assert_eq!(x(&snapshot(&mut out)), 20);
    scene.patch_garden(PLAZA, &[], |d| *d = layout(30));
    scene.set_round_room(&viewer, 0);
    assert!(drain(&mut out).is_empty());
    scene.set_round_room(&viewer, 38);
    scene.join(&viewer).unwrap();
    assert_eq!(x(&snapshot(&mut out)), 20);
    scene.patch_garden(stage, &[], |d| *d = layout(40));
    scene.set_round_room(&viewer, 0);
    let current = snapshot(&mut out);
    assert_eq!(
        (current.scene_id, current.channel_id, x(&current)),
        (1000, 1, 40)
    );
}

#[test]
fn disconnect_and_room_recreation_cannot_transfer_a_pending_repair() {
    let scene = Scene::new();
    let (old, mut a) = peer(OWNER, 1, 1);
    scene.join(&old).unwrap();
    let original = scene.existing_room(PLAZA).unwrap();
    scene.set_round_room(&old, 37);
    scene.patch_garden(PLAZA, &[], |d| *d = layout(10));
    drain(&mut a);
    old.disconnect();
    scene.set_round_room(&old, 0);
    scene.leave(&old);
    assert!(drain(&mut a).is_empty());
    assert!(scene.existing_room(PLAZA).is_none());
    let (new, mut b) = peer(OWNER, 2, 1);
    scene.stage_house(PLAZA, &new, layout(20), 0);
    scene.join(&new).unwrap();
    assert!(!Arc::ptr_eq(
        &original,
        &scene.existing_room(PLAZA).unwrap()
    ));
    assert_eq!(x(&snapshot(&mut b)), 20);
    scene.set_round_room(&new, 37);
    scene.set_round_room(&old, 0);
    scene.set_round_room(&new, 0);
    assert!(drain(&mut b).is_empty());
}

#[test]
fn a_skipped_snapshot_does_not_advance_the_loading_baseline() {
    let scene = Scene::new();
    let (viewer, mut out) = peer(OWNER, 1, 1);
    scene.join(&viewer).unwrap();
    drain(&mut out);
    let entry = scene.entry(&viewer).unwrap();
    let cursor = entry.cursor.lock().unwrap();
    let (_, room) = cursor.location.as_ref().unwrap();
    cursor.loading.set(None);
    cursor.snapshot_tod.set(u32::MAX);
    viewer.send(1010, 0, Bytes::new()).unwrap();
    send_snapshot(&room.lock().unwrap(), PLAZA, &viewer, &cursor).unwrap();
    assert!(cursor.loading.take().is_none());
    assert_eq!(cursor.snapshot_tod.get(), u32::MAX);
    assert_eq!(
        drain(&mut out)
            .into_iter()
            .map(|frame| frame.msg_id)
            .collect::<Vec<_>>(),
        [1010]
    );
}
