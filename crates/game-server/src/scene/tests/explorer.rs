use super::*;
use crate::profile::roster::{self, EXPLORER as HERO, EXPLORER_FALLBACK as FEI};

const ENABLED: &str = "5099-03-01-06-20-13";
const RESTORED: &str = "5099-03-01-06-20-14";

fn party(ids: [u32; 3]) -> pb::SceneTeam {
    let [char1, char2, char3] = ids.map(|char_id| {
        (char_id != 0).then(|| pb::SceneCharacter { char_id, ..Default::default() })
    });
    pb::SceneTeam { char1, char2, char3 }
}

fn ids(actor: &pb::ScenePlayer) -> [u32; 3] {
    let t = actor.team.as_ref().unwrap();
    [&t.char1, &t.char2, &t.char3].map(|slot| slot.as_ref().map_or(0, |c| c.char_id))
}

fn enter(packet: &Packet) -> [u32; 3] {
    assert_eq!(packet.msg_id, 1208);
    let msg = pb::ServerSceneSyncDataNotice::decode(packet.body.clone()).unwrap();
    ids(msg.data[0].server_data[0].player.as_ref().unwrap())
}

fn record(scene: &Scene, source: &Peer, samples: &[(u32, i32)]) {
    let mut data = pb::PlayerRecorderData {
        char_recorder_data_lst: samples.iter().map(|&(char_id, x)| pb::CharacterRecorderData {
            char_id,
            pos: Some(pb::Vector3 { x, ..Default::default() }),
            ..Default::default()
        }).collect(),
        ..Default::default()
    }.encode_to_vec();
    data.extend([0xa8, 0x06, 0x2b]); // An unrelated Mod field must survive translation.
    scene.handle(source, &request(1203, messages::RecordReq { data: data.into() })).unwrap();
}

fn positions(packet: &Packet) -> Vec<(u32, i32)> {
    assert_eq!(packet.msg_id, 1206);
    let data = messages::MovementNotice::decode(packet.body.clone()).unwrap().data.unwrap().data;
    assert!(data.ends_with(&[0xa8, 0x06, 0x2b]));
    pb::PlayerRecorderData::decode(data).unwrap().char_recorder_data_lst
        .into_iter().map(|c| (c.char_id, c.pos.unwrap().x)).collect()
}

