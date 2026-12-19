use super::super::tests::{peer, receive, Client};
use super::*;
use crate::bridge::fixture::Game;

async fn request(client: &mut Client, mut body: Value, error: Option<&str>) -> Value {
    body["id"] = json!(17);
    if body.get("channel").is_none() {
        body["channel"] = json!("4");
    }
    client.write_all(&frame("ARCADE", &body)).await.unwrap();
    let response = receive(client, if error.is_none() { "OK" } else { "ERR" }).await;
    assert_eq!(response["id"], 17);
    if let Some(code) = error {
        assert_eq!(response["code"], code);
    }
    response
}

async fn event(client: &mut Client, kind: &str) -> Value {
    let value = receive(client, "ARCADE_EVENT").await;
    assert_eq!(value["type"], kind);
    assert_eq!(value["serverNowMs"], value["arcade"]["serverNowMs"]);
    value
}

async fn play(client: &mut Client, other: &mut Client, action: Value, kind: &str) -> Value {
    let reply = request(client, action, None).await;
    let echo = event(client, kind).await;
    assert_eq!(echo, event(other, kind).await);
    assert_eq!(reply["rooms"], echo["rooms"]);
    if kind != "leave" {
        assert_eq!(reply["arcade"], echo["arcade"]);
    }
    reply
}

