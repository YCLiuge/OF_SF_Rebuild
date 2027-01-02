mod chat_maps;
mod hot_paths;
mod online;
mod explorer;
mod idle;
mod poster_hud;
mod visibility;
mod round_furniture;

use super::*;
use crate::{auth::Player, network::TestOutbox};
impl Scene {
    fn join_actor_in_world(
        &self,
        peer: &Peer,
        actor: pb::ScenePlayer,
        pose: Option<(Bytes, Bytes)>,
        pid: u32,
        world: u32,
    ) -> io::Result<()> {
        self.join_actor_with_device(peer, actor, pose, pid, world, None)
    }
    pub(super) fn join(&self, peer: &Peer) -> io::Result<()> {
        self.join_actor_in_world(
            peer,
            Scene::appearance(&pb::PlayerMainDataRsp::default(), &[]),
            None,
            0,
            1,
        )
    }
}

pub(super) fn peer(uid: u32, generation: u64, channel: u32) -> (Peer, TestOutbox) {
    Peer::for_test(
        Player {
            uid,
            slot: uid.to_string(),
            name: format!("native {uid}"),
            registered_at: 1,
            epoch: 1,
            explorer: false,
            timezone: 0,
            scene: 9999,
            channel,
        },
        generation,
    )
}
pub(super) fn drain(rx: &mut TestOutbox) -> Vec<Packet> {
    let mut out = Vec::new();
    while let Ok(p) = rx.try_recv() {
        out.push(p);
    }
    out
}
fn request(msg: u32, data: impl Message) -> Packet {
    Packet {
        msg_id: msg,
        packet_id: 17,
        body: wire(data),
    }
}

#[test]
fn extension_room_watch_has_individual_access_and_common_membership() {
    use of_mod_protocol::extension::{member_changed::Kind, stream_event::Body, Capability, ErrorCode, PublicChatKind};
    let scene = Scene::new();
    scene.enable_mod_view();
    let (a, _a_out) = peer(1000001, 1, 1);
    let (b, _b_out) = peer(1000002, 2, 1);
    let (c, _c_out) = peer(1000003, 3, 2);
    scene.join(&a).unwrap();
    scene.join(&b).unwrap();
    scene.join(&c).unwrap();
    let cap = Capability::SceneMembersWatch;
    let access = |who: &Peer| {
        let consent = scene.mod_consent(who, 1 << cap as u8).unwrap();
        let scope = scene.with_mod_role(who, consent, cap, |role| {
            Ok(role.scope(cap, PublicChatKind::Unspecified).unwrap())
        }).unwrap();
        (consent, scope)
    };
    let (a_consent, a_scope) = access(&a);
    let (b_consent, b_scope) = access(&b);
    let (c_consent, c_scope) = access(&c);
    assert_eq!(a_scope.key, b_scope.key);
    assert_ne!(a_scope.access, b_scope.access);
    assert_ne!(b_scope.key, c_scope.key);
    let (feed, snapshot) = scene.mod_room_feed(&a, a_consent, a_scope, None, true).unwrap();
    let (same, _) = scene.mod_room_feed(&b, b_consent, b_scope, None, false).unwrap();
    assert_eq!(feed.generation, same.generation);
    let snapshot = snapshot.unwrap();
    assert_eq!(snapshot.iter().map(|m| m.role_uid).collect::<Vec<_>>(), [a.player.uid, b.player.uid]);
    let wrong_room = scene.mod_room_feed(&c, c_consent, a_scope, None, true).err().unwrap();
    assert_eq!(wrong_room.code, ErrorCode::ScopeChanged as i32);
    scene.transfer_selected(&a, 5, (9999, 2), 1, 0).unwrap();
    let denied = scene.mod_room_feed(&a, a_consent, a_scope, None, false).err().unwrap();
    assert_eq!(denied.code, ErrorCode::ScopeChanged as i32);
    let (next, _) = scene.mod_room_feed(&b, b_consent, b_scope, Some((feed.generation, feed.sequence)), false).unwrap();
    let [(_, Body::MemberChanged(left))] = next.updates.as_slice() else { panic!("expected one member departure") };
    assert_eq!(left.kind, Kind::Left as i32);
    assert_eq!(left.member, Some(snapshot[0]));
    scene.mod_consent(&b, 0).unwrap();
    let revoked = scene.mod_room_feed(&b, b_consent, b_scope, None, false).err().unwrap();
    assert_eq!(revoked.code, ErrorCode::BindRequired as i32);
}