#[test]
fn explorer_mixed_room_uses_one_view_per_recipient_for_enter_motion_and_change() {
    assert!(roster::explorer_enabled(ENABLED));
    assert!(roster::restored(ENABLED) && roster::restored(RESTORED));
    assert!(!roster::explorer_enabled(RESTORED));
    assert!(!roster::explorer_enabled(&format!("{ENABLED} ")));
    let scene = Scene::new();
    let (mut source, mut own) = peer(1000001, 1, 1);
    source.resource_version = Arc::from(ENABLED);
    let mut viewers: Vec<_> = ["", RESTORED, ENABLED, RESTORED].into_iter().enumerate()
        .map(|(i, label)| {
            let (mut p, rx) = peer(1000010 + i as u32, 10 + i as u64, 1);
            p.resource_version = Arc::from(label);
            scene.join(&p).unwrap();
            (p, rx)
        }).collect();
    for (_, out) in &mut viewers { drain(out); }
    let original = [HERO, FEI, 202003];
    let actor = pb::ScenePlayer { team: Some(party(original)), ..Default::default() };
    scene.join_actor_in_world(&source, actor, None, 1, 1).unwrap();
    let mine = pb::SceneDataNotice::decode(own.try_recv().unwrap().body).unwrap().data.unwrap();
    assert_eq!(ids(&mine.players[0]), original);
    drain(&mut own);
    let expected = [[FEI, 0, 202001], [FEI, 0, 202003], original, [FEI, 0, 202003]];
    let mut received = Vec::new();
    for ((_, out), expected) in viewers.iter_mut().zip(expected) {
        let packets = drain(out);
        assert_eq!(packets.len(), 1);
        assert_eq!(enter(&packets[0]), expected);
        received.push(packets);
    }
    assert_eq!(received[1][0].body.as_ptr(), received[3][0].body.as_ptr());

    // A real Fei must not overwrite the optional leader's position.
    record(&scene, &source, &[(HERO, 7), (FEI, 99), (202003, 8)]);
    let mut received = Vec::new();
    for ((_, out), expected) in viewers.iter_mut().zip(expected) {
        let packets = drain(out);
        assert_eq!(packets.len(), 1);
        let sample = positions(&packets[0]);
        if expected == original {
            assert_eq!(sample, [(HERO, 7), (FEI, 99), (202003, 8)]);
        } else {
            assert_eq!(sample, [(FEI, 7), (expected[2], 8)]);
        }
        received.push(packets);
    }
    assert_eq!(received[1][0].body.as_ptr(), received[3][0].body.as_ptr());
    assert_eq!(ids(&scene.actor_snapshot(&source).unwrap()), original);

    let (mut late, mut late_out) = peer(1000020, 20, 1);
    late.resource_version = Arc::from(RESTORED);
    scene.join(&late).unwrap();
    let snapshot = pb::SceneDataNotice::decode(late_out.try_recv().unwrap().body).unwrap().data.unwrap();
    let visible = snapshot.players.iter().find(|a| a.player_id == source.player.uid).unwrap();
    assert_eq!(ids(visible), expected[1]);
    assert_eq!(visible.team.as_ref().unwrap().char1.as_ref().unwrap().pos.unwrap().x, 7);
    for (_, out) in &mut viewers { drain(out); }

    scene.update_actor(&source, pb::SceneActionType::UpdateTeam as i32,
        |v| v.team = Some(party([FEI, HERO, 0]))).unwrap();
    record(&scene, &source, &[(FEI, 12), (HERO, 91)]);
    let mut received = Vec::new();
    for (i, (_, out)) in viewers.iter_mut().enumerate() {
        let packets = drain(out);
        assert_eq!(packets.len(), 2);
        if i == 2 {
            assert_eq!(enter(&packets[0]), [FEI, HERO, 0]);
            assert_eq!(positions(&packets[1]), [(FEI, 12), (HERO, 91)]);
        } else {
            assert_eq!(enter(&packets[0]), [FEI, 0, 0]);
            assert_eq!(positions(&packets[1]), [(FEI, 12)]);
        }
        received.push(packets);
    }
    // No restored-only IDs remain, so both ordinary editions share bytes.
    for i in 0..2 {
        assert_eq!(received[0][i].body.as_ptr(), received[1][i].body.as_ptr());
    }
    assert_eq!(ids(&scene.actor_snapshot(&source).unwrap()), [FEI, HERO, 0]);
}

#[test]
fn explorer_late_samples_do_not_move_an_unrelated_team() {
    let scene = Scene::new();
    let (mut source, mut own) = peer(1000001, 1, 1);
    source.resource_version = Arc::from(ENABLED);
    let (mut observer, mut out) = peer(1000002, 2, 1);
    observer.resource_version = Arc::from(RESTORED);
    scene.join(&source).unwrap();
    scene.join(&observer).unwrap();
    drain(&mut own);
    drain(&mut out);
    record(&scene, &source, &[(HERO, -77), (FEI, 33)]);
    assert_eq!(positions(&out.try_recv().unwrap()), [(FEI, 33)]);
    let echo = drain(&mut own).into_iter().find(|p| p.msg_id == 1206).unwrap();
    assert_eq!(positions(&echo), [(HERO, -77), (FEI, 33)]);
}

#[test]
fn explorer_switch_during_scene_loading_or_a_round_replaces_the_old_actor() {
    for (label, expected) in [
        ("", [FEI, 0, 202001]),
        (RESTORED, [FEI, 0, 202003]),
        (ENABLED, [HERO, FEI, 202003]),
    ] {
        let scene = Scene::new();
        let (mut source, _own) = peer(1000001, 1, 1);
        source.resource_version = Arc::from(ENABLED);
        let (mut viewer, mut output) = peer(1000002, 2, 1);
        viewer.resource_version = Arc::from(label);
        viewer.recover_initial_roster = label.is_empty();
        scene.join(&source).unwrap();
        scene.join(&viewer).unwrap();
        let switch = |ids| scene.update_actor(&source, pb::SceneActionType::UpdateTeam as i32,
            |v| v.team = Some(party(ids))).unwrap();
        let replayed = |out: &mut TestOutbox, expected| {
            let packets = drain(out);
            assert_eq!(packets.len(), 1);
            assert_eq!(packets[0].msg_id, 1208);
            let notice = pb::ServerSceneSyncDataNotice::decode(packets[0].body.clone()).unwrap();
            assert_eq!(notice.data.len(), 2);
            assert!(notice.data.iter().all(|row| row.player_id == source.player.uid));
            let leave = &notice.data[0].server_data[0];
            let arrive = &notice.data[1].server_data[0];
            assert_eq!(leave.action_type, pb::SceneActionType::Leave as i32);
            assert_eq!(arrive.action_type, pb::SceneActionType::Enter as i32);
            assert_eq!(ids(arrive.player.as_ref().unwrap()), expected);
        };
        switch([HERO, FEI, 202003]);
        drain(&mut output); // Unity missed the live change while loading.
        {
            let entry = scene.entry(&viewer).unwrap();
            let cursor = entry.cursor.lock().unwrap();
            let (key, room) = cursor.location.as_ref().unwrap();
            cursor.ready(&room.lock().unwrap(), *key, &viewer).unwrap();
        }
        replayed(&mut output, expected);
        scene.set_round_room(&viewer, 37);
        switch([101002, 0, 0]);
        assert!(drain(&mut output).is_empty());
        scene.set_round_room(&viewer, 0);
        replayed(&mut output, [101002, 0, 0]);
    }
}

