use super::*;

fn sample(items: usize) -> pb::SceneGardenData {
    let mut g = pb::SceneGardenData {
        likes_num: 420,
        access_player_num: 303,
        garden_name: "樱庭".to_owned(),
        furniture_current_point_num: 8192,
        ..Default::default()
    };
    for id in 1..=items as i64 {
        let detail = pb::FurnitureDetailsInfo {
            furniture_id: id,
            furniture_item_id: 60001,
            pos: Some(pb::Vector3 {
                x: id as i32,
                ..Default::default()
            }),
            ..Default::default()
        };
        g.garden_furniture_info_map.insert(id, detail);
        g.furniture_player_map.insert(id, 1000001);
        g.other_player_furniture_info_map.insert(
            id,
            pb::SceneGardenOtherPlayerData {
                player_id: 1000001,
                furniture_info: Some(detail),
            },
        );
    }
    g.player_handing_furniture_info_map.insert(
        11,
        pb::SceneGardenOtherPlayerData {
            player_id: 1000002,
            furniture_info: None,
        },
    );
    g
}

#[test]
fn exact_budget_is_released_when_a_layout_retires() {
    let mut garden = sample(MIN_ITEMS);
    garden.left_like_num = 99;
    let source = garden.clone();
    let size = pb::SceneGardenData {
        likes_num: 0,
        access_player_num: 0,
        left_like_num: 0,
        ..garden.clone()
    }
    .encoded_len();
    let pool = Pool::new(size);
    assert!(pool.prepare(&mut sample(MIN_ITEMS - 1)).is_none());
    let one = pool.prepare(&mut garden).unwrap();
    assert_eq!(garden, source);
    assert_eq!(one.bytes.len(), size);
    assert_eq!(pool.used.load(Relaxed), size);
    assert!(pool.prepare(&mut garden).is_none());
    assert_eq!(garden, source);
    drop(one);
    assert_eq!(pool.used.load(Relaxed), 0);
    assert!(pool.prepare(&mut garden).is_some());
    assert_eq!(pool.over_budget.load(Relaxed), 1);
    assert!(Pool::new(0).prepare(&mut garden).is_none());
    assert_eq!(garden, source);
    assert_eq!(pool.hits.load(Relaxed), 0);
    assert_eq!(pool.reused.load(Relaxed), 0);
    let mut oversized = pb::SceneGardenData {
        garden_name: "x".repeat(MAX_BYTES),
        ..garden
    };
    assert!(Pool::new(REALM_BYTES).prepare(&mut oversized).is_none());
    assert_eq!(oversized.likes_num, source.likes_num);
    assert_eq!(
        oversized.garden_furniture_info_map,
        source.garden_furniture_info_map
    );
}

// A decoder may merge nested messages and replace duplicate scalars. Verify
// the garden's actual field order and uniqueness against the generated wire.
fn single_message(mut body: &[u8], wanted: u32) -> &[u8] {
    use prost::encoding::{decode_key, decode_varint, skip_field};
    let mut found = None;
    while !body.is_empty() {
        let (tag, kind) = decode_key(&mut body).unwrap();
        if tag == wanted {
            assert_eq!(kind, WireType::LengthDelimited);
            let len = decode_varint(&mut body).unwrap() as usize;
            let (part, rest) = body.split_at(len);
            assert!(found.replace(part).is_none(), "duplicate field {tag}");
            body = rest;
        } else {
            skip_field(kind, tag, &mut body, Default::default()).unwrap();
        }
    }
    found.unwrap()
}

#[test]
fn uncached_notice_matches_prost_byte_for_byte() {
    let check = |data| {
        let mut notice = pb::SceneDataNotice { status: 0, data };
        for status in [0, 1, 128, -1] {
            notice.status = status;
            assert_eq!(encode_uncached(&notice), notice.encode_to_vec());
        }
    };
    check(None);
    check(Some(pb::SceneData::default()));
    // Packed field 18 contains one-byte values. Cross both nested length boundaries.
    for n in [124, 125, 16_379, 16_380] {
        check(Some(pb::SceneData {
            flag_ids: vec![1; n],
            ..Default::default()
        }));
    }
    for garden in [
        None,
        Some(sample(0)),
        Some(sample(MIN_ITEMS - 1)),
        Some(sample(512)),
    ] {
        check(Some(pb::SceneData {
            scene_id: 9999,
            scene_garden_data: garden,
            players: vec![
                pb::ScenePlayer {
                    player_id: 1000002,
                    player_name: "访客".to_owned(),
                    ..Default::default()
                },
                pb::ScenePlayer::default(),
                pb::ScenePlayer {
                    player_id: 1000001,
                    ..Default::default()
                },
            ],
            channel_id: 1000001,
            tod_time: 86399,
            ..Default::default()
        }));
    }
}

