use super::*;

fn still() -> pb::PlayerRecorderData {
    pb::PlayerRecorderData {
        char_recorder_data_lst: vec![pb::CharacterRecorderData {
            char_id: 101001,
            pos: Some(pb::Vector3 {
                x: 550,
                decimal_places: 2,
                ..Default::default()
            }),
            rot: Some(pb::Vector3::default()),
            data_lst: vec![pb::SyncRecorderProperty {
                is_static: true,
                sync_type: 1,
                anime_is_grounded: true,
                ..Default::default()
            }],
        }],
        ping: 42,
        ..Default::default()
    }
}

fn movement(data: pb::PlayerRecorderData, seq: u32) -> Packet {
    let mut packet = request(1203, pb::PlayerSceneRecordReq { data: Some(data) });
    packet.packet_id = seq;
    packet
}

fn records(out: &mut TestOutbox) -> Vec<Bytes> {
    drain(out)
        .into_iter()
        .filter(|p| p.msg_id == 1206)
        .map(|p| p.body)
        .collect()
}

#[test]
fn stationary_observers_refresh_on_join_and_resume_with_no_dropped_transitions() {
    let scene = Scene::new();
    let (a, mut aa) = peer(1000001, 1, 1000001);
    let (b, mut bb) = peer(1000002, 2, 1000001);
    let (c, mut cc) = peer(1000003, 3, 1000001);
    let (d, mut dd) = peer(1000004, 4, 1);
    for p in [&a, &b, &d] {
        scene.join(p).unwrap();
    }
    for i in 0..8 {
        scene.handle(&a, &movement(still(), i)).unwrap();
    }
    assert_eq!(records(&mut aa).len(), 8);
    assert_eq!(records(&mut bb).len(), 1);
    scene.join(&c).unwrap();
    scene.handle(&a, &movement(still(), 8)).unwrap();
    assert_eq!(records(&mut bb), records(&mut aa));
    assert_eq!(records(&mut cc).len(), 1);
    // Previous sequence retries retain the original deduplication rule.
    scene.handle(&a, &movement(still(), 8)).unwrap();
    assert!(records(&mut aa).is_empty());
    let mut turned = still();
    turned.char_recorder_data_lst[0].rot.as_mut().unwrap().y = 90;
    let mut running = turned.clone();
    running.char_recorder_data_lst[0].data_lst[0].is_static = false;
    let mut seq = 9;
    for data in [turned, running.clone(), running, still()] {
        scene.handle(&a, &movement(data.clone(), seq)).unwrap();
        seq += 1;
        let mine = records(&mut aa);
        assert_eq!(mine.len(), 1);
        assert_eq!(records(&mut bb), mine);
        assert_eq!(records(&mut cc), mine);
        let payload = pb::PlayerSceneSyncDataNotice::decode(mine[0].clone()).unwrap();
        assert_eq!(payload.data[0].data, vec![data]);
    }
    assert!(records(&mut dd).is_empty());
}

#[test]
fn idle_clock_changes_echo_exactly_but_real_transitions_and_new_viewers_publish() {
    let scene = Scene::new();
    let (a, mut aa) = peer(1000001, 1, 1);
    let (b, mut bb) = peer(1000002, 2, 1);
    let (c, mut cc) = peer(1000003, 3, 1);
    scene.join(&a).unwrap();
    scene.join(&b).unwrap();
    let mut data = still();
    for tick in 0..=10 {
        data.ping = 42 + tick * 20;
        let actor = &mut data.char_recorder_data_lst[0];
        actor.data_lst[0].framestamp = 120 + tick as i32;
        match tick {
            3 => scene.join(&c).unwrap(),
            5 => actor.pos.as_mut().unwrap().x += 1,
            6 => actor.data_lst[0].rot = Some(pb::Vector3::default()),
            7 => actor.data_lst[0].anime_is_grounded = false,
            8 => actor.data_lst.push(actor.data_lst[0].clone()),
            9 => actor.data_lst[1].command_type = 1,
            10 => actor.data_lst[1].command_type = 0,
            _ => {}
        }
        // Reuse the sequence to ensure changed bodies never count as wire retries.
        let packet = movement(data.clone(), 7);
        scene.handle(&a, &packet).unwrap();
        let mine = records(&mut aa);
        assert_eq!(mine.len(), 1);
        let echoed = pb::PlayerSceneSyncDataNotice::decode(mine[0].clone()).unwrap();
        assert_eq!(echoed.data[0].data, vec![data.clone()]);
        if matches!(tick, 1 | 2 | 4) {
            assert!(records(&mut bb).is_empty());
            assert!(records(&mut cc).is_empty());
        } else {
            assert_eq!(records(&mut bb), mine);
            if tick >= 3 {
                assert_eq!(records(&mut cc), mine);
            }
        }
        scene.handle(&a, &packet).unwrap();
        assert!(records(&mut aa).is_empty());
        assert!(records(&mut bb).is_empty());
        assert!(records(&mut cc).is_empty());
    }
}