#[test]
fn explorer_round_life_and_movement_do_not_cross_team_boundaries() {
    let scene = Scene::new();
    let (mut owner, mut mine) = peer(1000001, 1, 1);
    owner.resource_version = Arc::from(ENABLED);
    let (mut ally, mut theirs) = peer(1000002, 2, 1);
    ally.resource_version = Arc::from(RESTORED);
    let (other, mut outside) = peer(1000003, 3, 1);
    let actor = pb::ScenePlayer { team: Some(party([HERO, FEI, 0])), ..Default::default() };
    scene.join_actor_in_world(&owner, actor, None, 1, 1).unwrap();
    scene.join(&ally).unwrap();
    scene.join(&other).unwrap();
    scene.set_round_room(&owner, 71);
    scene.set_round_room(&ally, 71);
    for out in [&mut mine, &mut theirs, &mut outside] { drain(out); }
    for down in [HERO, FEI] {
        scene.publish_life(&owner, -1, &[i64::from(down)]).unwrap();
        let view = |out: &mut TestOutbox| {
            let packet = out.try_recv().unwrap();
            assert_eq!(packet.msg_id, 1208);
            let update = pb::ServerSceneSyncDataNotice::decode(packet.body).unwrap();
            update.data[0].server_data[0].player.as_ref().unwrap().team.clone().unwrap()
        };
        let real = view(&mut mine);
        let projected = view(&mut theirs);
        assert_eq!(real.char1.unwrap().is_dead, down == HERO);
        assert_eq!(real.char2.unwrap().is_dead, down == FEI);
        let lead = projected.char1.unwrap();
        assert_eq!((lead.char_id, lead.is_dead), (FEI, down == HERO));
        assert!(projected.char2.is_none());
        let retained = scene.actor_snapshot(&owner).unwrap().team.unwrap();
        assert!(!retained.char1.unwrap().is_dead && !retained.char2.unwrap().is_dead);
    }
    record(&scene, &owner, &[(HERO, 15), (FEI, 80)]);
    assert_eq!(positions(&theirs.try_recv().unwrap()), [(FEI, 15)]);
    assert_eq!(positions(&mine.try_recv().unwrap()), [(HERO, 15), (FEI, 80)]);
    assert!(drain(&mut outside).is_empty());
    scene.set_round_room(&owner, 0);
    assert_eq!(enter(&outside.try_recv().unwrap()), [FEI, 0, 0]);
}