#[test]
fn prepared_garden_round_trips_all_fields_and_varint_boundaries() {
    let pool = Pool::new(REALM_BYTES);
    let mut garden = sample(4096);
    let prepared = pool.prepare(&mut garden).unwrap();
    let mut plain = pb::SceneDataNotice {
        status: 1,
        data: Some(pb::SceneData {
            scene_id: 9999,
            channel_id: 1,
            players: vec![pb::ScenePlayer {
                player_id: 1000002,
                ..Default::default()
            }],
            room_decor_list: vec![pb::RoomDecorData {
                decor_id: 3,
                ..Default::default()
            }],
            ..Default::default()
        }),
    };
    let cases = [
        (0, 0, 0),
        (1, 127, 1),
        (127, 128, 127),
        (128, 0, 128),
        (16383, 1, 16383),
        (16384, 303, 16384),
        (i64::MAX, i64::MAX, u32::MAX),
        (i64::MIN, -1, 0),
    ];
    for (i, (likes, visits, left)) in cases.into_iter().enumerate() {
        // Successive snapshots can cross a clock varint boundary while
        // reusing the same static furniture section.
        plain.data.as_mut().unwrap().tod_time = [0, 1, 127, 128, 16383, 16384, 86399, 0][i];
        garden.likes_num = likes;
        garden.access_player_num = visits;
        garden.left_like_num = left;
        let mut reference = plain.clone();
        reference.data.as_mut().unwrap().scene_garden_data = Some(garden.clone());
        let actual = Layout {
            prepared: &prepared,
            garden: &garden,
        }
        .encode(&plain, left);
        assert_eq!(actual.len(), reference.encoded_len());
        assert_eq!(
            single_message(single_message(&actual, 2), 19),
            garden.encode_to_vec()
        );
        assert_eq!(
            pb::SceneDataNotice::decode(actual.as_slice()).unwrap(),
            reference
        );
        assert_eq!(pool.hits.load(Relaxed), i as u64 + 1);
        assert_eq!(pool.reused.load(Relaxed), i as u64);
        assert_eq!(pool.used.load(Relaxed), prepared.bytes.len());
    }
    // Preparing the same source again creates a new layout. Its first use is
    // counted in served, never in reused.
    let fresh = pool.prepare(&mut garden).unwrap();
    Layout {
        prepared: &fresh,
        garden: &garden,
    }
    .encode(&plain, 0);
    assert_eq!(pool.prepared.load(Relaxed), 2);
    assert_eq!(pool.hits.load(Relaxed), cases.len() as u64 + 1);
    assert_eq!(pool.reused.load(Relaxed), cases.len() as u64 - 1);
}

