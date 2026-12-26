use super::super::tests::{peer, receive, Client};
use super::*;
use crate::bridge::fixture::Game;

fn ride(scene: u32, action: &str) -> Value {
    json!({"id":-32, "channel":"4", "scene":scene, "action":action})
}

async fn send(client: &mut Client, command: &str, request: &Value) {
    client.write_all(&frame(command, request)).await.unwrap();
}

async fn denied(client: &mut Client, command: &str, request: Value, code: &str) {
    send(client, command, &request).await;
    let reply = receive(client, "ERR").await;
    assert_eq!(reply["code"], code);
    assert_eq!(reply["id"], request["id"]);
}

async fn sync(client: &mut Client, scene: u32) -> Value {
    send(client, "RIDE", &ride(scene, "sync")).await;
    let reply = receive(client, "OK").await;
    assert_eq!(reply["id"], -32);
    assert_eq!(reply["scene"], scene);
    assert_eq!(reply["channel"], "4");
    assert!(reply["riders"].is_array());
    reply
}

async fn event(client: &mut Client, scene: u32, uid: u32, mounted: bool) {
    assert_eq!(
        receive(client, "RIDEMSG").await,
        json!({"channel":"4","scene":scene,"uid":uid,"mounted":mounted})
    );
}

// A state change is broadcast before its acknowledgement, including to its sender.
async fn toggle(client: &mut Client, scene: u32, uid: u32, mounted: bool, changed: bool) {
    send(
        client,
        "RIDE",
        &ride(scene, if mounted { "on" } else { "off" }),
    )
    .await;
    if changed {
        event(client, scene, uid, mounted).await;
    }
    assert_eq!(
        receive(client, "OK").await,
        json!({"id":-32,"channel":"4","scene":scene,"uid":uid,"mounted":mounted})
    );
}

async fn fence(client: &mut Client) {
    send(client, "PING", &json!({"id":91})).await;
    assert_eq!(receive(client, "PONG").await["id"], 91);
}