#[test]
fn explorer_snapshot_and_resident_notices_cannot_displace_a_real_fei() {
    let scene = Scene::new();
    let key = (9999, 1000001);
    let resident = |character_id, seat_id| pb::ScenePlacedCharacter {
        character_id, furniture_id: 707, seat_id, ..Default::default()
    };
    let garden = pb::SceneData {
        placed_characters: vec![resident(FEI, 0), resident(HERO, 1)],
        ..Default::default()
    };
    for (i, label) in ["", RESTORED, ENABLED].into_iter().enumerate() {
        let (mut viewer, mut output) = peer(1000002 + i as u32, 2 + i as u64, key.1);
        viewer.resource_version = Arc::from(label);
        scene.stage_house(key, &viewer, garden.clone(), 7);
        let saved = pb::DungeonData {
            dungeon_id: 33, char1: HERO, char2: FEI, char3: 101002, ..Default::default()
        };
        let actor = Scene::appearance(&pb::PlayerMainDataRsp::default(), &[]);
        scene.join_actor_with_device(&viewer, actor, None, 1, 1,
            (None, None, vec![saved.encode_to_vec()])).unwrap();
        let snap = pb::SceneDataNotice::decode(output.try_recv().unwrap().body).unwrap().data.unwrap();
        let dungeon = &snap.dungeons[0];
        if label == ENABLED {
            assert_eq!(snap.placed_characters, garden.placed_characters);
            assert_eq!(*dungeon, saved);
        } else {
            assert_eq!(snap.placed_characters, [resident(FEI, 0)]);
            assert_eq!([dungeon.char1, dungeon.char2, dungeon.char3], [FEI, 101002, 0]);
        }
        drain(&mut output);
        for notice in [
            pb::GardenPlaceCharacterNotice { status: 1, character: Some(resident(HERO, 1)), ..Default::default() },
            pb::GardenPlaceCharacterNotice { status: 1, remove_character_id: HERO, ..Default::default() },
            pb::GardenPlaceCharacterNotice { status: 1, remove_character_id: FEI, ..Default::default() },
        ] {
            scene.publish_room(key, 2628, wire(notice), None);
        }
        let notices = drain(&mut output);
        assert_eq!(notices.len(), if label == ENABLED { 3 } else { 1 });
        let last = pb::GardenPlaceCharacterNotice::decode(notices.last().unwrap().body.clone()).unwrap();
        assert_eq!(last.remove_character_id, FEI);
        scene.leave(&viewer);
    }
}

#[test]
fn explorer_public_views_filter_by_recipient_without_touching_identity_or_chat() {
    let (old, mut out) = peer(1000001, 1, 1);
    let (mut enabled, mut full) = peer(1000002, 2, 1);
    enabled.resource_version = Arc::from(ENABLED);
    let info = pb::PlayerBriefInfo {
        player_id: 1000011, character_id: HERO, nick_name: "101099".into(), ..Default::default()
    };
    let body = wire(pb::FriendSearchRsp { status: 1, data: Some(info.clone()), ..Default::default() });
    let shared = crate::network::Broadcast::new(1728, body.clone()).unwrap();
    shared.offer(&old);
    shared.offer(&enabled);
    let old_info = pb::FriendSearchRsp::decode(out.try_recv().unwrap().body).unwrap().data.unwrap();
    assert_eq!((old_info.player_id, old_info.character_id, old_info.nick_name.as_str()), (1000011, FEI, "101099"));
    assert_eq!(full.try_recv().unwrap().body, body);
    let colliding_uid = wire(pb::FriendSearchRsp {
        status: 1, data: Some(pb::PlayerBriefInfo { player_id: HERO, character_id: FEI, ..info }),
        ..Default::default()
    });
    let untouched = roster::peer_packet(1728, "", colliding_uid.clone()).unwrap().unwrap();
    assert_eq!(untouched.as_ptr(), colliding_uid.as_ptr());
    let message = Bytes::from_static(&[0xeb, 0x95, 0x06]);
    for id in [1006, 1016, 1206, 1208, 1935] {
        let untouched = roster::peer_packet(id, "", message.clone()).unwrap().unwrap();
        assert_eq!(untouched.as_ptr(), message.as_ptr());
    }
    let notice = wire(pb::GardenPlaceCharacterNotice {
        status: 1, remove_character_id: HERO, ..Default::default()
    });
    old.send(2628, 0, notice.clone()).unwrap();
    enabled.send(2628, 0, notice.clone()).unwrap();
    assert!(out.try_recv().is_err());
    assert_eq!(full.try_recv().unwrap().body, notice);
    let combined = pb::GardenPlaceCharacterNotice {
        status: 1,
        remove_character_id: HERO,
        character: Some(pb::ScenePlacedCharacter { character_id: FEI, ..Default::default() }),
    };
    old.send(2628, 0, wire(combined.clone())).unwrap();
    let actual = pb::GardenPlaceCharacterNotice::decode(out.try_recv().unwrap().body).unwrap();
    assert_eq!(actual, pb::GardenPlaceCharacterNotice { remove_character_id: 0, ..combined });
}