#[tokio::test]
async fn channel_and_server_isolation_host_handoff_and_disconnect() {
    timeout(Duration::from_secs(4), async {
        let service = Arc::new(Server::new("4").unwrap());
        let remote = Arc::new(Server::new("4").unwrap());
        let (stop, cancel) = watch::channel(false);
        let mut game = Game::new().await;
        let (mut a, first) = peer(&service, Some(game.bind(1, 4).await), "a", cancel.clone()).await;
        let (mut b, second) = peer(&service, None, "b", cancel.clone()).await;
        let (mut c, third) = peer(&service, Some(game.bind(3, 8).await), "c", cancel.clone()).await;
        let (mut d, fourth) = peer(&remote, None, "a", cancel).await;
        request(
            &mut a,
            json!({"action":"create","headId":-1}),
            Some("bad_arcade_head"),
        )
        .await;
        let created = play(
            &mut a,
            &mut b,
            json!({"action":"create","headId":42}),
            "create",
        )
        .await;
        let id = &created["arcade"]["matchId"];
        assert_eq!(id.as_str().unwrap().len(), 32);
        assert_eq!(created["arcade"]["players"][0]["headId"], 42);
        assert_eq!(created["rooms"][0]["hostName"], "a");
        assert_eq!(created["rooms"][0]["version"], 1);
        assert_eq!(
            created["arcade"]["hostId"],
            created["arcade"]["players"][0]["id"]
        );
        request(
            &mut a,
            json!({"action":"start","matchId":id}),
            Some("arcade_need_players"),
        )
        .await;
        request(
            &mut c,
            json!({"action":"snapshot","matchId":id}),
            Some("not_in_channel"),
        )
        .await;
        request(
            &mut c,
            json!({"action":"join","matchId":id,"channel":"8"}),
            Some("stale_arcade"),
        )
        .await;
        request(
            &mut d,
            json!({"action":"snapshot","matchId":id}),
            Some("stale_arcade"),
        )
        .await;
        let remote_view = request(&mut d, json!({"action":"snapshot"}), None).await;
        assert_eq!(remote_view["rooms"], json!([]));
        let guest = request(&mut b, json!({"action":"snapshot"}), None).await;
        assert_eq!(guest["arcade"]["phase"], "idle");
        assert_eq!(guest["rooms"][0]["matchId"], *id);
        request(&mut b, json!({"action":"join"}), Some("match_id_required")).await;
        let joined = play(
            &mut b,
            &mut a,
            json!({"action":"join","matchId":id}),
            "join",
        )
        .await;
        assert_eq!(joined["arcade"]["version"], 2);
        assert_eq!(joined["arcade"]["players"][1]["headId"], 0);
        let retry = request(&mut b, json!({"action":"join","matchId":id}), None).await;
        assert_eq!(retry["arcade"]["version"], 2);
        assert_eq!(event(&mut b, "join").await["arcade"], retry["arcade"]);
        // The host must receive the next snapshot directly, without a stale join.
        let current = request(&mut a, json!({"action":"snapshot"}), None).await;
        assert_eq!(current["arcade"]["version"], 2);
        request(
            &mut b,
            json!({"action":"start","matchId":id}),
            Some("not_arcade_host"),
        )
        .await;
        let beacon =
            json!({"scene":"home","ownerId":11,"placed":true,"x":1.5,"y":2,"z":-4,"yaw":30});
        let update = json!({"action":"beacon","beacon":beacon,"matchId":id});
        request(&mut b, update.clone(), Some("not_arcade_host")).await;
        let mut invalid = update.clone();
        invalid["beacon"]["yaw"] = json!(361);
        request(&mut a, invalid, Some("bad_arcade_beacon")).await;
        let set = play(&mut a, &mut b, update, "beacon").await;
        assert_eq!(set["rooms"][0]["beacon"], beacon);
        // The same cleanup also runs on WSS scope loss or a moved role.
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        let moved = event(&mut b, "leave").await;
        assert_eq!(moved["rooms"][0]["hostName"], "b");
        assert_eq!(
            moved["arcade"]["hostId"],
            joined["arcade"]["players"][1]["id"]
        );
        assert!(moved["arcade"]["beacon"].is_null());
        receive(&mut b, "EVENT").await;
        let left = request(&mut b, json!({"action":"leave","matchId":id}), None).await;
        assert_eq!(left["arcade"]["exists"], false);
        assert_eq!(left["rooms"], json!([]));
        assert_eq!(event(&mut b, "leave").await["arcade"]["phase"], "idle");
        request(
            &mut b,
            json!({"action":"snapshot","matchId":id}),
            Some("stale_arcade"),
        )
        .await;
        // No events from the other channel or the other relay may precede this reply.
        assert_eq!(
            request(&mut c, json!({"action":"snapshot","channel":"8"}), None).await["rooms"],
            json!([])
        );
        assert_eq!(
            request(&mut d, json!({"action":"snapshot"}), None).await["rooms"],
            json!([])
        );
        stop.send(true).unwrap();
        for task in [second, third, fourth] {
            task.await.unwrap().unwrap();
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn countdown_self_only_fall_timeout_ranking_and_release() {
    timeout(Duration::from_secs(4), async {
        let service = Arc::new(Server::new("4").unwrap());
        let (stop, cancel) = watch::channel(false);
        let (mut a, first) = peer(&service, None, "host", cancel.clone()).await;
        let (mut b, second) = peer(&service, None, "guest", cancel).await;
        let created = play(&mut a, &mut b, json!({"action":"create"}), "create").await;
        let id = &created["arcade"]["matchId"];
        let joined = play(
            &mut b,
            &mut a,
            json!({"action":"join","matchId":id}),
            "join",
        )
        .await;
        let start = play(
            &mut a,
            &mut b,
            json!({"action":"start","matchId":id}),
            "start",
        )
        .await;
        let running = &start["arcade"];
        let at = running["startAtMs"].as_u64().unwrap();
        assert_eq!(at, start["serverNowMs"].as_u64().unwrap() + 3000);
        assert_eq!(running["phase"], "running");
        assert!(running["seed"].as_u64().is_some_and(|n| n > 0));
        assert_eq!(running["boardWidth"], 9);
        assert_eq!(running["blockCount"], 81);
        assert_eq!(running["stepMs"], 500);
        assert_eq!(running["warningMs"], 1000);
        request(
            &mut b,
            json!({"action":"fall","matchId":id,"targetId":"host"}),
            Some("bad_arcade_target"),
        )
        .await;
        request(
            &mut b,
            json!({"action":"fall","matchId":id}),
            Some("arcade_not_started"),
        )
        .await;
        let expire = |now| {
            let mut guard = service.shard("4").lock().unwrap();
            guard.get_mut("4").unwrap().expire_arcade(now);
        };
        expire(at + 45999);
        assert_eq!(
            request(&mut a, json!({"action":"snapshot"}), None).await["arcade"]["phase"],
            "running"
        );
        expire(at + 46000);
        let result = event(&mut a, "finished").await;
        assert_eq!(event(&mut b, "finished").await, result);
        let finished = &result["arcade"];
        assert_eq!(finished["podiumUntilMs"], at + 56000);
        assert_eq!(finished["phase"], "podium");
        assert_eq!(finished["ranking"][0]["id"], joined["arcade"]["hostId"]);
        assert_eq!(finished["ranking"][1]["reason"], "timeout");
        assert_eq!(finished["ranking"][1]["rank"], 2);
        expire(at + 56000);
        let released = event(&mut b, "released").await;
        assert_eq!(event(&mut a, "released").await, released);
        assert_eq!(released["arcade"]["matchId"], *id);
        assert_eq!(released["arcade"]["version"], 5);
        assert_eq!(released["rooms"], json!([]));
        let fresh = play(&mut b, &mut a, json!({"action":"create"}), "create").await;
        assert_ne!(fresh["arcade"]["matchId"], *id);
        let other = play(&mut a, &mut b, json!({"action":"create"}), "create").await;
        assert_eq!(other["rooms"].as_array().unwrap().len(), 2);
        request(
            &mut b,
            json!({"action":"join","matchId":other["arcade"]["matchId"]}),
            Some("already_in_arcade"),
        )
        .await;
        stop.send(true).unwrap();
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn managed_subscription_legacy_channel_change_and_clock_shutdown() {
    timeout(Duration::from_secs(4), async {
        let service = Arc::new(Server::new("4").unwrap());
        let (stop, cancel) = watch::channel(false);
        let mut game = Game::new().await;
        let (mut a, first) = peer(&service, None, "legacy", cancel.clone()).await;
        let (mut b, second) = peer(&service, Some(game.bind(8, 4).await), "managed", cancel).await;
        // No clock for an idle lobby, no unsolicited traffic on managed links.
        let created = request(&mut a, json!({"action":"create"}), None).await;
        let id = &created["arcade"]["matchId"];
        event(&mut a, "create").await;
        let watch = request(&mut b, json!({"action":"snapshot","matchId":id}), None).await;
        assert_eq!(watch["arcade"]["matchId"], *id);
        a.write_all(&frame("JOIN", &json!({"channel":"8"})))
            .await
            .unwrap();
        receive(&mut a, "OK").await;
        request(
            &mut a,
            json!({"action":"create","channel":"8"}),
            Some("already_in_arcade"),
        )
        .await;
        {
            let mut shard = service.shard("4").lock().unwrap();
            let hall = &mut shard.get_mut("4").unwrap().arcade;
            assert!(hall.clock.is_none());
            let managed = hall
                .listeners
                .values_mut()
                .find(|(_, t)| t.is_some())
                .unwrap();
            managed.1 = Some(Instant::now() - IDLE);
        }
        let beacon = json!({"scene":"home","ownerId":1,"placed":false,"x":0,"y":0,"z":0,"yaw":0});
        request(
            &mut a,
            json!({"action":"beacon","matchId":id,"beacon":beacon}),
            None,
        )
        .await;
        event(&mut a, "beacon").await;
        // An expired subscription must not get the beacon before the join ACK.
        play(
            &mut b,
            &mut a,
            json!({"action":"join","matchId":id}),
            "join",
        )
        .await;
        let started = play(
            &mut a,
            &mut b,
            json!({"action":"start","matchId":id}),
            "start",
        )
        .await;
        assert!(started["arcade"]["beacon"].is_null());
        a.write_all(&frame("LEAVE", &json!({"channel":"4"})))
            .await
            .unwrap();
        receive(&mut a, "OK").await;
        let result = event(&mut b, "finished").await;
        assert_eq!(result["arcade"]["ranking"][1]["reason"], "channel_left");
        receive(&mut b, "EVENT").await;
        let away = request(&mut a, json!({"action":"create","channel":"8"}), None).await;
        assert_eq!(away["rooms"].as_array().unwrap().len(), 1);
        assert_eq!(event(&mut a, "create").await["arcade"]["channel"], "8");
        {
            let mut shard = service.shard("4").lock().unwrap();
            let room = shard.get_mut("4").unwrap();
            assert!(room.arcade.clock.is_some());
            room.expire_arcade(result["arcade"]["podiumUntilMs"].as_u64().unwrap());
        }
        event(&mut b, "released").await;
        while service.shard("4").lock().unwrap()["4"]
            .arcade
            .clock
            .is_some()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Snapshot polling and the timer do not produce extra notifications.
        for client in [&mut a, &mut b] {
            client.write_all(b"PING\n").await.unwrap();
            receive(client, "PONG").await;
        }
        stop.send(true).unwrap();
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}
