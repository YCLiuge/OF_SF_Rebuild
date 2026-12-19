use super::*;

const KEY: Key = (9999, 1);
const ENTER: i32 = pb::SceneActionType::Enter as i32;
const LEAVE: i32 = pb::SceneActionType::Leave as i32;

fn roster(out: &mut TestOutbox) -> Vec<pb::ServerSceneSyncData> {
    let frames = drain(out);
    assert_eq!(frames.len(), 1, "expected a single roster delta");
    let p = frames.into_iter().next().unwrap();
    assert_eq!((p.msg_id, p.packet_id), (1208, 0));
    pb::ServerSceneSyncDataNotice::decode(p.body).unwrap().data
}

fn actions(data: &[pb::ServerSceneSyncData]) -> Vec<(u32, i32)> {
    data.iter()
        .map(|row| {
            assert_eq!(row.server_data.len(), 1);
            (row.player_id, row.server_data[0].action_type)
        })
        .collect()
}

fn snapshot_from(out: &mut TestOutbox) -> pb::SceneData {
    let mut frames = drain(out).into_iter().filter(|p| p.msg_id == 1016);
    let frame = frames.next().unwrap();
    assert!(frames.next().is_none());
    pb::SceneDataNotice::decode(frame.body)
        .unwrap()
        .data
        .unwrap()
}

#[test]
fn ferris_wheel_seats_are_released_on_channel_change_and_disconnect() {
    let scene = Scene::new();
    let (a, _a_out) = peer(1000001, 1, 1);
    let (b, _b_out) = peer(1000002, 2, 1);
    let (viewer, mut out) = peer(1000003, 3, 1);
    for p in [&a, &b] {
        scene.join(p).unwrap();
    }
    let sit = |p: &Peer, seat_id, is_sit| {
        let mut event = pb::SceneSitChairRsp {
            status: 1,
            player_id: p.player.uid,
            chair_id: 10126,
            seat_id,
            is_sit,
        };
        scene.sit(KEY, p, &mut event);
        event
    };
    let first = sit(&a, 3, true);
    assert_eq!(first.status, 1);
    assert_eq!(sit(&b, 3, true).status, 581);
    assert_eq!(sit(&a, 0, true).status, 582);
    assert_eq!(sit(&a, 0, false).status, 3);
    let other = sit(&b, 0, true);
    assert_eq!(other.status, 1);

    scene.join(&viewer).unwrap();
    let seats = snapshot_from(&mut out).chair_info_list;
    assert_eq!(seats.len(), 2);
    for e in [first, other] {
        assert!(seats.contains(&pb::ChairInfo {
            player_id: e.player_id,
            chair_id: e.chair_id,
            seat_id: e.seat_id,
        }));
    }
    scene.transfer_selected(&a, 12, (9999, 2), 1, 0).unwrap();
    assert!(!scene.seat_used(KEY, 10126, 3));
    assert!(scene.seat_used(KEY, 10126, 0));
    scene.leave(&b);
    assert!(!scene.seat_used(KEY, 10126, 0));
    let releases: Vec<_> = drain(&mut out)
        .into_iter()
        .filter(|p| p.msg_id == 1802 && p.packet_id == 0)
        .map(|p| pb::SceneSitChairRsp::decode(p.body).unwrap())
        .collect();
    assert_eq!(
        releases,
        [first, other].map(|e| pb::SceneSitChairRsp { is_sit: false, ..e })
    );
    assert_eq!(sit(&viewer, 3, true).status, 1);
    assert_eq!(sit(&viewer, 3, false).status, 1);
    assert!(!scene.seat_used(KEY, 10126, 3));
}

