use super::*;

#[test]
fn login_clock_does_not_override_a_snapshot_in_an_active_show() {
    let scene = Scene::new();
    let (player, mut out) = peer(1000001, 1, 1);
    scene.join(&player).unwrap();
    drain(&mut out);
    let show_time = (tod() + 3600) % 86400;
    scene
        .entry(&player)
        .unwrap()
        .cursor
        .lock()
        .unwrap()
        .snapshot_tod
        .set(show_time);
    scene.finish_login(&player).unwrap();
    let notices = drain(&mut out);
    assert_eq!(notices.len(), 2);
    let clock = pb::ServerSceneSyncDataNotice::decode(notices[1].body.clone()).unwrap();
    let clock = &clock.data[0].server_data[0];
    assert_eq!((clock.action_type, clock.tod_time), (20, show_time));
}

#[test]
fn batched_movement_keeps_latest_position_and_rotation_for_reconnect() {
    let scene = Scene::new();
    let (p, mut out) = peer(1000001, 1, 1);
    scene.join(&p).unwrap();
    drain(&mut out);
    let position = |x| {
        Some(pb::Vector3 {
            x,
            ..Default::default()
        })
    };
    let updates = pb::PlayerRecorderData {
        char_recorder_data_lst: vec![
            pb::CharacterRecorderData {
                char_id: 101001,
                pos: position(1),
                rot: position(2),
                ..Default::default()
            },
            pb::CharacterRecorderData {
                char_id: 101001,
                data_lst: vec![
                    pb::SyncRecorderProperty {
                        sync_type: 1,
                        pos: position(3),
                        ..Default::default()
                    },
                    pb::SyncRecorderProperty {
                        sync_type: 1,
                        pos: position(4),
                        ..Default::default()
                    },
                    pb::SyncRecorderProperty {
                        sync_type: 1,
                        is_static: true,
                        pos: position(5),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            pb::CharacterRecorderData {
                char_id: 101002,
                pos: position(6),
                rot: position(7),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    scene
        .handle(
            &p,
            &request(
                1203,
                pb::PlayerSceneRecordReq {
                    data: Some(updates.clone()),
                },
            ),
        )
        .unwrap();
    let (_, _, pos, rot) = scene.pose(&p).unwrap();
    assert_eq!(pb::Vector3::decode(pos).unwrap().x, 4);
    assert_eq!(pb::Vector3::decode(rot).unwrap().x, 2);
    let notice = pb::PlayerSceneSyncDataNotice::decode(out.try_recv().unwrap().body).unwrap();
    assert_eq!(notice.data[0].data, [updates]);
}

#[test]
fn stalled_listener_does_not_interrupt_a_full_room_stream() {
    let scene = Scene::new();
    let (source, mut source_out) = peer(1000001, 1, 1);
    let (healthy, mut healthy_out) = peer(1000002, 2, 1);
    let (stalled, mut stalled_out) = peer(1000003, 3, 1);
    for p in [&stalled, &source, &healthy] {
        scene.join(p).unwrap();
    }
    for out in [&mut source_out, &mut healthy_out, &mut stalled_out] {
        drain(out);
    }
    let mut movement = request(
        1203,
        pb::PlayerSceneRecordReq {
            data: Some(pb::PlayerRecorderData {
                char_recorder_data_lst: vec![pb::CharacterRecorderData {
                    char_id: 101001,
                    ..Default::default()
                }],
                ..Default::default()
            }),
        },
    );
    for i in 1..=1024 {
        movement.packet_id = i;
        scene.handle(&source, &movement).unwrap();
        for out in [&mut source_out, &mut healthy_out] {
            let notice = drain(out);
            assert_eq!(notice.last().unwrap().msg_id, 1206);
            assert_eq!(notice.iter().filter(|f| f.msg_id == 1206).count(), 1);
        }
    }
    assert!(stalled.is_disconnected());
    assert!(!source.is_disconnected() && !healthy.is_disconnected());
    scene
        .handle(&healthy, &request(1007, pb::PlayerPingReq::default()))
        .unwrap();
    assert_eq!(healthy_out.try_recv().unwrap().msg_id, 1008);
}

#[test]
fn fishing_clock_reads_cannot_acknowledge_a_fireworks_transition() {
    use crate::management::fireworks;
    use std::sync::atomic::Ordering;
    let (p, _out) = peer(1000001, 1, 1);
    let playing = pb::FireworksInfo {
        fireworks_id: 10000,
        fireworks_start_time: 1800000000,
        fireworks_duration_time: 480,
    };
    fireworks::snapshot_sent(&p, 1, Some(playing));
    let before = p.fireworks_show.load(Ordering::Relaxed);
    assert_ne!(before, 0);
    assert_eq!(fireworks::snapshot(&p, (9999, 1), true, 123), (None, 123));
    assert_eq!(fireworks::snapshot(&p, (100, 1), false, 345), (None, 345));
    assert_eq!(p.fireworks_show.load(Ordering::Relaxed), before);
    fireworks::snapshot_sent(&p, 1, None);
    assert_eq!(p.fireworks_show.load(Ordering::Relaxed), 0);
}

fn indexed(scene: &Scene) -> usize {
    scene.rooms.keys_matching(|_| true).count()
}

#[test]
fn one_player_crossing_128_channels_keeps_one_indexed_room() {
    let scene = Scene::new();
    let (player, mut out) = peer(1000001, 1, 1);
    scene.join(&player).unwrap();
    drain(&mut out);
    for channel in 2..=129 {
        let previous = (9999, channel - 1);
        // A broadcaster can be holding the old handle across the final exit.
        let held = scene.existing_room(previous).unwrap();
        scene
            .transfer_selected(&player, channel, (9999, channel), 1, 0)
            .unwrap();
        assert!(held.lock().unwrap().members.is_empty());
        assert!(scene.existing_room(previous).is_none());
        assert_eq!(indexed(&scene), 1);
        let packets = drain(&mut out);
        assert_eq!((packets[0].msg_id, packets[1].msg_id), (1202, 1016));
    }
    scene.leave(&player);
    assert_eq!(indexed(&scene), 0);
}

fn garden() -> pb::SceneData {
    pb::SceneData {
        scene_garden_data: Some(pb::SceneGardenData {
            furniture_player_map: [(77, 1000001)].into(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn snapshot_garden(out: &mut TestOutbox) -> pb::SceneGardenData {
    let packet = drain(out).into_iter().find(|p| p.msg_id == 1016).unwrap();
    pb::SceneDataNotice::decode(packet.body)
        .unwrap()
        .data
        .unwrap()
        .scene_garden_data
        .unwrap()
}

#[test]
fn staged_entrance_and_private_visit_survive_the_last_public_departure() {
    let scene = Scene::new();
    let key = (9999, 1);
    let (a, _out) = peer(1000001, 1, 1);
    let (b, mut out) = peer(1000002, 2, 1);
    scene.join(&a).unwrap();
    let original = scene.existing_room(key).unwrap();
    scene.stage_house(key, &b, garden(), 7);
    scene.leave(&a);
    scene.join(&b).unwrap();
    assert!(Arc::ptr_eq(&original, &scene.existing_room(key).unwrap()));
    let first = snapshot_garden(&mut out);
    assert_eq!(first.left_like_num, 7);
    assert_eq!(first.furniture_player_map[&77], a.player.uid);
    let team = scene.actor_snapshot(&b).unwrap().team.unwrap();
    scene.start_instance(&b, 33, team.clone()).unwrap();
    assert!(original.lock().unwrap().members.is_empty());
    scene.publish_room(key, 1208, presence(0, 20, None), None);
    assert!(drain(&mut out).is_empty());
    scene.end_instance(&b).unwrap();
    let returned = snapshot_garden(&mut out);
    assert_eq!(returned.left_like_num, 7);
    assert_eq!(returned.furniture_player_map, first.furniture_player_map);
    scene.start_instance(&b, 34, team).unwrap();
    scene.leave(&b);
    assert_eq!(indexed(&scene), 0);
}

#[test]
fn committed_likes_survive_private_reentry_without_sharing_the_visitor_budget() {
    let scene = Scene::new();
    let key = (9999, 1000001);
    let (a, mut ar) = peer(1000002, 1, key.1);
    let (b, mut br) = peer(1000003, 2, key.1);
    scene.stage_house(key, &a, garden(), 7);
    scene.join(&a).unwrap();
    scene.stage_house(key, &b, garden(), 2);
    scene.join(&b).unwrap();
    drain(&mut ar);
    drain(&mut br);
    assert!(scene.update_garden_likes(key, &a, 6, Some(42)));
    let team = scene.actor_snapshot(&a).unwrap().team.unwrap();
    scene.start_instance(&a, 33, team.clone()).unwrap();
    scene.start_instance(&a, 33, team).unwrap();
    scene.join(&b).unwrap();
    let other = snapshot_garden(&mut br);
    assert_eq!((other.left_like_num, other.likes_num), (2, 42));
    scene.end_instance(&a).unwrap();
    let returned = snapshot_garden(&mut ar);
    assert_eq!((returned.left_like_num, returned.likes_num), (6, 42));
    scene.transfer_selected(&a, 3, (9999, 1), 1, 0).unwrap();
    assert!(!scene.update_garden_likes(key, &a, 5, Some(43)));
    assert_eq!(snapshot_garden(&mut ar).left_like_num, 0);
    scene.leave(&a);
    scene.leave(&b);
    assert_eq!(indexed(&scene), 0);
}

#[test]
fn failed_login_and_late_disconnect_cannot_pin_or_evict_another_session() {
    let scene = Scene::new();
    let key = (9999, 1);
    let (old, _out) = peer(1000001, 1, 1);
    scene.stage_house(key, &old, garden(), 1);
    // A profile load may fail before a cursor exists.
    scene.leave(&old);
    assert_eq!(indexed(&scene), 0);
    scene.stage_house(key, &old, garden(), 2);
    old.disconnect();
    assert!(scene.join(&old).is_err());
    scene.leave(&old);
    assert_eq!(indexed(&scene), 0);

    let (replacement, mut out) = peer(old.player.uid, 2, 1);
    scene.stage_house(key, &replacement, garden(), 3);
    scene.leave(&old);
    scene.join(&replacement).unwrap();
    assert_eq!(snapshot_garden(&mut out).left_like_num, 3);
    scene.leave(&replacement);
    assert_eq!(indexed(&scene), 0);
}

#[test]
fn concurrent_exits_do_not_strand_or_unindex_a_new_entrant() {
    let scene = Scene::new();
    let key = (9999, 1);
    let (a, _first) = peer(1000001, 1, 1);
    let (b, _second) = peer(1000002, 2, 1);
    let (c, _new) = peer(1000003, 3, 1);
    scene.join(&a).unwrap();
    scene.join(&b).unwrap();
    let scanner = scene.existing_room(key).unwrap();
    let barrier = std::sync::Barrier::new(3);
    std::thread::scope(|threads| {
        for player in [&a, &b] {
            let (scene, barrier) = (&scene, &barrier);
            threads.spawn(move || {
                barrier.wait();
                scene.leave(player);
            });
        }
        barrier.wait();
        scene.join(&c).unwrap();
    });
    let room = scene.existing_room(key).unwrap();
    let members: Vec<_> = room.lock().unwrap().members.keys().copied().collect();
    assert_eq!(members, [c.player.uid]);
    for world in [false, true] {
        let chat = scene.chat_channel(1, world);
        let chat = chat.lock().unwrap();
        assert_eq!(chat.members.len(), 1);
        assert_eq!(chat.members[&c.player.uid].generation, c.generation);
    }
    scene.leave(&c);
    assert!(scanner.lock().unwrap().members.is_empty());
    assert_eq!(indexed(&scene), 0);
}

fn life_notice(packet: &Packet, expected_id: u32, dead: bool) {
    assert_eq!((packet.msg_id, packet.packet_id), (1208, 0));
    let msg = pb::ServerSceneSyncDataNotice::decode(packet.body.clone()).unwrap();
    let action = &msg.data[0].server_data[0];
    assert_eq!(action.action_type, 8);
    let lead = action
        .player
        .as_ref()
        .unwrap()
        .team
        .as_ref()
        .unwrap()
        .char1
        .as_ref()
        .unwrap();
    assert_eq!((lead.char_id, lead.is_dead), (expected_id, dead));
}

#[test]
fn life_and_buff_fanout_share_each_view_and_preserve_round_and_queue_order() {
    let scene = Scene::new();
    let mut peers: Vec<_> = (0..5).map(|i| peer(1000001 + i, i.into(), 1)).collect();
    for (player, _) in &mut peers[..2] {
        player.resource_version = Arc::from("6000-01-01-00-00-00");
    }
    for (player, _) in &peers {
        scene.join(player).unwrap();
    }
    scene.set_round_room(&peers[4].0, 77);
    scene
        .update_actor(&peers[0].0, 4, |view| {
            view.team.as_mut().unwrap().char1.as_mut().unwrap().char_id = 202003;
        })
        .unwrap();
    for (_, out) in &mut peers {
        drain(out);
    }
    let source = &peers[0].0;
    scene.publish_life(source, 0, &[202003]).unwrap();
    scene.publish_life(source, -1, &[]).unwrap();
    scene.consumable_change(source, 2, &[7001], true).unwrap();
    let actor = scene.actor_snapshot(source).unwrap();
    assert!(actor.team.unwrap().char1.unwrap().is_dead);
    assert_eq!(actor.food_buff_ids, [7001]);
    let queued: Vec<_> = peers.iter_mut().map(|(_, out)| drain(out)).collect();
    assert!(queued[4].is_empty());
    for (i, packets) in queued[..4].iter().enumerate() {
        assert_eq!(packets.len(), 3);
        let expected = if i < 2 { 202003 } else { 202001 };
        life_notice(&packets[0], expected, true);
        life_notice(&packets[1], expected, false);
        let buff = pb::ServerSceneSyncDataNotice::decode(packets[2].body.clone()).unwrap();
        assert_eq!(buff.data[0].server_data[0].action_type, 14);
        assert_eq!(packets[2].body.as_ptr(), queued[0][2].body.as_ptr());
    }
    for i in 0..2 {
        assert_eq!(queued[0][i].body.as_ptr(), queued[1][i].body.as_ptr());
        assert_eq!(queued[2][i].body.as_ptr(), queued[3][i].body.as_ptr());
        assert_ne!(queued[0][i].body.as_ptr(), queued[2][i].body.as_ptr());
    }
}

#[test]
fn cold_chat_history_is_shared_once_before_new_live_messages() {
    let scene = Scene::new();
    let (a, mut ar) = peer(1000001, 1, 1);
    let (b, mut br) = peer(1000002, 2, 1);
    let (elsewhere, mut other) = peer(1000003, 3, 2);
    for player in [&a, &b, &elsewhere] {
        scene.join(player).unwrap();
    }
    for out in [&mut ar, &mut br, &mut other] {
        drain(out);
    }
    let message = |text: &str| pb::ChatMsgData {
        player_id: a.player.uid,
        text: text.to_owned(),
        ..Default::default()
    };
    let saved = VecDeque::from([message("first"), message("second")]);
    let group = scene.chat_channel(1, false);
    group
        .lock()
        .unwrap()
        .restore_history(0, saved.clone())
        .unwrap();
    group
        .lock()
        .unwrap()
        .restore_history(0, saved.clone())
        .unwrap();
    scene.publish_chat(&a, 9, 0, 0, message("live")).unwrap();
    let a_history = ar.try_recv().unwrap();
    let b_history = br.try_recv().unwrap();
    assert_eq!((a_history.msg_id, b_history.msg_id), (1938, 1938));
    assert_eq!(a_history.body.as_ptr(), b_history.body.as_ptr());
    let transcript = pb::ChatMsgRecordInitNotice::decode(a_history.body).unwrap();
    assert_eq!(transcript.r#type, 0);
    assert_eq!(transcript.msg, Vec::from(saved));
    assert_eq!(ar.try_recv().unwrap().msg_id, 1934);
    assert_eq!(br.try_recv().unwrap().msg_id, 1936);
    assert!(drain(&mut other).is_empty());
}