#[test]
fn explorer_public_profiles_and_photographs_touch_only_the_character_field() {
    let packets = |character_id| {
        let info = pb::PlayerBriefInfo {
            player_id: HERO, character_id, team_leader_badge: HERO,
            nick_name: "101099".into(), ..Default::default()
        };
        let friend = pb::FriendBriefInfo {
            info: Some(info.clone()), friend_tag: HERO, alias: "101099".into(), ..Default::default()
        };
        let photo = pb::PhotoDetailInfo {
            player_id: HERO, code: i64::from(HERO), title: "101099".into(),
            character_id, outfit_ids: vec![HERO], ..Default::default()
        };
        [
            (1302, wire(pb::ChallengeFriendRankRsp {
                status: 1, rank_info: vec![pb::ChallengeFriendRankInfo {
                    player_info: Some(info.clone()), ..Default::default()
                }], ..Default::default()
            })),
            (1740, wire(pb::FriendRsp { status: 1, info: vec![friend.clone()] })),
            (1966, wire(pb::OtherPlayerInfoRsp {
                status: 1, other_info: Some(info.clone()), ..Default::default()
            })),
            (2552, wire(pb::UploadPhotoShareRsp { status: 1, info: Some(photo.clone()) })),
            (2558, wire(pb::PhotoShareDetailRsp { status: 1, info: Some(photo) })),
            (2662, wire(pb::AbyssAllServerRankRsp {
                status: 1, rank_list: vec![pb::AbyssAllServerRankInfo {
                    player_info: Some(info.clone()), total_time: HERO, ..Default::default()
                }],
            })),
            (2684, wire(pb::WishListByShopIdRsp { status: 1, info: vec![friend], week_send_count: HERO })),
            (2712, wire(pb::BossRushFriendRankRsp {
                status: 1, season_id: HERO, rank_info: vec![pb::BossRushFriendRankInfo {
                    player_info: Some(info), ..Default::default()
                }],
            })),
        ]
    };
    for ((id, raw), (_, expected)) in packets(HERO).into_iter().zip(packets(FEI)) {
        assert_eq!(roster::peer_packet(id, ENABLED, raw.clone()).unwrap().unwrap().as_ptr(), raw.as_ptr());
        for label in ["", RESTORED] {
            assert_eq!(roster::peer_packet(id, label, raw.clone()).unwrap().unwrap(), expected);
            let kept = roster::peer_packet(id, label, expected.clone()).unwrap().unwrap();
            assert_eq!(kept.as_ptr(), expected.as_ptr());
        }
    }
}

#[test]
fn explorer_multiplayer_projects_both_appearance_and_profile_for_all_roster_envelopes() {
    let uid = 1000051;
    let role = pb::Character {
        character_id: HERO,
        level: 29,
        rewarded_achievement_id_lst: vec![41010990],
        reward_index_lst: vec![1],
        is_unlock_payment: true,
        ..Default::default()
    };
    let avatar = pb::MpPlayer {
        player_id: uid,
        player_info: Some(pb::MpPlayerInfo { character: Some(role) }),
        player_brief: Some(pb::PlayerBriefInfo { player_id: uid, character_id: HERO, ..Default::default() }),
    };
    let fei_uid = uid + 1;
    let mut fei = avatar.clone();
    fei.player_id = fei_uid;
    let profile = fei.player_brief.as_mut().unwrap();
    profile.player_id = fei_uid;
    profile.character_id = FEI;
    let donor = fei.player_info.as_mut().unwrap().character.as_mut().unwrap();
    donor.character_id = FEI;
    donor.level = 17;
    let members = Some(pb::MpTeamMembers {
        leader: uid,
        members: [(uid, avatar), (fei_uid, fei.clone())].into(),
    });
    let detail = Some(pb::MpTeamDetail { members: members.clone(), ..Default::default() });
    let envelopes = [
        (2407, wire(pb::MpTeamCreateRsp { status: 1, team_detail: detail.clone() })),
        (2423, wire(pb::MpTeamInfoRsp { status: 1, team_detail: detail.clone() })),
        (2446, wire(pb::MpTeamJoinRsp { status: 1, team_detail: detail.clone() })),
        (2458, wire(pb::MpTeamMemberNotice { status: 1, team_id: 71, members })),
        (2462, wire(pb::PlayerMpGameNotice { status: 1, m_p_team: detail, ..Default::default() })),
    ];
    for (id, original) in envelopes {
        assert_eq!(roster::peer_packet(id, ENABLED, original.clone()).unwrap().unwrap().as_ptr(), original.as_ptr());
        for label in ["", RESTORED] {
            let view = roster::peer_packet(id, label, original.clone()).unwrap().unwrap();
            let members = match id {
                2458 => pb::MpTeamMemberNotice::decode(view).unwrap().members,
                2462 => pb::PlayerMpGameNotice::decode(view).unwrap().m_p_team.unwrap().members,
                _ => pb::MpTeamInfoRsp::decode(view).unwrap().team_detail.unwrap().members,
            }.unwrap();
            assert_eq!((members.leader, members.members.len()), (uid, 2));
            assert_eq!(members.members[&fei_uid], fei);
            let player = &members.members[&uid];
            assert_eq!(player.player_brief.as_ref().unwrap().character_id, FEI);
            let role = player.player_info.as_ref().unwrap().character.as_ref().unwrap();
            assert_eq!((role.character_id, role.level), (FEI, 29));
            assert!(!role.is_unlock_payment && role.rewarded_achievement_id_lst.is_empty());
            assert!(role.reward_index_lst.is_empty());
        }
    }
}