#[test]
fn public_seats_are_absent_from_round_snapshots() {
    let scene = Scene::new();
    let (owner, _owner_out) = peer(1000001, 1, 1);
    let (sitter, _sitter_out) = peer(1000002, 2, 1);
    let (rider, _rider_out) = peer(1000003, 3, 1);
    let (guest, _guest_out) = peer(1000004, 4, 1);
    let (viewer, mut out) = peer(1000005, 5, 1);
    for p in [&owner, &sitter, &rider, &guest] {
        scene.join(p).unwrap();
    }
    scene
        .update_actor(&owner, 4, |v| {
            let lead = v.team.as_mut().unwrap().char1.as_mut().unwrap();
            lead.character_appearance
                .get_or_insert_with(Default::default)
                .vehicle_instance_id = 77;
            lead.outfit_preset
                .get_or_insert_with(Default::default)
                .pend_pelvis = 88;
        })
        .unwrap();
    let mut chair = pb::SceneSitChairRsp {
        status: 1,
        player_id: sitter.player.uid,
        chair_id: 81,
        seat_id: 0,
        is_sit: true,
    };
    scene.sit(KEY, &sitter, &mut chair);
    assert_eq!(chair.status, 1);
    assert_eq!(
        scene.passenger(
            KEY,
            &rider,
            owner.player.uid,
            0,
            true,
            true,
            Some((77, 700))
        ),
        (1, 0)
    );
    assert_eq!(
        scene.passenger(
            KEY,
            &guest,
            owner.player.uid,
            0,
            true,
            false,
            Some((88, 800))
        ),
        (1, 0)
    );

    scene.join(&viewer).unwrap();
    let public = snapshot_from(&mut out);
    assert_eq!(public.chair_info_list.len(), 2);
    assert_eq!(public.vehicle_info_list[0].seat_info[&0], rider.player.uid);
    assert_eq!(
        public
            .players
            .iter()
            .find(|p| p.player_id == owner.player.uid)
            .unwrap()
            .vehicle_item_id,
        700
    );
    scene.set_round_room(&viewer, 37);
    scene.join(&viewer).unwrap();
    let round = snapshot_from(&mut out);
    assert_eq!(round.players.len(), 1);
    assert_eq!(round.players[0].player_id, viewer.player.uid);
    assert!(round.chair_info_list.is_empty() && round.vehicle_info_list.is_empty());

    scene.set_round_room(&owner, 37);
    assert!(scene.support_slot(KEY, owner.player.uid, true).is_none());
    assert!(!scene.on_support(KEY, rider.player.uid));
    assert!(!scene.on_support(KEY, guest.player.uid));
    assert!(drain(&mut out).is_empty());
}

#[test]
fn round_exit_only_reconciles_changed_public_sessions() {
    let scene = Scene::new();
    let (viewer, mut out) = peer(1000001, 1, 1);
    let (stable, mut public_out) = peer(1000002, 2, 1);
    let (left, _left_out) = peer(1000003, 3, 1);
    let (old, _old_out) = peer(1000004, 4, 1);
    let (hidden, _hidden_out) = peer(1000005, 5, 1);
    for p in [&viewer, &stable, &left, &old, &hidden] {
        scene.join(p).unwrap();
    }
    drain(&mut out);
    scene.set_round_room(&viewer, 37);
    scene.set_round_room(&hidden, 38);
    let room = scene.existing_room(KEY).unwrap();
    assert_eq!(room.lock().unwrap().round_sessions.strong_count(), 2);
    scene.leave(&left);
    scene.leave(&old);
    let (new, _new_out) = peer(old.player.uid, 6, 1);
    let (mut joined, _joined_out) = peer(1000006, 7, 1);
    joined.resource_version = Arc::from("5000-01-01-00-00-00");
    scene.join(&new).unwrap();
    scene.join(&joined).unwrap();
    scene
        .update_actor(&joined, 5, |actor| {
            actor.team.as_mut().unwrap().char1.as_mut().unwrap().char_id = 202003;
        })
        .unwrap();
    assert!(drain(&mut out).is_empty());
    drain(&mut public_out);

    scene.set_round_room(&viewer, 0);
    let changes = roster(&mut out);
    assert_eq!(
        actions(&changes),
        [
            (left.player.uid, LEAVE),
            (old.player.uid, LEAVE),
            (hidden.player.uid, LEAVE),
            (new.player.uid, ENTER),
            (joined.player.uid, ENTER),
        ]
    );
    let projected = changes.last().unwrap().server_data[0]
        .player
        .as_ref()
        .unwrap();
    assert_eq!(
        projected
            .team
            .as_ref()
            .unwrap()
            .char1
            .as_ref()
            .unwrap()
            .char_id,
        202001
    );
    assert_eq!(
        actions(&roster(&mut public_out)),
        [(viewer.player.uid, ENTER)]
    );
    scene.set_round_room(&viewer, 0);
    assert!(drain(&mut out).is_empty() && drain(&mut public_out).is_empty());
    scene.set_round_room(&hidden, 0);
    assert_eq!(room.lock().unwrap().round_sessions.strong_count(), 0);
}