#[test]
fn staged_data_is_personalized_after_encoding_and_invalidated_on_edit() {
    use crate::profile::roster::EXPLORER;
    use crate::scene::tests::{drain, peer};
    let scene = Scene::new();
    let key = (9999, 1);
    let (mut a, mut ar) = peer(1000001, 1, 1);
    let (b, mut br) = peer(1000002, 2, 1);
    a.resource_version = "5099-03-01-06-20-13".into();
    let staged = pb::SceneData {
        scene_garden_data: Some(pb::SceneGardenData {
            left_like_num: 99,
            ..sample(MIN_ITEMS)
        }),
        placed_characters: vec![pb::ScenePlacedCharacter {
            character_id: EXPLORER,
            furniture_id: 7,
            ..Default::default()
        }],
        ..Default::default()
    };
    let read = |out: &mut crate::network::TestOutbox| {
        let rows = drain(out);
        let i = rows.iter().position(|p| p.msg_id == 1016).unwrap();
        pb::SceneDataNotice::decode(rows[i].body.clone())
            .unwrap()
            .data
            .unwrap()
    };
    scene.stage_house(key, &a, staged, 7);
    let room = scene.existing_room(key).unwrap();
    let ready = || {
        room.lock()
            .unwrap()
            .garden
            .as_ref()
            .unwrap()
            .prepared()
            .is_some()
    };
    assert_eq!(ready(), POOL.limit != 0);
    scene.join(&a).unwrap();
    let first = read(&mut ar);
    assert_eq!(first.placed_characters.len(), 1);
    assert_eq!(first.scene_garden_data.unwrap().left_like_num, 7);

    // The current alias generation must win, even if it changed after staging.
    crate::identities::with_test_aliases(&[(1000001, 1500001, 1700001)], || {
        scene.join(&b).unwrap();
        let second = read(&mut br);
        assert_eq!(second.players[0].player_id, b.player.uid);
        assert_eq!(second.players[1].player_id, 1500001);
        assert!(second.placed_characters.is_empty());
        let g = second.scene_garden_data.unwrap();
        assert_eq!(g.left_like_num, 0);
        assert_eq!(g.furniture_player_map[&7], 1500001);
        assert_eq!(g.other_player_furniture_info_map[&7].player_id, 1500001);
    });
    assert!(scene.update_garden_likes(key, &a, 6, Some(52)));
    assert_eq!(ready(), POOL.limit != 0);
    scene.join(&a).unwrap();
    let changed = read(&mut ar).scene_garden_data.unwrap();
    assert_eq!((changed.left_like_num, changed.likes_num), (6, 52));
    scene.join(&b).unwrap();
    let unchanged = read(&mut br).scene_garden_data.unwrap();
    assert_eq!((unchanged.left_like_num, unchanged.likes_num), (0, 52));

    scene.stage_house(
        key,
        &b,
        pb::SceneData {
            scene_garden_data: Some(sample(MIN_ITEMS)),
            ..Default::default()
        },
        1,
    );
    assert_eq!(ready(), POOL.limit != 0);
    scene.patch_garden(key, &[7], |data| {
        let g = data.scene_garden_data.as_mut().unwrap();
        g.garden_furniture_info_map.remove(&7);
        g.furniture_player_map.remove(&7);
        g.other_player_furniture_info_map.remove(&7);
    });
    assert!(!ready());
    scene.join(&b).unwrap();
    let edited = read(&mut br).scene_garden_data.unwrap();
    assert!(!edited.garden_furniture_info_map.contains_key(&7));
    assert_eq!(edited.left_like_num, 1);
    scene.patch_garden(key, &[], |data| data.scene_garden_data = None);
    assert!(room.lock().unwrap().garden.is_none());
    scene.leave(&a);
    scene.leave(&b);
}

const EDITOR: &str = "2026-11-25-19-54-41";

fn read_1016(out: &mut crate::network::TestOutbox) -> pb::SceneData {
    let packet = crate::scene::tests::drain(out)
        .into_iter()
        .find(|p| p.msg_id == 1016)
        .unwrap();
    pb::SceneDataNotice::decode(packet.body)
        .unwrap()
        .data
        .unwrap()
}

#[test]
fn private_likes_survive_reentry_and_a_later_furniture_edit_with_or_without_cache() {
    use crate::scene::tests::peer;
    let scene = Scene::new();
    let key = (9999, 1000001);
    for size in [MIN_ITEMS - 1, MIN_ITEMS] {
        let (a, mut ar) = peer(1000002, 1, key.1);
        let (b, mut br) = peer(1000003, 2, key.1);
        let data = pb::SceneData {
            scene_garden_data: Some(sample(size)),
            ..Default::default()
        };
        scene.stage_house(key, &a, data.clone(), 7);
        scene.join(&a).unwrap();
        scene.stage_house(key, &b, data, 2);
        scene.join(&b).unwrap();
        let read = |out: &mut crate::network::TestOutbox| {
            let g = read_1016(out).scene_garden_data.unwrap();
            (g.likes_num, g.left_like_num)
        };
        assert_eq!(read(&mut ar), (420, 7));
        assert_eq!(read(&mut br), (420, 2));
        let room = scene.existing_room(key).unwrap();
        let cached = || {
            let room = room.lock().unwrap();
            room.garden
                .as_ref()
                .unwrap()
                .prepared()
                .map(|layout| (layout.prepared.bytes.as_ptr(), layout.prepared.charge))
        };
        let old = cached();
        assert_eq!(old.is_some(), size >= MIN_ITEMS && POOL.limit != 0);
        let team = scene.actor_snapshot(&a).unwrap().team.unwrap();
        scene.start_instance(&a, 33, team).unwrap();
        assert!(scene.update_garden_likes(key, &b, 1, Some(421)));
        assert_eq!(cached(), old);
        scene.end_instance(&a).unwrap();
        assert_eq!(read(&mut ar), (421, 7));
        scene.join(&b).unwrap();
        assert_eq!(read(&mut br), (421, 1));
        scene.patch_garden(key, &[], |d| {
            d.scene_garden_data
                .as_mut()
                .unwrap()
                .player_handing_furniture_info_map
                .clear();
        });
        assert!(cached().is_none());
        scene.join(&a).unwrap();
        assert_eq!(read(&mut ar), (421, 7));
        scene.leave(&a);
        scene.leave(&b);
    }
}