#[tokio::test]
#[ignore = "Requires OFSF_DATABASE_URL with CREATE SCHEMA"]
async fn postgres_extension_receipts_survive_reply_loss_and_scope_changes() -> anyhow::Result<()> {
    use of_mod_protocol::extension::{Capability, ErrorCode, PublicChatKind, SendPublicChat};
    use sqlx::{postgres::{PgConnectOptions, PgPoolOptions}, PgPool};
    use std::str::FromStr;
    let url = std::env::var("OFSF_DATABASE_URL")?;
    let admin = PgPool::connect(&url).await?;
    let schema = format!("mod_chat_test_{:032x}", rand::random::<u128>());
    sqlx::query(&format!("CREATE SCHEMA {schema}")).execute(&admin).await?;
    let opts = PgConnectOptions::from_str(&url)?.options([("search_path", schema.as_str())]);
    let pool = PgPoolOptions::new().max_connections(3).connect_with(opts).await?;
    sqlx::raw_sql(include_str!("../schema.sql")).execute(&pool).await?;
    crate::management::migrate(&pool).await?;
    for slot in ["1", "2", "3"] {
        sqlx::query("INSERT INTO of_native_players(slot,username,name,name_key,salt,verifier,epoch) VALUES($1,$1,$1,$1,'a','b',1)")
            .bind(slot).execute(&pool).await?;
    }
    let scene = Arc::new(Scene::new());
    scene.enable_mod_view();
    let chat = ChatStore::open(pool.clone()).await?;
    let (a, mut sender) = peer(1000001, 1, 1);
    let (b, mut observer) = peer(1000002, 2, 1);
    let (c, mut outside) = peer(1000003, 3, 2);
    scene.join(&a)?;
    scene.join(&b)?;
    scene.join(&c)?;
    for output in [&mut sender, &mut observer, &mut outside] { drain(output); }
    let cap = Capability::ChatPublicSend;
    let grant = scene.mod_consent(&a, 1 << cap as u8).unwrap();
    let scope = scene.with_mod_role(&a, grant, cap, |role| Ok(role.scopes()[0])).unwrap();
    assert_eq!(scope.stream.unwrap().kind, PublicChatKind::Nearby as i32);
    let command = |time: i64, low: u8| {
        let mut id = [0; 16];
        id[..6].copy_from_slice(&time.to_be_bytes()[2..]);
        id[6] = 0x70;
        id[8] = 0x80;
        id[15] = low;
        id.to_vec()
    };
    let req = SendPublicChat {
        binding_id: 90, expected_stream: scope.stream,
        expected_access_generation: scope.access_generation,
        command_id: command(millis(), 1), text: "公开聊天".into(),
    };
    let submit = |req| chat.submit_extension(scene.clone(), &a, grant, "realm", "mod", req);
    let lost_reply = submit(req.clone()).unwrap();
    drop(lost_reply);
    let receipt = submit(req.clone()).unwrap().await?.unwrap();
    let notice = observer.try_recv()?;
    assert_eq!(notice.msg_id, 1936);
    assert_eq!(pb::ChatMsgNotice::decode(notice.body)?.msg.unwrap().text, "公开聊天");
    assert!(observer.try_recv().is_err() && sender.try_recv().is_err() && outside.try_recv().is_err());
    let (stored, origin, room, map): (i64, String, i64, i64) = sqlx::query_as("SELECT seq,origin_module,room,subroom FROM of_native_messages")
        .fetch_one(&pool).await?;
    assert_eq!((stored as u64, origin.as_str()), (receipt.message_id, "mod"));
    assert_eq!((room, map), (1, 9999));
    scene.transfer_selected(&a, 10, (9999, 2), 1, 0)?;
    assert_eq!(submit(req.clone()).unwrap().await?.unwrap(), receipt);
    let altered = SendPublicChat { text: "different".into(), ..req.clone() };
    assert_eq!(submit(altered).unwrap().await?.unwrap_err().code, ErrorCode::CommandConflict as i32);
    let stale = SendPublicChat { command_id: command(millis(), 2), ..req.clone() };
    assert_eq!(submit(stale).unwrap().await?.unwrap_err().code, ErrorCode::ScopeChanged as i32);
    let expired = SendPublicChat { command_id: command(millis() - 6 * 60 * 1000, 3), ..req.clone() };
    assert_eq!(submit(expired.clone()).unwrap().await?.unwrap_err().code, ErrorCode::CommandExpired as i32);
    let watermarks: i64 = sqlx::query_scalar("SELECT count(*) FROM of_mod_chat_receipt_watermarks").fetch_one(&pool).await?;
    assert_eq!(watermarks, 1);
    assert_eq!(submit(expired).unwrap().await?.unwrap_err().code, ErrorCode::CommandExpired as i32);
    scene.mod_consent(&a, 0).unwrap();
    assert_eq!(submit(req).err().unwrap().code, ErrorCode::BindRequired as i32);
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM of_native_messages").fetch_one(&pool).await?, 1);
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM of_mod_chat_receipts").fetch_one(&pool).await?, 1);
    chat_maps::check_restored_chat(&chat, &pool).await?;
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE")).execute(&admin).await?;
    Ok(())
}