#[test]
fn round_visibility_spans_multiple_words_and_native_notice_batches() {
    let mut room = Room::default();
    let (viewer, mut out) = peer(1000001, 1, 1);
    for uid in 1000002..=1000131 {
        let (member, _out) = peer(uid, u64::from(uid), 1);
        room.members.insert(
            uid,
            Member {
                peer: member,
                view: pb::ScenePlayer {
                    player_id: uid,
                    ..Default::default()
                },
                public_visit: u64::from(uid),
                mod_generation: 0,
                restored: false,
                seat: None,
                mount: None,
                last_record: None,
            },
        );
    }
    let before = PublicRoster::capture(&mut room, viewer.player.uid);
    room.members.retain(|uid, _| *uid == 1000066);
    before.resume(&room, &viewer).unwrap();
    let batches: Vec<_> = drain(&mut out)
        .into_iter()
        .map(|packet| {
            assert_eq!((packet.msg_id, packet.packet_id), (1208, 0));
            let notice = pb::ServerSceneSyncDataNotice::decode(packet.body).unwrap();
            actions(&notice.data)
        })
        .collect();
    assert_eq!(batches.iter().map(Vec::len).collect::<Vec<_>>(), [128, 1]);
    let expected: Vec<_> = (1000002..=1000131)
        .filter(|uid| *uid != 1000066)
        .map(|uid| (uid, LEAVE))
        .collect();
    assert_eq!(batches.concat(), expected);
}

#[test]
fn disconnect_during_round_close_never_republishes_a_departing_player() {
    let scene = Scene::new();
    let (viewer, _out) = peer(1000001, 1, 1);
    let (public, mut out) = peer(1000002, 2, 1);
    scene.join(&viewer).unwrap();
    scene.join(&public).unwrap();
    drain(&mut out);
    scene.set_round_room(&viewer, 37);
    assert_eq!(actions(&roster(&mut out)), [(viewer.player.uid, LEAVE)]);
    viewer.disconnect();
    scene.set_round_room(&viewer, 0);
    scene.leave(&viewer);
    assert!(drain(&mut out).is_empty());
}

#[test]
fn changing_channel_in_a_round_discards_the_old_public_roster() {
    let scene = Scene::new();
    let (viewer, mut out) = peer(1000001, 1, 1);
    let (old, _old_out) = peer(1000002, 2, 1);
    let (new, mut new_out) = peer(1000003, 3, 2);
    for p in [&viewer, &old, &new] {
        scene.join(p).unwrap();
    }
    drain(&mut out);
    drain(&mut new_out);
    scene.set_round_room(&viewer, 37);
    scene
        .transfer_selected(&viewer, 17, (9999, 2), 1, 0)
        .unwrap();
    let snapshot = snapshot_from(&mut out);
    assert_eq!(snapshot.players.len(), 1);
    assert!(drain(&mut new_out).is_empty());
    scene.set_round_room(&viewer, 0);
    assert_eq!(actions(&roster(&mut out)), [(new.player.uid, ENTER)]);
    assert_eq!(actions(&roster(&mut new_out)), [(viewer.player.uid, ENTER)]);
}

#[tokio::test]
async fn entering_a_round_vacates_gomoku_and_blocks_public_board_queries() {
    let scene = Scene::new();
    let (a, _a_out) = peer(1000001, 1, 1);
    let (b, mut b_out) = peer(1000002, 2, 1);
    let (watcher, mut watch_out) = peer(1000003, 3, 1);
    for p in [&a, &b, &watcher] {
        scene.join(p).unwrap();
    }
    let board = |p: &Peer, packet: Packet| {
        let q = gomoku::Query::read(&packet).unwrap();
        let gomoku::Answer::Frame(frame) = scene.board(KEY, p, q, 60_000, true) else {
            panic!("unexpected public board disclosure")
        };
        pb::GomokuOnlinePlayerReadyRsp::decode(frame)
            .unwrap()
            .status
    };
    let ready = || {
        request(
            4602,
            pb::GomokuOnlinePlayerReadyReq {
                id: 75,
                coin_num: 0,
            },
        )
    };
    let watch = || request(4604, pb::GomokuOnlinePlayerWatchReq { id: 75 });
    let inspect = || request(4609, pb::GetGomokuOnlineChessboardReq { id: 75 });
    assert_eq!(board(&a, ready()), 1);
    assert_eq!(board(&b, ready()), 1);
    assert_eq!(board(&watcher, watch()), 1);
    assert_eq!(
        board(
            &a,
            request(4617, pb::GomokuOnlinePlayerStartPlayReq { id: 75 })
        ),
        1
    );
    drain(&mut b_out);
    scene.set_round_room(&watcher, 37);
    assert_eq!(
        drain(&mut b_out)
            .iter()
            .map(|p| p.msg_id)
            .collect::<Vec<_>>(),
        [4616, 1208]
    );
    drain(&mut watch_out);
    assert_eq!(board(&watcher, inspect()), 3);
    assert_eq!(board(&watcher, watch()), 3);

    scene.set_round_room(&a, 37);
    let frames = drain(&mut b_out);
    assert_eq!(
        frames.iter().map(|p| p.msg_id).collect::<Vec<_>>(),
        [4616, 4620, 4608, 1208]
    );
    let over = pb::GomokuOnlinePlayerRemoveNotice::decode(frames[2].body.clone()).unwrap();
    assert_eq!(
        (over.winner_id, over.over_reason),
        (i64::from(b.player.uid), 2)
    );
    assert!(drain(&mut watch_out).is_empty());
    assert_eq!(board(&a, ready()), 3);
    scene.set_round_room(&a, 37);
    assert!(drain(&mut b_out).is_empty());
}