#[test]
fn identical_commands_pets_physics_and_custom_data_reach_every_observer() {
    let scene = Scene::new();
    let (a, mut aa) = peer(1000001, 1, 1);
    let (b, mut bb) = peer(1000002, 2, 1);
    scene.join(&a).unwrap();
    scene.join(&b).unwrap();
    let mut variants = Vec::new();
    let mut action = still();
    action.char_recorder_data_lst[0].data_lst[0]
        .command_ints
        .push(123);
    variants.push(action);
    let mut event = still();
    event.network_event.push(pb::NetworkEventData::default());
    variants.push(event);
    let mut prop = still();
    prop.frame_data.push(pb::SyncFrameData::default());
    variants.push(prop);
    let mut pet = still();
    pet.pet_record_data_lst
        .push(pb::CharacterRecorderData::default());
    variants.push(pet);
    let mut forced = still();
    forced.char_recorder_data_lst[0].data_lst[0].force_move = true;
    variants.push(forced);
    let mut multi = still();
    let mut inner = multi.char_recorder_data_lst[0].data_lst[0].clone();
    inner.anime_is_grounded = false;
    multi.char_recorder_data_lst[0].data_lst.push(inner);
    variants.push(multi);
    let mut packets: Vec<_> = variants.into_iter().map(|data| movement(data, 0)).collect();
    // Unknown frame field 100. The application-level recorder must survive
    // unchanged even if decoding the stock schema would erase this extension.
    let mut frame = still().char_recorder_data_lst[0].data_lst[0].encode_to_vec();
    frame.extend([0xa0, 0x06, 0x01]);
    let actor = wire(messages::ActorRecord {
        char_id: 101001,
        frames: vec![frame.into()],
        ..Default::default()
    });
    let custom = wire(messages::Record {
        actors: vec![actor],
    });
    packets.push(request(1203, messages::RecordReq { data: custom }));
    for mut packet in packets {
        let raw = messages::RecordReq::decode(packet.body.clone())
            .unwrap()
            .data;
        for seq in [0, 0, 1, 2] {
            packet.packet_id = seq;
            scene.handle(&a, &packet).unwrap();
            let theirs = records(&mut bb);
            assert_eq!(theirs.len(), 1);
            assert_eq!(theirs, records(&mut aa));
            let notice = messages::MovementNotice::decode(theirs[0].clone()).unwrap();
            assert_eq!(notice.data.unwrap().data, raw);
        }
    }
}

#[test]
fn changing_only_the_second_slot_republishes_the_projected_lead() {
    let scene = Scene::new();
    let (mut source, mut a) = peer(1000001, 1, 1);
    source.resource_version = Arc::from("5000-01-01-00-00-00");
    let (observer, mut b) = peer(1000002, 2, 1);
    scene.join(&observer).unwrap();
    let member = |char_id| {
        Some(pb::SceneCharacter {
            char_id,
            ..Default::default()
        })
    };
    let actor = pb::ScenePlayer {
        team: Some(pb::SceneTeam {
            char1: member(202003),
            char2: member(202002),
            ..Default::default()
        }),
        ..Default::default()
    };
    scene
        .join_actor_in_world(&source, actor, None, 1, 1)
        .unwrap();
    let mut data = still();
    data.char_recorder_data_lst[0].char_id = 202003;
    let lead = |packet: &Bytes| {
        let notice = pb::PlayerSceneSyncDataNotice::decode(packet.clone()).unwrap();
        notice.data[0].data[0].char_recorder_data_lst[0].char_id
    };
    for i in 1..=2 {
        scene.handle(&source, &movement(data.clone(), i)).unwrap();
    }
    let theirs = records(&mut b);
    assert_eq!(theirs.len(), 1);
    assert_eq!(lead(&theirs[0]), 202001);
    assert_eq!(records(&mut a).len(), 2);
    scene
        .update_actor(&source, pb::SceneActionType::UpdateTeam as i32, |actor| {
            actor.team.as_mut().unwrap().char2 = member(202001);
        })
        .unwrap();
    // A transport retry is still ignored. A fresh capture is not.
    for i in 2..=3 {
        scene.handle(&source, &movement(data.clone(), i)).unwrap();
    }
    let theirs = records(&mut b);
    assert_eq!(theirs.len(), 1);
    assert_eq!(lead(&theirs[0]), 202002);
    assert_eq!(lead(&records(&mut a)[0]), 202003);
}

#[test]
fn private_round_and_other_maps_keep_every_sample() {
    let scene = Scene::new();
    let (a, mut aa) = peer(1000001, 1, 1);
    let (b, mut bb) = peer(1000002, 2, 1);
    for p in [&a, &b] {
        scene.join(p).unwrap();
        scene.set_round_room(p, 77);
    }
    for i in 1..=3 {
        scene.handle(&a, &movement(still(), i)).unwrap();
    }
    assert_eq!(records(&mut bb).len(), 3);
    assert_eq!(records(&mut aa).len(), 3);
    for p in [&a, &b] {
        scene.set_round_room(p, 0);
        scene.transfer_selected(p, 90, (1, 1), 1, 0).unwrap();
    }
    for i in 4..=6 {
        scene.handle(&a, &movement(still(), i)).unwrap();
    }
    assert_eq!(records(&mut bb).len(), 3);
    assert_eq!(records(&mut aa).len(), 3);
}

#[test]
fn ordinary_motion_probe_preserves_wire_and_treats_force_move_as_a_barrier() {
    let scene = Scene::new();
    let (a, mut aa) = peer(1000001, 1, 1);
    let (b, mut bb) = peer(1000002, 2, 1);
    scene.join(&a).unwrap();
    scene.join(&b).unwrap();
    drain(&mut aa);
    drain(&mut bb);
    let room = scene.existing_room((9999, 1)).unwrap();
    for id in 1..=3 {
        let mut data = still();
        let frame = &mut data.char_recorder_data_lst[0].data_lst[0];
        frame.is_static = false;
        frame.force_move = id == 3;
        assert!(scene.handle(&a, &movement(data.clone(), id)).unwrap());
        let mine = records(&mut aa);
        assert_eq!(mine.len(), 1);
        assert_eq!(mine, records(&mut bb));
        let reply = pb::PlayerSceneSyncDataNotice::decode(mine[0].clone()).unwrap();
        assert_eq!(reply.data[0].data, vec![data]);
        assert_eq!(
            room.lock().unwrap().movement_window.is_some(),
            movement_observation() && id == 2
        );
    }
}