#[test]
fn snapshot_movement_transfer_and_old_disconnect() {
    let scene = Scene::new();
    let (a, mut a_out) = peer(1000001, 1, 1);
    let (b, mut b_out) = peer(1000002, 2, 1);
    let (c, mut c_out) = peer(1000003, 3, 2);
    scene.join(&a).unwrap();
    scene.join(&b).unwrap();
    scene.join(&c).unwrap();
    let join = drain(&mut b_out);
    assert_eq!(join[0].msg_id, 1016);
    let snapshot = pb::SceneDataNotice::decode(join[0].body.clone())
        .unwrap()
        .data
        .unwrap();
    assert_eq!(
        (
            snapshot.channel_id,
            snapshot.players[0].player_id,
            snapshot.players.len()
        ),
        (1, b.player.uid, 2)
    );
    assert_eq!(join[1].msg_id, 1208);
    let already_present = pb::ServerSceneSyncDataNotice::decode(join[1].body.clone()).unwrap();
    assert_eq!(already_present.data.len(), 1);
    let arrived = &already_present.data[0];
    assert_eq!(arrived.player_id, a.player.uid);
    assert_eq!(
        arrived.server_data[0].action_type,
        pb::SceneActionType::Enter as i32
    );
    assert_eq!(
        arrived.server_data[0].player.as_ref(),
        Some(&snapshot.players[1])
    );
    let joined_later: Vec<_> = drain(&mut a_out)
        .into_iter()
        .filter(|packet| packet.msg_id == 1208)
        .collect();
    assert_eq!(joined_later.len(), 1);
    let joined_later = pb::ServerSceneSyncDataNotice::decode(joined_later[0].body.clone()).unwrap();
    assert_eq!(joined_later.data.len(), 1);
    assert_eq!(joined_later.data[0].player_id, b.player.uid);
    assert!(drain(&mut c_out).iter().all(|packet| packet.msg_id != 1208));
    let character = pb::CharacterRecorderData {
        char_id: 101001,
        pos: Some(pb::Vector3 {
            x: 321,
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut raw = pb::PlayerRecorderData {
        char_recorder_data_lst: vec![character],
        ..Default::default()
    }
    .encode_to_vec();
    raw.extend_from_slice(&[0xa0, 0x06, 0x2a]); // Unknown Mod field 100.
    let packet = request(
        1203,
        messages::RecordReq {
            data: raw.clone().into(),
        },
    );
    assert!(scene.handle(&a, &packet).unwrap());
    let recovered = a_out.try_recv().unwrap();
    assert_eq!(recovered.msg_id, 1208);
    assert_eq!(pb::ServerSceneSyncDataNotice::decode(recovered.body).unwrap(), joined_later);
    for reader in [&mut a_out, &mut b_out] {
        let p = reader.try_recv().unwrap();
        assert_eq!((p.msg_id, p.packet_id), (1206, 0));
        let notice = messages::MovementNotice::decode(p.body).unwrap();
        let actor = notice.data.unwrap();
        assert_eq!(actor.player_id, a.player.uid);
        assert_eq!(actor.data.as_ref(), raw.as_slice());
    }
    assert!(drain(&mut c_out).is_empty());
    assert_eq!(
        pb::Vector3::decode(scene.pose(&a).unwrap().2).unwrap().x,
        321
    );
    for _ in 0..600 {
        assert!(scene.handle(&a, &packet).unwrap());
    }
    assert!(drain(&mut a_out).is_empty() && drain(&mut b_out).is_empty());
    for packet_id in [0, 0, 18] {
        let next = Packet { packet_id, body: packet.body.clone(), msg_id: 1203 };
        assert!(scene.handle(&a, &next).unwrap());
    }
    for reader in [&mut a_out, &mut b_out] {
        let notices = drain(reader);
        assert_eq!(notices.len(), 3);
        for notice in notices {
            let record = messages::MovementNotice::decode(notice.body).unwrap().data.unwrap();
            assert_eq!(record.data.as_ref(), raw.as_slice());
        }
    }
    scene
        .handle(
            &a,
            &request(
                1201,
                pb::ChangeSceneChannelReq {
                    scene_id: 9999,
                    channel_label: 2,
                    ..Default::default()
                },
            ),
        )
        .unwrap();
    let moves = drain(&mut a_out);
    assert_eq!(
        (moves[0].msg_id, moves[1].msg_id, moves[2].msg_id),
        (1202, 1016, 1208)
    );
    let moved_room = pb::ServerSceneSyncDataNotice::decode(moves[2].body.clone()).unwrap();
    assert_eq!(moved_room.data.len(), 1);
    assert_eq!(moved_room.data[0].player_id, c.player.uid);
    assert_eq!(scene.location(&a), Some((9999, 2)));
    for (subscriber, kind) in [(&mut b_out, 2), (&mut c_out, 1)] {
        let packet = subscriber.try_recv().unwrap();
        let evt = pb::ServerSceneSyncDataNotice::decode(packet.body).unwrap();
        assert_eq!(evt.data[0].server_data[0].action_type, kind);
    }
    scene.leave(&a);
    let (replacement, _out) = peer(a.player.uid, 8, 2);
    scene.join(&replacement).unwrap();
    scene.leave(&a);
    assert_eq!(scene.location(&replacement), Some((9999, 2)));
}

#[test]
fn public_room_visibility_follows_round_entry_exit_and_movement() {
    let scene = Scene::new();
    let (round, mut round_out) = peer(1000001, 1, 1);
    let (public, mut public_out) = peer(1000002, 2, 1);
    scene.join(&round).unwrap();
    scene.join(&public).unwrap();
    drain(&mut round_out);
    drain(&mut public_out);
    scene.set_round_room(&round, 37);
    let change = public_out.try_recv().unwrap();
    let left = pb::ServerSceneSyncDataNotice::decode(change.body).unwrap();
    assert_eq!(left.data[0].player_id, round.player.uid);
    assert_eq!(left.data[0].server_data[0].action_type, pb::SceneActionType::Leave as i32);

    let (joining_public, mut public_join) = peer(1000003, 3, 1);
    scene.join(&joining_public).unwrap();
    let roster = pb::SceneDataNotice::decode(public_join.try_recv().unwrap().body).unwrap().data.unwrap();
    assert_eq!(roster.players.iter().map(|p| p.player_id).collect::<Vec<_>>(), [joining_public.player.uid, public.player.uid]);
    assert!(drain(&mut round_out).is_empty());
    let (joining_round, mut round_join) = peer(1000004, 4, 1);
    scene.set_round_room(&joining_round, 37);
    scene.join(&joining_round).unwrap();
    let roster = pb::SceneDataNotice::decode(round_join.try_recv().unwrap().body).unwrap().data.unwrap();
    assert_eq!(roster.players.iter().map(|p| p.player_id).collect::<Vec<_>>(), [joining_round.player.uid, round.player.uid]);
    for out in [&mut round_out, &mut public_out, &mut public_join, &mut round_join] { drain(out); }
    let move_packet = request(1203, messages::RecordReq {
        data: wire(pb::PlayerRecorderData {
            char_recorder_data_lst: vec![pb::CharacterRecorderData {
                char_id: 101001,
                pos: Some(pb::Vector3 { x: 123, ..Default::default() }),
                ..Default::default()
            }],
            ..Default::default()
        }),
    });
    scene.handle(&round, &move_packet).unwrap();
    assert_eq!(round_join.try_recv().unwrap().msg_id, 1206);
    assert!(public_out.try_recv().is_err() && public_join.try_recv().is_err());
    scene.set_round_room(&round, 0);
    for out in [&mut public_out, &mut public_join] {
        let entered = pb::ServerSceneSyncDataNotice::decode(out.try_recv().unwrap().body).unwrap();
        assert_eq!(entered.data[0].player_id, round.player.uid);
        let data = &entered.data[0].server_data[0];
        assert_eq!(data.action_type, pb::SceneActionType::Enter as i32);
        assert_eq!(data.player.as_ref().unwrap().team.as_ref().unwrap().char1.as_ref().unwrap().pos.unwrap().x, 123);
    }
}

#[test]
fn legacy_team_donors_are_unique_in_scene_and_movement() {
    let scene = Scene::new();
    let (mut source, mut source_out) = peer(1000001, 1, 1);
    source.resource_version = Arc::from("5000-01-01-00-00-00");
    let (legacy, mut legacy_out) = peer(1000002, 2, 1);
    scene.join(&legacy).unwrap();
    drain(&mut legacy_out);
    let member = |char_id| Some(pb::SceneCharacter { char_id, ..Default::default() });
    let actor = pb::ScenePlayer {
        team: Some(pb::SceneTeam {
            char1: member(202003), char2: member(202004), char3: member(101001),
        }),
        ..Default::default()
    };
    scene.join_actor_in_world(&source, actor, None, 1, 1).unwrap();
    let entered = pb::ServerSceneSyncDataNotice::decode(legacy_out.try_recv().unwrap().body).unwrap();
    let team = entered.data[0].server_data[0].player.as_ref().unwrap().team.as_ref().unwrap();
    assert_eq!((team.char1.as_ref().unwrap().char_id, team.char2.as_ref().unwrap().char_id), (202001, 202002));
    assert_eq!(team.char2.as_ref().unwrap().outfit_preset.as_ref().unwrap().clothes, 4022023);
    drain(&mut source_out);
    let record = |ids: [u32; 2]| {
        let mut encoded = pb::PlayerRecorderData {
            char_recorder_data_lst: ids.into_iter().map(|char_id| pb::CharacterRecorderData {
                char_id, ..Default::default()
            }).collect(),
            ..Default::default()
        }.encode_to_vec();
        encoded.extend_from_slice(&[0xa8, 0x06, 0x2b]);
        Bytes::from(encoded)
    };
    scene.handle(&source, &request(1203, messages::RecordReq { data: record([202003, 202004]) })).unwrap();
    for (out, ids) in [(&mut source_out, [202003, 202004]), (&mut legacy_out, [202001, 202002])] {
        let msg = messages::MovementNotice::decode(out.try_recv().unwrap().body).unwrap();
        assert_eq!(msg.data.unwrap().data, record(ids));
    }
}

#[test]
fn changing_channel_clears_old_furniture_only_for_the_moving_client() {
    let scene = Scene::new();
    let (a, mut a_out) = peer(1000001, 1, 1);
    let (b, mut b_out) = peer(1000002, 2, 1);
    scene.join(&a).unwrap();
    scene.join(&b).unwrap();
    let layout = |owner| pb::SceneData {
        scene_garden_data: Some(pb::SceneGardenData {
            furniture_player_map: [(71, owner), (72, owner)].into(),
            garden_furniture_info_map: [(71, pb::FurnitureDetailsInfo::default())].into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    scene.stage_house((9999, 1), &a, layout(b.player.uid), 0);
    scene.stage_house((9999, 2), &a, layout(a.player.uid), 0);
    drain(&mut a_out);
    drain(&mut b_out);
    scene.handle(&a, &request(1201, pb::ChangeSceneChannelReq {
        scene_id: 9999,
        channel_label: 2,
        ..Default::default()
    })).unwrap();
    let next = drain(&mut a_out);
    let ids: Vec<_> = next.iter().take(3).map(|p| p.msg_id).collect();
    assert_eq!(ids, [2614, 1202, 1016]);
    let clear = pb::GardenFurnitureBatchUpdateNotice::decode(next[0].body.clone()).unwrap();
    assert_eq!(clear.player_id, b.player.uid);
    assert!(clear.new_furniture_list.is_empty());
    let target = pb::SceneDataNotice::decode(next[2].body.clone()).unwrap().data.unwrap();
    assert_eq!(target.scene_garden_data.unwrap().furniture_player_map[&71], a.player.uid);
    assert!(drain(&mut b_out).iter().all(|p| p.msg_id != 2614));
    assert_eq!(
        scene.existing_room((9999, 1)).unwrap().lock().unwrap().garden.as_ref().unwrap()
            .scene_garden_data.as_ref().unwrap().furniture_player_map[&71],
        b.player.uid
    );
}
#[test]
fn legacy_visitors_observe_donors_while_restored_actor_and_mod_fields_stay_intact() {
    let scene = Scene::new();
    let (mut a, mut ar) = peer(1000001, 1, 3);
    a.resource_version = Arc::from("6000-01-01-00-00-00");
    let (b, mut br) = peer(1000002, 2, 3);
    let (c, mut cr) = peer(1000003, 3, 3);
    scene.join(&b).unwrap();
    drain(&mut br);
    let mut main =
        pb::PlayerMainDataRsp::decode(include_bytes!("../../content/starter-main.pb").as_slice())
            .unwrap();
    main.team = Some(pb::Team {
        char1: 102003,
        char2: 103001,
        char3: 101001,
    });
    let actor = Scene::appearance(&main, Scene::starter_inventory(true));
    scene.join_actor_in_world(&a, actor, None, 1, 1).unwrap();
    let entry = br.try_recv().unwrap();
    assert_eq!(entry.msg_id, 1208);
    let legacy = pb::ServerSceneSyncDataNotice::decode(entry.body)
        .unwrap()
        .data
        .remove(0)
        .server_data
        .remove(0)
        .player
        .unwrap()
        .team
        .unwrap();
    let donor = legacy.char1.unwrap();
    assert_eq!(
        (donor.char_id, donor.outfit_preset.unwrap().hat),
        (102001, 4012011)
    );
    assert_eq!(legacy.char2.unwrap().char_id, 103002);
    let own = pb::SceneDataNotice::decode(ar.try_recv().unwrap().body)
        .unwrap()
        .data
        .unwrap();
    assert_eq!(
        own.players[0]
            .team
            .as_ref()
            .unwrap()
            .char1
            .as_ref()
            .unwrap()
            .char_id,
        102003
    );
    scene.join(&c).unwrap();
    let entry = cr.try_recv().unwrap();
    let old = pb::SceneDataNotice::decode(entry.body)
        .unwrap()
        .data
        .unwrap();
    assert_eq!(
        old.players
            .iter()
            .find(|v| v.player_id == a.player.uid)
            .unwrap()
            .team
            .as_ref()
            .unwrap()
            .char1
            .as_ref()
            .unwrap()
            .char_id,
        102001
    );
    drain(&mut ar);
    drain(&mut br);
    drain(&mut cr);
    let build = |id| {
        let mut inner = pb::CharacterRecorderData {
            char_id: id,
            pos: Some(pb::Vector3 {
                x: 421,
                ..Default::default()
            }),
            ..Default::default()
        }
        .encode_to_vec();
        inner.extend_from_slice(&[0xa0, 0x06, 0x2a]);
        let mut rec = messages::Record {
            actors: vec![inner.into()],
        }
        .encode_to_vec();
        rec.extend_from_slice(&[0xa8, 0x06, 0x2b]);
        Bytes::from(rec)
    };
    scene
        .handle(
            &a,
            &request(
                1203,
                messages::RecordReq {
                    data: build(102003),
                },
            ),
        )
        .unwrap();
    let recovered = ar.try_recv().unwrap();
    assert_eq!(recovered.msg_id, 1208);
    assert_eq!(pb::ServerSceneSyncDataNotice::decode(recovered.body).unwrap().data[0].player_id, c.player.uid);
    for (reader, id) in [(&mut ar, 102003), (&mut br, 102001), (&mut cr, 102001)] {
        let notice = messages::MovementNotice::decode(reader.try_recv().unwrap().body).unwrap();
        assert_eq!(notice.data.unwrap().data, build(id));
    }
    assert_eq!(
        pb::Vector3::decode(scene.pose(&a).unwrap().2).unwrap().x,
        421
    );
    crate::profile::roster::main_view(&mut main, "custom-locale");
    assert_eq!(
        main.team.unwrap(),
        pb::Team {
            char1: 101001,
            char2: 0,
            char3: 0
        }
    );
}

#[test]
fn native_chat_isolation_and_ping() {
    let scene = Scene::new();
    let (a, mut ar) = peer(1000001, 1, 1);
    let (b, mut br) = peer(1000002, 2, 1);
    let (c, mut cr) = peer(1000003, 3, 2);
    for p in [&a, &b, &c] {
        scene.join(p).unwrap();
    }
    drain(&mut ar);
    drain(&mut br);
    drain(&mut cr);
    let say = |sender: &Peer, text: &str| pb::ChatMsgData {
        player_id: sender.player.uid,
        text: text.to_owned(),
        ..Default::default()
    };
    scene.publish_chat(&a, 17, 0, 0, say(&a, "near")).unwrap();
    assert_eq!(ar.try_recv().unwrap().msg_id, 1934);
    assert_eq!(br.try_recv().unwrap().msg_id, 1936);
    assert!(drain(&mut cr).is_empty());
    scene
        .publish_chat(&c, 17, 2, a.player.uid, say(&c, "private"))
        .unwrap();
    let dm = pb::ChatMsgNotice::decode(ar.try_recv().unwrap().body).unwrap();
    assert_eq!((dm.r#type, dm.msg.unwrap().player_id), (2, c.player.uid));
    assert!(drain(&mut br).is_empty());
    scene
        .handle(
            &a,
            &request(
                1007,
                pb::PlayerPingReq {
                    client_time_ms: -42,
                },
            ),
        )
        .unwrap();
    let ping = ar.try_recv().unwrap();
    assert_eq!((ping.msg_id, ping.packet_id), (1008, 17));
    assert_eq!(
        pb::PlayerPingRsp::decode(ping.body).unwrap().client_time_ms,
        -42
    );
}

#[test]
fn authored_scenery_and_owned_appearance_match_pristine_native_role() {
    let mut main =
        pb::PlayerMainDataRsp::decode(include_bytes!("../../content/starter-main.pb").as_slice())
            .unwrap();
    let inventory = Scene::starter_inventory(true);
    let expected =
        pb::ScenePlayer::decode(include_bytes!("templates/actor.pb").as_slice()).unwrap();
    assert_eq!(Scene::appearance(&main, inventory), expected);
    main.characters
        .iter_mut()
        .find(|c| c.character_id == 101001)
        .unwrap()
        .level = 14;
    let actor = Scene::appearance(&main, inventory);
    assert_eq!(
        actor.team.as_ref().unwrap().char1.as_ref().unwrap().char_lv,
        14
    );
    let scene = Scene::new();
    let (a, mut rx) = peer(1000001, 1, 4);
    scene.join_actor_in_world(&a, actor, None, 1, 1).unwrap();
    drain(&mut rx);
    scene
        .handle(
            &a,
            &request(
                1201,
                pb::ChangeSceneChannelReq {
                    scene_id: 1,
                    channel_label: 4,
                    ..Default::default()
                },
            ),
        )
        .unwrap();
    let packet = drain(&mut rx)
        .into_iter()
        .find(|p| p.msg_id == 1016)
        .unwrap();
    let snapshot = pb::SceneDataNotice::decode(packet.body)
        .unwrap()
        .data
        .unwrap();
    assert_eq!(
        (snapshot.flag_ids.len(), snapshot.collections.len()),
        (59, 12)
    );
    assert!(!snapshot.flag_ids.contains(&11021));
    assert!(snapshot
        .collections
        .iter()
        .all(|row| row.exp == 0 && row.item_map.is_empty()));
    // The sender moved to scene 1. Only listeners in that scene and
    // channel receive the nearby notice; plaza 4 is a different room.
    let (mut b, mut other) = peer(1000002, 2, 4);
    std::sync::Arc::get_mut(&mut b.player).unwrap().scene = 1;
    scene.join(&b).unwrap();
    let (c, mut plaza) = peer(1000003, 3, 4);
    scene.join(&c).unwrap();
    drain(&mut other);
    drain(&mut plaza);
    scene
        .publish_chat(
            &a,
            1,
            0,
            0,
            pb::ChatMsgData {
                text: "频道 4".into(),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(other.try_recv().unwrap().msg_id, 1936);
    assert!(drain(&mut plaza).is_empty());
    scene
        .handle(&a, &request(1203, messages::RecordReq::default()))
        .unwrap();
    let motion = drain(&mut other);
    assert_eq!(motion.iter().map(|p| p.msg_id).collect::<Vec<_>>(), [1206]);
    assert!(drain(&mut plaza).is_empty());
}

#[tokio::test]
#[ignore = "Requires OFSF_DATABASE_URL with CREATE SCHEMA"]
async fn postgres_offline_chat_restarts_with_unread_and_pair_isolation() -> anyhow::Result<()> {
    use sqlx::{
        postgres::{PgConnectOptions, PgPoolOptions},
        PgPool,
    };
    use std::str::FromStr;
    let url = std::env::var("OFSF_DATABASE_URL")?;
    let admin = PgPool::connect(&url).await?;
    let schema = format!("scene_test_{:032x}", rand::random::<u128>());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let opts = PgConnectOptions::from_str(&url)?.options([("search_path", schema.as_str())]);
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(opts)
        .await?;
    sqlx::raw_sql(include_str!("../schema.sql"))
        .execute(&pool)
        .await?;
    sqlx::raw_sql(include_str!("../social.sql"))
        .execute(&pool)
        .await?;
    crate::management::migrate(&pool).await?;
    for i in 1..=3 {
        let s = i.to_string();
        sqlx::query("INSERT INTO of_native_players(slot,username,name,name_key,salt,verifier,epoch) VALUES($1,$1,$1,$1,'a','b',1)").bind(s).execute(&pool).await?;
    }
    let (a, mut first) = peer(1000001, 1, 1);
    let (b, mut second) = peer(1000002, 2, 1);
    let (c, mut third) = peer(1000003, 3, 1);
    {
        let chat = ChatStore::open(pool.clone()).await?;
        let scene = Scene::new();
        scene.join(&a)?;
        drain(&mut first);
        let dm = request(
            1933,
            pb::SendChatMsgReq {
                r#type: 2,
                player_id: b.player.uid,
                text: "offline".into(),
                ..Default::default()
            },
        );
        chat.handle(&scene, &a, &dm).await?;
        let ack = pb::SendChatMsgRsp::decode(first.try_recv()?.body)?;
        assert_eq!((ack.status, ack.text.as_str()), (1, "offline"));
        chat.handle(&scene, &a, &dm).await?;
        assert_ne!(
            pb::SendChatMsgRsp::decode(first.try_recv()?.body)?.status,
            1
        );
        scene.leave(&a);
    }
    let chat = ChatStore::open(pool.clone()).await?;
    let scene = Scene::new();
    for (p, rx) in [(&b, &mut second), (&c, &mut third)] {
        scene.join(p)?;
        drain(rx);
        chat.sync(&scene, p).await?;
    }
    let contacts = pb::PrivateChatOfflineNotice::decode(second.try_recv()?.body)?;
    assert_eq!(contacts.offline_msg[0].player_id, a.player.uid);
    assert!(contacts.offline_msg[0].is_new_msg);
    let history = request(
        2013,
        pb::PrivateChatMsgRecordReq {
            target_player_id: a.player.uid,
        },
    );
    for (p, rx, count) in [(&c, &mut third, 0), (&b, &mut second, 1)] {
        drain(rx);
        chat.handle(&scene, p, &history).await?;
        let records = pb::PrivateChatMsgRecordRsp::decode(rx.try_recv()?.body)?;
        assert_eq!((records.status, records.msg_record.len()), (1, count));
    }
    chat.sync(&scene, &b).await?;
    assert!(
        !pb::PrivateChatOfflineNotice::decode(second.try_recv()?.body)?.offline_msg[0].is_new_msg
    );
    scene.join(&a)?;
    drain(&mut first);
    drain(&mut second);
    drain(&mut third);
    // Hold the FIRST broadcast permission. The second SQL commit must be visible
    // before releasing it, and neither its native delivery nor receipt may pass it.
    let (one, ack1) = chat.enqueue(&scene, &a, 1, 0, "first".into(), 0).await?;
    let one = one.await??;
    assert_eq!(one.status, 1);
    let (mut two, ack2) = chat.enqueue(&scene, &b, 1, 0, "second".into(), 0).await?;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM of_native_messages WHERE kind=1 AND room=1",
            )
            .fetch_one(&pool)
            .await?;
            if count == 2 {
                return Ok::<_, sqlx::Error>(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await??;
    assert!(matches!(
        two.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    assert!(drain(&mut third).is_empty());
    scene.publish_saved_chat(&a, 8, 0, one)?;
    drop(ack1);
    let two = two.await??;
    assert_eq!(two.status, 1);
    scene.publish_saved_chat(&b, 9, 0, two)?;
    drop(ack2);
    for expected in ["first", "second"] {
        let item = third.try_recv()?;
        assert_eq!(item.msg_id, 1936);
        assert_eq!(
            pb::ChatMsgNotice::decode(item.body)?.msg.unwrap().text,
            expected
        );
    }
    let switch = request(1930, pb::ChangeChatChannelReq { channel_id: 37 });
    chat.handle(&scene, &a, &switch).await?;
    let restored: i32 = sqlx::query_scalar("SELECT world_chat FROM of_native_players WHERE uid=$1")
        .bind(i64::from(a.player.uid))
        .fetch_one(&pool)
        .await?;
    assert_eq!(restored, 37);
    scene.leave(&a);
    drain(&mut first);
    scene.join_actor_in_world(
        &a,
        Scene::appearance(&pb::PlayerMainDataRsp::default(), &[]),
        None,
        18,
        restored as u32,
    )?;
    let welcome = drain(&mut first)
        .into_iter()
        .find(|p| p.msg_id == 1931)
        .unwrap();
    assert_eq!(
        pb::ChangeChatChannelRsp::decode(welcome.body)?.channel_id,
        37
    );
    drop(chat);
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await?;
    Ok(())
}