#[test]
fn android_recovers_stable_members_without_replaying_to_the_room() {
    use std::time::{Duration, Instant};
    let scene = Scene::new();
    let (mut viewer, mut out) = peer(1000001, 1, 1);
    viewer.recover_initial_roster = true;
    let (mut stable, mut stable_out) = peer(1000002, 2, 1);
    stable.resource_version = Arc::from("5000-01-01-00-00-00");
    let (left, _left_out) = peer(1000003, 3, 1);
    let (hidden, _hidden_out) = peer(1000004, 4, 1);
    let (other, _other_out) = peer(1000005, 5, 2);
    let (late, mut late_out) = peer(1000006, 6, 1);
    for p in [&stable, &left, &hidden, &other, &viewer] {
        scene.join(p).unwrap();
    }
    scene.leave(&left);
    scene.set_round_room(&hidden, 37);
    scene.join(&late).unwrap();
    scene
        .update_actor(&stable, 4, |actor| {
            let lead = actor.team.as_mut().unwrap().char1.as_mut().unwrap();
            lead.char_id = 202003;
            lead.pos.as_mut().unwrap().x = 733;
        })
        .unwrap();
    // Unity missed all pre-load frames, including the original static player.
    drain(&mut out);
    drain(&mut stable_out);
    drain(&mut late_out);
    let start = Instant::now();
    let tick = |seconds| {
        let e = scene.entry(&viewer).unwrap();
        let cursor = e.cursor.lock().unwrap();
        cursor
            .retry_loading(&viewer, start + Duration::from_secs(seconds))
            .unwrap();
    };
    for due in [3, 18] {
        tick(due);
        let changes = roster(&mut out);
        assert_eq!(
            actions(&changes),
            [
                (left.player.uid, LEAVE),
                (hidden.player.uid, LEAVE),
                (stable.player.uid, ENTER),
                (late.player.uid, ENTER)
            ]
        );
        let lead = changes[2].server_data[0]
            .player
            .as_ref()
            .unwrap()
            .team
            .as_ref()
            .unwrap()
            .char1
            .as_ref()
            .unwrap();
        assert_eq!((lead.char_id, lead.pos.unwrap().x), (202001, 733));
        tick(due + 1);
        assert!(drain(&mut out).is_empty());
        assert!(drain(&mut stable_out).is_empty() && drain(&mut late_out).is_empty());
    }
    scene
        .transfer_selected(&viewer, 99, (9999, 2), 1, 0)
        .unwrap();
    drain(&mut out);
    tick(30);
    assert_eq!(actions(&roster(&mut out)), [(other.player.uid, ENTER)]);
    scene.set_round_room(&viewer, 41);
    tick(40);
    assert!(drain(&mut out).is_empty());
}