fn house_with_residents(ids: &[u32]) -> pb::SceneData {
    let mut info = sample(MIN_ITEMS);
    for id in [1, 2] {
        info.garden_furniture_info_map
            .get_mut(&id)
            .unwrap()
            .furniture_item_id = 5043910;
        info.other_player_furniture_info_map.remove(&id);
    }
    pb::SceneData {
        placed_characters: ids
            .iter()
            .enumerate()
            .map(|(i, &character_id)| pb::ScenePlacedCharacter {
                character_id,
                furniture_id: -(i as i64 + 1),
                seat_id: 0,
                ..Default::default()
            })
            .collect(),
        scene_garden_data: Some(info),
        ..Default::default()
    }
}

#[test]
fn resident_and_decor_edits_keep_layout_until_the_home_name_changes() {
    use crate::scene::tests::peer;
    let scene = Scene::new();
    let key = (9999, 1000001);
    let (owner, _owner_out) = peer(key.1, 1, key.1);
    let (visitor, mut out) = peer(1000002, 2, key.1);
    scene.stage_house(key, &visitor, house_with_residents(&[]), 7);
    scene.join(&visitor).unwrap();
    let mut expected = read_1016(&mut out).scene_garden_data.unwrap();
    let room = scene.existing_room(key).unwrap();
    let cached = || {
        let room = room.lock().unwrap();
        room.garden.as_ref().unwrap().prepared().map(|layout| {
            assert!(layout.prepared.served.get());
            layout.prepared.bytes.as_ptr()
        })
    };
    let original = cached();
    assert_eq!(original.is_some(), POOL.limit != 0);
    scene.join(&owner).unwrap();
    scene.rename(&owner, &expected.garden_name, true);
    let resident = house_with_residents(&[102001]).placed_characters.remove(0);
    let decor = pb::RoomDecorData {
        decor_id: 3,
        pos_id: 1,
        item_id: 3,
    };
    scene.patch_residents(key.1, |rows| rows.push(resident.clone()));
    scene.patch_room_decor(key.1, |rows| rows.push(decor));
    scene.end_instance(&visitor).unwrap();
    let updated = read_1016(&mut out);
    assert_eq!(updated.placed_characters, [resident]);
    assert_eq!(updated.room_decor_list, [decor]);
    assert_eq!(updated.scene_garden_data.as_ref(), Some(&expected));
    assert_eq!(cached(), original);
    scene.rename(&owner, "新樱庭", false);
    assert!(cached().is_none());
    scene.end_instance(&visitor).unwrap();
    let updated = read_1016(&mut out);
    expected.garden_name = "新樱庭".into();
    assert_eq!(expected.left_like_num, 7);
    assert_eq!(updated.scene_garden_data.unwrap(), expected);
    let actor = updated
        .players
        .iter()
        .find(|p| p.player_id == key.1)
        .unwrap();
    assert_eq!(actor.player_name, expected.garden_name);
    scene.leave(&visitor);
    scene.leave(&owner);
}

#[test]
fn rename_reaches_visitors_before_join_while_away_and_inside_an_instance() {
    use crate::scene::tests::peer;
    let scene = Scene::new();
    let key = (9999, 1000001);
    let (owner, _owner_out) = peer(key.1, 1, 1);
    let (visitor, mut out) = peer(1000002, 2, key.1);
    let data = pb::SceneData {
        scene_garden_data: Some(sample(MIN_ITEMS - 1)),
        ..Default::default()
    };
    scene.stage_house(key, &visitor, data, 3);
    scene.join(&visitor).unwrap();
    let mut expected = read_1016(&mut out).scene_garden_data.unwrap();
    let mut check = |name: &str| {
        scene.end_instance(&visitor).unwrap();
        expected.garden_name = name.into();
        assert_eq!(read_1016(&mut out).scene_garden_data.unwrap(), expected);
    };
    scene.rename(&owner, "登录前", false);
    check("登录前");
    scene.join(&owner).unwrap();
    scene.rename(&owner, "广场", false);
    check("广场");
    scene.transfer_selected(&owner, 1, key, 1, 0).unwrap();
    let team = scene.actor_snapshot(&owner).unwrap().team.unwrap();
    scene.start_instance(&owner, 33, team).unwrap();
    scene.rename(&owner, "副本中", false);
    check("副本中");
    scene.end_instance(&owner).unwrap();
    assert_eq!(scene.actor_snapshot(&owner).unwrap().player_name, "副本中");
    scene.leave(&owner);
    scene.rename_garden(key.1, "离线改名");
    check("离线改名");
    let (new_owner, _new_out) = peer(key.1, 3, 1);
    scene.join(&new_owner).unwrap();
    scene.rename(&owner, "旧连接", false);
    check("离线改名");
    scene.leave(&new_owner);
    scene.leave(&visitor);
    scene.rename_garden(key.1, "无人");
    assert!(scene.existing_room(key).is_none());
}