#[tokio::test]
async fn ride_is_opt_in_scene_local_and_transparent_to_legacy_chat() {
    timeout(Duration::from_secs(5), async {
        let service = Arc::new(Server::new("4").unwrap());
        let (stop, end) = watch::channel(false);
        let mut game = Game::new().await;
        let (mut a, first) = peer(&service, Some(game.bind(1, 4).await), "a", end.clone()).await;
        let (mut b, second) = peer(&service, Some(game.bind(2, 4).await), "b", end.clone()).await;
        let (mut c, third) = peer(&service, Some(game.bind(3, 4).await), "c", end.clone()).await;
        let (mut old, legacy) =
            peer(&service, Some(game.bind(4, 4).await), "old", end.clone()).await;
        let (mut chat, plain) = peer(&service, None, "chat", end).await;
        denied(&mut chat, "RIDE", ride(1, "sync"), "ride_unbound").await;
        denied(&mut a, "RIDE", ride(1, "on"), "ride_sync_required").await;
        assert_eq!(
            sync(&mut a, 1).await,
            json!({
                "id":-32,"channel":"4","scene":1,"uid":10001,"mounted":false,"riders":[]
            })
        );
        sync(&mut b, 1).await;
        sync(&mut c, 2).await;
        toggle(&mut a, 1, 10001, true, true).await;
        event(&mut b, 1, 10001, true).await;
        toggle(&mut a, 1, 10001, true, false).await;
        assert_eq!(sync(&mut b, 1).await["riders"], json!([10001]));
        denied(&mut a, "RIDE", ride(2, "off"), "ride_sync_required").await;
        assert_eq!(sync(&mut a, 2).await["mounted"], false);
        event(&mut b, 1, 10001, false).await;
        assert_eq!(sync(&mut b, 1).await["riders"], json!([]));
        toggle(&mut a, 2, 10001, true, true).await;
        event(&mut c, 2, 10001, true).await;
        toggle(&mut a, 2, 10001, false, true).await;
        event(&mut c, 2, 10001, false).await;
        toggle(&mut a, 2, 10001, false, false).await;
        for client in [&mut b, &mut c, &mut old, &mut chat] {
            fence(client).await;
        }
        stop.send(true).unwrap();
        for task in [first, second, third, legacy, plain] {
            task.await.unwrap().unwrap();
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn replacement_session_owns_the_actor_and_survives_late_close() {
    timeout(Duration::from_secs(5), async {
        let service = Arc::new(Server::new("4").unwrap());
        let (stop, end) = watch::channel(false);
        let mut game = Game::new().await;
        let mut other = Game::new().await;
        let (mut a, first) = peer(&service, Some(game.bind(7, 4).await), "a", end.clone()).await;
        let (mut b, second) = peer(&service, Some(other.bind(7, 4).await), "b", end.clone()).await;
        let (mut viewer, third) = peer(&service, Some(game.bind(8, 4).await), "viewer", end).await;
        sync(&mut viewer, 1).await;
        sync(&mut a, 1).await;
        toggle(&mut a, 1, 10007, true, true).await;
        event(&mut viewer, 1, 10007, true).await;
        assert_eq!(sync(&mut b, 1).await["riders"], json!([]));
        event(&mut viewer, 1, 10007, false).await;
        toggle(&mut b, 1, 10007, true, true).await;
        event(&mut viewer, 1, 10007, true).await;
        for action in ["on", "off"] {
            denied(&mut a, "RIDE", ride(1, action), "ride_sync_required").await;
        }
        drop(a);
        first.await.unwrap().unwrap();
        for client in [&mut viewer, &mut b] {
            assert_eq!(receive(client, "EVENT").await["nick"], "a");
        }
        assert_eq!(sync(&mut viewer, 1).await["riders"], json!([10007]));
        drop(b);
        second.await.unwrap().unwrap();
        event(&mut viewer, 1, 10007, false).await;
        assert_eq!(receive(&mut viewer, "EVENT").await["nick"], "b");
        assert_eq!(sync(&mut viewer, 1).await["riders"], json!([]));
        stop.send(true).unwrap();
        third.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn revoked_or_moved_binding_cannot_broadcast_and_abort_releases_ride() {
    timeout(Duration::from_secs(5), async {
        for channel in [None, Some(4), Some(5)] {
            let service = Arc::new(Server::new("4").unwrap());
            let (stop, end) = watch::channel(false);
            let mut game = Game::new().await;
            let (mut a, first) =
                peer(&service, Some(game.bind(1, 4).await), "a", end.clone()).await;
            let (mut b, second) =
                peer(&service, Some(game.bind(2, 4).await), "b", end.clone()).await;
            let (mut other, third) = peer(&service, Some(game.bind(3, 5).await), "c", end).await;
            send(
                &mut other,
                "RIDE",
                &json!({"channel":"5","action":"sync","scene":1}),
            )
            .await;
            assert_eq!(receive(&mut other, "OK").await["riders"], json!([]));
            sync(&mut b, 1).await;
            sync(&mut a, 1).await;
            toggle(&mut a, 1, 10001, true, true).await;
            event(&mut b, 1, 10001, true).await;
            denied(&mut a, "JOIN", json!({"channel":"5"}), "not_in_channel").await;
            denied(
                &mut a,
                "RIDE",
                json!({"channel":"5","scene":1,"action":"sync"}),
                "not_in_channel",
            )
            .await;
            let old = service.nicks.lock().unwrap()["A"].clone();
            match channel {
                Some(ch) => game.change_scope(1, ch).await,
                None => game.revoke(1).await,
            }
            while actor(&old).is_some() {
                tokio::task::yield_now().await;
            }
            drop(old);
            denied(&mut a, "RIDE", ride(1, "on"), "ride_unbound").await;
            assert_eq!(sync(&mut b, 1).await["riders"], json!([]));
            // player_ws cancels the relay future when a binding is lost.
            first.abort();
            assert!(first.await.unwrap_err().is_cancelled());
            event(&mut b, 1, 10001, false).await;
            assert_eq!(receive(&mut b, "EVENT").await["nick"], "a");
            fence(&mut other).await;
            stop.send(true).unwrap();
            second.await.unwrap().unwrap();
            third.await.unwrap().unwrap();
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn forged_actor_and_oversized_or_malformed_frames_cannot_change_state() {
    timeout(Duration::from_secs(5), async {
        let service = Arc::new(Server::new("4").unwrap());
        let (stop, end) = watch::channel(false);
        let mut game = Game::new().await;
        let (mut a, first) = peer(&service, Some(game.bind(1, 4).await), "a", end.clone()).await;
        let (mut b, second) = peer(&service, Some(game.bind(2, 4).await), "b", end).await;
        sync(&mut b, 1).await;
        sync(&mut a, 1).await;
        for key in [
            "uid", "actor", "role", "model", "pet", "position", "scale", "mounted",
        ] {
            let mut request = ride(1, "on");
            request[key] = json!(10002);
            denied(&mut a, "RIDE", request, "bad_ride").await;
        }
        for scene in json!([0, -1, 2147483648_u32, 1.5, "1", null, {}, []])
            .as_array()
            .unwrap()
        {
            let mut request = ride(1, "on");
            request["scene"] = scene.clone();
            denied(&mut a, "RIDE", request, "bad_ride").await;
        }
        denied(
            &mut a,
            "RIDEMSG",
            json!({"channel":"4","uid":10002,"scene":1,"mounted":true}),
            "unknown_command",
        )
        .await;
        denied(&mut a, "RIDE", ride(1, "mount"), "bad_ride").await;
        assert_eq!(sync(&mut b, 1).await["riders"], json!([]));
        // Spaces are still part of the counted wire request, including its LF.
        for size in [257, 256] {
            let mut bytes = frame("RIDE", &ride(1, "on")).to_vec();
            bytes.pop();
            bytes.resize(size - 1, b' ');
            bytes.push(b'\n');
            a.write_all(&bytes).await.unwrap();
            if size > 256 {
                assert_eq!(receive(&mut a, "ERR").await["code"], "bad_ride");
            } else {
                event(&mut a, 1, 10001, true).await;
                assert_eq!(receive(&mut a, "OK").await["uid"], 10001);
                event(&mut b, 1, 10001, true).await;
            }
        }
        stop.send(true).unwrap();
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn rate_limit_never_prevents_dismount_or_channel_leave() {
    timeout(Duration::from_secs(5), async {
        for dismount in [false, true] {
            let service = Arc::new(Server::new("4").unwrap());
            let (stop, end) = watch::channel(false);
            let mut game = Game::new().await;
            let (mut a, first) =
                peer(&service, Some(game.bind(1, 4).await), "a", end.clone()).await;
            let (mut b, second) = peer(&service, Some(game.bind(2, 4).await), "b", end).await;
            sync(&mut b, 1).await;
            sync(&mut a, 1).await;
            toggle(&mut a, 1, 10001, true, true).await;
            event(&mut b, 1, 10001, true).await;
            for _ in 0..4 {
                assert_eq!(sync(&mut a, 1).await["riders"], json!([10001]));
            }
            for action in ["on", "sync"] {
                denied(&mut a, "RIDE", ride(1, action), "ride_rate_limited").await;
            }
            if dismount {
                toggle(&mut a, 1, 10001, false, true).await;
                toggle(&mut a, 1, 10001, false, false).await;
            }
            send(&mut a, "LEAVE", &json!({"channel":"4"})).await;
            receive(&mut a, "OK").await;
            event(&mut b, 1, 10001, false).await;
            assert_eq!(receive(&mut b, "EVENT").await["type"], "leave");
            denied(&mut a, "RIDE", ride(1, "off"), "not_in_channel").await;
            send(&mut a, "JOIN", &json!({"channel":"4"})).await;
            receive(&mut a, "OK").await;
            assert_eq!(receive(&mut b, "EVENT").await["type"], "join");
            denied(&mut a, "RIDE", ride(1, "off"), "ride_sync_required").await;
            assert_eq!(sync(&mut b, 1).await["riders"], json!([]));
            assert!(service.shard("4").lock().unwrap()["4"]
                .rides
                .mounted
                .is_empty());
            stop.send(true).unwrap();
            first.await.unwrap().unwrap();
            second.await.unwrap().unwrap();
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn full_scene_snapshot_is_complete_and_only_new_activations_are_blocked() {
    timeout(Duration::from_secs(30), async {
        let service = Arc::new(Server::new("4").unwrap());
        let (stop, end) = watch::channel(false);
        let mut game = Game::new().await;
        let scene = i32::MAX as u32;
        let first_uid = u32::MAX - 4095;
        // Seed the first 4095 riders with real live IPC bindings but no
        // socket tasks. Exercise both boundary activations over the relay.
        let mut room = Room::new("4");
        let (tx, _packets) = mpsc::channel(10 * MAX_MOUNTED);
        for uid in first_uid + 1..=u32::MAX {
            let id = uid.to_string();
            let binding = game.bind(u64::from(uid - 10000), 4).await;
            room.members.insert(
                id.clone(),
                Arc::new(Peer {
                    id: id.clone(),
                    nick: id.clone(),
                    binding: Some(binding),
                    tx: tx.clone(),
                    congested: watch::channel(false).0,
                    bytes: Arc::new(Semaphore::new(QUEUE_BYTES)),
                    process: service.bytes.clone(),
                }),
            );
            room.rides
                .subscriptions
                .insert(uid, Subscription { peer: id, scene });
            room.rides.mounted.entry(scene).or_default().insert(uid);
        }
        service.shard("4").lock().unwrap().insert("4".into(), room);
        let (mut a, first) = peer(
            &service,
            Some(game.bind(u64::from(first_uid - 10000), 4).await),
            "a",
            end.clone(),
        )
        .await;
        let (mut b, second) = peer(&service, Some(game.bind(2, 4).await), "b", end.clone()).await;
        let (mut c, third) = peer(&service, Some(game.bind(3, 4).await), "c", end).await;
        assert_eq!(
            sync(&mut a, scene).await["riders"]
                .as_array()
                .unwrap()
                .len(),
            4095
        );
        toggle(&mut a, scene, first_uid, true, true).await;
        toggle(&mut a, scene, first_uid, true, false).await;
        let reply = sync(&mut b, scene).await;
        assert_eq!(
            reply["riders"],
            json!((first_uid..=u32::MAX).collect::<Vec<_>>())
        );
        let size = frame("OK", &reply).len();
        // The byte stream spans several 16 KiB WebSocket chunks but is one
        // bounded protocol line. The test client reads via a 512-byte duplex.
        assert!(size > 2 * 16 * 1024 && size < 3 * 16 * 1024 && size <= LINE);
        denied(&mut b, "RIDE", ride(scene, "on"), "ride_scene_full").await;
        toggle(&mut b, scene, 10002, false, false).await;
        assert_eq!(sync(&mut c, 1).await["riders"], json!([]));
        toggle(&mut c, 1, 10003, true, true).await;
        toggle(&mut a, scene, first_uid, false, true).await;
        event(&mut b, scene, first_uid, false).await;
        toggle(&mut b, scene, 10002, true, true).await;
        event(&mut a, scene, 10002, true).await;
        let updated = sync(&mut a, scene).await;
        assert_eq!(updated["riders"].as_array().unwrap().len(), 4096);
        assert_eq!(updated["riders"][0], 10002);
        assert_eq!(updated["riders"][1], first_uid + 1);
        stop.send(true).unwrap();
        for task in [first, second, third] {
            task.await.unwrap().unwrap();
        }
    })
    .await
    .unwrap();
}