#[test]
fn android_early_recorder_keeps_one_delayed_repair_and_never_echoes_on_each_frame() {
    use std::time::{Duration, Instant};
    let scene = Scene::new();
    let (mut viewer, mut out) = peer(1000001, 1, 1);
    viewer.recover_initial_roster = true;
    let (other, mut observer) = peer(1000002, 2, 1);
    scene.join(&other).unwrap();
    scene.join(&viewer).unwrap();
    drain(&mut out);
    drain(&mut observer);
    let mut move_packet = request(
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
    for n in 1..=100 {
        move_packet.packet_id = n;
        scene.handle(&viewer, &move_packet).unwrap();
    }
    let got = drain(&mut out);
    assert_eq!((got[0].msg_id, got.len()), (1208, 101));
    assert!(got[1..].iter().all(|p| p.msg_id == 1206));
    let other_frames = drain(&mut observer);
    assert_eq!(other_frames.len(), 100);
    assert!(other_frames.iter().all(|p| p.msg_id == 1206));
    let e = scene.entry(&viewer).unwrap();
    let cursor = e.cursor.lock().unwrap();
    let now = Instant::now();
    cursor
        .retry_loading(&viewer, now + Duration::from_secs(3))
        .unwrap();
    assert_eq!(actions(&roster(&mut out)), [(other.player.uid, ENTER)]);
    cursor
        .retry_loading(&viewer, now + Duration::from_secs(19))
        .unwrap();
    assert!(drain(&mut out).is_empty() && drain(&mut observer).is_empty());
}

#[test]
fn idle_loading_recovers_only_public_deltas_then_stops_on_lead() {
    use std::time::{Duration, Instant};

    let scene = Scene::new();
    let (viewer, mut out) = peer(1000001, 1, 1);
    let (stable, _stable_out) = peer(1000002, 2, 1);
    let (arrival, mut newcomer_out) = peer(1000003, 3, 1);
    let (other, _other_out) = peer(1000004, 4, 2);
    for p in [&stable, &viewer, &arrival, &other] {
        scene.join(p).unwrap();
    }
    drain(&mut out);
    drain(&mut newcomer_out);
    let start = Instant::now();
    let ping = |seconds| {
        let e = scene.entry(&viewer).unwrap();
        let cursor = e.cursor.lock().unwrap();
        cursor
            .retry_loading(&viewer, start + Duration::from_secs(seconds))
            .unwrap();
    };
    let movement = |char_id| {
        scene
            .handle(
                &viewer,
                &request(
                    1203,
                    pb::PlayerSceneRecordReq {
                        data: Some(pb::PlayerRecorderData {
                            char_recorder_data_lst: vec![pb::CharacterRecorderData {
                                char_id,
                                ..Default::default()
                            }],
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                ),
            )
            .unwrap();
    };
    ping(0);
    assert!(drain(&mut out).is_empty());
    ping(3);
    assert_eq!(actions(&roster(&mut out)), [(arrival.player.uid, ENTER)]);
    assert!(drain(&mut newcomer_out).is_empty());
    movement(999999);
    assert_eq!(
        drain(&mut out).iter().map(|p| p.msg_id).collect::<Vec<_>>(),
        [1206]
    );
    ping(5);
    assert!(drain(&mut out).is_empty());
    scene.set_round_room(&arrival, 37);
    drain(&mut out);
    ping(18);
    assert_eq!(actions(&roster(&mut out)), [(arrival.player.uid, LEAVE)]);
    ping(19);
    assert!(drain(&mut out).is_empty());
    scene.set_round_room(&arrival, 0);
    drain(&mut out);
    movement(101001);
    let frames = drain(&mut out);
    assert_eq!(
        frames.iter().map(|p| p.msg_id).collect::<Vec<_>>(),
        [1208, 1206]
    );
    let changes = pb::ServerSceneSyncDataNotice::decode(frames[0].body.clone()).unwrap();
    assert_eq!(
        actions(&changes.data),
        [(arrival.player.uid, LEAVE), (arrival.player.uid, ENTER)]
    );
    ping(50);
    assert!(drain(&mut out).is_empty());
}

#[test]
fn round_resume_replaces_same_connection_after_public_reentry() {
    let scene = Scene::new();
    let (viewer, mut out) = peer(1000001, 1, 1);
    let (other, _out) = peer(1000002, 2, 1);
    scene.join(&other).unwrap();
    scene.join(&viewer).unwrap();
    drain(&mut out);
    scene.set_round_room(&viewer, 37);
    scene
        .transfer_selected(&other, 11, (9999, 2), 1, 0)
        .unwrap();
    scene.transfer_selected(&other, 12, KEY, 1, 0).unwrap();
    assert!(drain(&mut out).is_empty());
    scene.set_round_room(&viewer, 0);
    assert_eq!(
        actions(&roster(&mut out)),
        [(other.player.uid, LEAVE), (other.player.uid, ENTER)]
    );
}