#[test]
fn resident_snapshot_keeps_the_original_occupant_and_has_unique_keys() {
    use crate::scene::tests::peer;
    let key = (9999, 1000001);
    let scene = Scene::new();
    let real = house_with_residents(&[102001, 102003]);
    for (i, label) in [EDITOR, "5072-07-23-21-41-38"].into_iter().enumerate() {
        let (mut p, mut rx) = peer(1000001 + i as u32, i as u64 + 1, key.1);
        p.resource_version = label.into();
        scene.stage_house(key, &p, real.clone(), 0);
        scene.join(&p).unwrap();
        let displayed = read_1016(&mut rx).placed_characters;
        let mut keys = std::collections::HashSet::new();
        assert!(
            displayed.iter().all(|c| keys.insert(c.character_id)),
            "{displayed:?}"
        );
        assert!(displayed.contains(&real.placed_characters[0]));
        if label != EDITOR {
            assert_eq!(displayed, real.placed_characters);
        }
        scene.leave(&p);
    }
}

#[test]
fn resident_recall_removes_the_id_that_1016_displayed() {
    use crate::scene::tests::{drain, peer};
    let key = (9999, 1000001);
    let scene = Scene::new();
    let (mut p, mut rx) = peer(key.1, 1, key.1);
    p.resource_version = EDITOR.into();
    scene.stage_house(key, &p, house_with_residents(&[102003]), 0);
    scene.join(&p).unwrap();
    let mut displayed = read_1016(&mut rx).placed_characters;
    scene.patch_residents(key.1, Vec::clear);
    scene.publish_room(
        key,
        2628,
        pb::GardenPlaceCharacterNotice {
            status: 1,
            remove_character_id: 102003,
            ..Default::default()
        }
        .encode_to_vec()
        .into(),
        None,
    );
    for packet in drain(&mut rx).into_iter().filter(|p| p.msg_id == 2628) {
        let update = pb::GardenPlaceCharacterNotice::decode(packet.body).unwrap();
        displayed.retain(|row| row.character_id != update.remove_character_id);
    }
    assert!(displayed.is_empty(), "orphaned after 2628: {displayed:?}");
    scene.leave(&p);
}

#[test]
fn label_only_alias_and_repeated_staging_preserve_a_private_garden() {
    use crate::scene::tests::peer;
    let scene = Scene::new();
    let key = (9999, 1000001);
    let label = 3900000014;
    let (a, mut ar) = peer(key.1, 1, key.1);
    let (b, mut br) = peer(1000002, 2, key.1);
    crate::identities::with_test_aliases(&[(key.1, key.1, label)], || {
        let mut data = house_with_residents(&[]);
        let before = data.scene_garden_data.clone().unwrap();
        scene.stage_house(key, &a, data.clone(), 0);
        scene.join(&a).unwrap();
        let own = read_1016(&mut ar);
        assert_eq!(
            (own.channel_id, own.channel_label, own.players[0].player_id),
            (key.1, label, key.1)
        );
        assert_eq!(own.scene_garden_data.unwrap(), before);
        data.scene_garden_data.as_mut().unwrap().access_player_num += 1;
        scene.stage_house(key, &b, data.clone(), 7);
        scene.join(&b).unwrap();
        let guest = read_1016(&mut br);
        assert_eq!(
            (
                guest.channel_id,
                guest.channel_label,
                guest.players[0].player_id
            ),
            (key.1, label, b.player.uid)
        );
        let mut latest = data.scene_garden_data.unwrap();
        latest.left_like_num = 7;
        assert_eq!(guest.scene_garden_data.unwrap(), latest);
        scene.end_instance(&a).unwrap();
        latest.left_like_num = 0;
        assert_eq!(read_1016(&mut ar).scene_garden_data.unwrap(), latest);
        scene.rename_garden(key.1, "按内部标识更新");
        scene.end_instance(&b).unwrap();
        let renamed = read_1016(&mut br);
        assert_eq!((renamed.channel_id, renamed.channel_label), (key.1, label));
        latest.garden_name = "按内部标识更新".into();
        latest.left_like_num = 7;
        assert_eq!(renamed.scene_garden_data.unwrap(), latest);
        scene.leave(&b);
        scene.leave(&a);
    });
}