#[test]
fn explorer_rankings_hide_duplicate_members_and_preserve_unrelated_data() {
    let info = pb::PlayerBriefInfo { player_id: 1000111, character_id: HERO, ..Default::default() };
    let floor = pb::AbyssDungeonInfo {
        abyss_teams: vec![pb::Team { char1: HERO, char2: FEI, char3: 202003 }],
        ..Default::default()
    };
    let season = pb::AbyssSeasonInfo {
        dungeon_info: [(1, floor.clone())].into(),
        dungeon_info0: [(1, floor.clone())].into(),
        dungeon_info50: [(1, floor)].into(),
        ..Default::default()
    };
    let response = wire(pb::AbyssFriendRankRsp {
        status: 1,
        rank_list: vec![pb::AbyssFriendRankInfo { player_info: Some(info.clone()), abyss_info: Some(season) }],
    });
    for (label, expected) in [("", 202001), (RESTORED, 202003)] {
        let view = roster::peer_packet(2120, label, response.clone()).unwrap().unwrap();
        let row = pb::AbyssFriendRankRsp::decode(view).unwrap().rank_list.remove(0);
        assert_eq!(row.player_info.unwrap().character_id, FEI);
        let s = row.abyss_info.unwrap();
        for map in [s.dungeon_info, s.dungeon_info0, s.dungeon_info50] {
            let team = &map[&1].abyss_teams[0];
            assert_eq!([team.char1, team.char2, team.char3], [FEI, 0, expected]);
        }
    }
    let board = wire(pb::GetGomokuOnlineChessboardRsp {
        chest_players: vec![info.clone(), info.clone()],
        watch_players: vec![info],
        next_player_id: HERO,
        ..Default::default()
    });
    let view = roster::peer_packet(4610, RESTORED, board).unwrap().unwrap();
    let board = pb::GetGomokuOnlineChessboardRsp::decode(view).unwrap();
    assert_eq!(board.next_player_id, HERO);
    assert!(board.chest_players.iter().chain(&board.watch_players).all(|p| p.character_id == FEI));

    let squads = [
        vec![HERO, FEI, 202003],
        vec![FEI, HERO],
        vec![101002, HERO, 101003, FEI],
    ];
    let boss = wire(pb::BossRushFriendDetailRsp {
        status: 1,
        player_id: HERO,
        details: vec![pb::BossRushSeasonDetail {
            stage: vec![pb::BossRushSeasonDetailStage {
                teams: squads.into_iter().map(|characters| pb::BossRushSeasonDetailStageTeam {
                    characters, total_damage_hp: u64::from(HERO), ..Default::default()
                }).collect(),
                ..Default::default()
            }],
            ..Default::default()
        }],
    });
    for (label, model) in [("", 202001), (RESTORED, 202003)] {
        let view = roster::peer_packet(2714, label, boss.clone()).unwrap().unwrap();
        let details = pb::BossRushFriendDetailRsp::decode(view).unwrap();
        assert_eq!(details.player_id, HERO);
        let teams = &details.details[0].stage[0].teams;
        assert_eq!(teams[0].characters, [FEI, model]);
        assert_eq!(teams[1].characters, [FEI]);
        assert_eq!(teams[2].characters, [101002, FEI, 101003]);
        assert!(teams.iter().all(|t| t.total_damage_hp == u64::from(HERO)));
    }
}
