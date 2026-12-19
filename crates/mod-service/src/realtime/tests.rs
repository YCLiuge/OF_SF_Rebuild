use super::*;
use crate::bridge::fixture::Game;
use tokio::io::{duplex, DuplexStream};

pub(super) type Client = BufReader<DuplexStream>;

pub(super) async fn receive(client: &mut Client, command: &str) -> Value {
    let mut line = String::new();
    client.read_line(&mut line).await.unwrap();
    assert!(line.ends_with('\n'));
    let (kind, value) = parse(line.as_bytes()).unwrap().unwrap();
    assert_eq!(kind, command);
    value
}

pub(super) async fn peer(
    service: &Arc<Server>,
    binding: Option<RelayBinding>,
    name: &str,
    stop: watch::Receiver<bool>,
) -> (Client, tokio::task::JoinHandle<Result<()>>) {
    let (local, mut client) = duplex(512);
    let service = service.clone();
    let task = tokio::spawn(async move { service.stream(local, binding, stop).await });
    client
        .write_all(&frame("HELLO", &json!({"nick":name})))
        .await
        .unwrap();
    let mut client = BufReader::new(client);
    receive(&mut client, "WELCOME").await;
    receive(&mut client, "OK").await;
    (client, task)
}

#[tokio::test]
async fn home_updates_require_membership_opt_in_and_never_reach_plain_chat() {
    async fn msg(client: &mut Client, text: &str, reply: &str) -> Value {
        let body = json!({"channel":"4","text":text});
        client.write_all(&frame("MSG", &body)).await.unwrap();
        receive(client, reply).await
    }
    async fn fence(client: &mut Client) {
        client.write_all(&frame("PING", &json!({"id":91}))).await.unwrap();
        assert_eq!(receive(client, "PONG").await["id"], 91);
    }
    timeout(Duration::from_secs(10), async {
        let service = Arc::new(Server::new("4").unwrap());
        let (stop, cancelled) = watch::channel(false);
        let (mut owner, first) = peer(&service, None, "Owner", cancelled.clone()).await;
        let (mut viewer, second) = peer(&service, None, "Viewer", cancelled.clone()).await;
        let (mut chat, third) = peer(&service, None, "Chat", cancelled).await;
        assert_eq!(msg(&mut owner, "LH2:{}", "ERR").await["code"], "home_not_subscribed");
        for _ in 0..2 {
            assert_eq!(msg(&mut owner, "LHP1:on", "OK").await["delivered"], 0);
        }
        assert_eq!(msg(&mut owner, "LH2:{}", "OK").await["delivered"], 0);
        assert_eq!(msg(&mut viewer, "LHP1:on", "OK").await["delivered"], 0);
        for payload in ["LH1:legacy", "LH2:{}", "LHM1:frame", "LHMH1:1:2"] {
            assert_eq!(msg(&mut owner, payload, "OK").await["delivered"], 1);
            let received = receive(&mut viewer, "MSG").await;
            assert_eq!(received["from"], "Owner");
            assert_eq!(received["text"], payload);
        }
        fence(&mut chat).await;
        // Only exact subscription tokens are consumed.
        assert_eq!(msg(&mut owner, "LHP1:on?", "OK").await["delivered"], 2);
        for peer in [&mut viewer, &mut chat] {
            assert_eq!(receive(peer, "MSG").await["text"], "LHP1:on?");
        }
        assert_eq!(msg(&mut viewer, "LHP1:off", "OK").await["delivered"], 0);
        assert_eq!(msg(&mut viewer, "LH1:{}", "ERR").await["code"], "home_not_subscribed");
        assert_eq!(msg(&mut owner, "LHMH1:2:3", "OK").await["delivered"], 0);
        fence(&mut viewer).await;
        msg(&mut viewer, "LHP1:on", "OK").await;
        for action in ["LEAVE", "JOIN"] {
            viewer.write_all(&frame(action, &json!({"channel":"4"}))).await.unwrap();
            receive(&mut viewer, "OK").await;
            for peer in [&mut owner, &mut chat] {
                receive(peer, "EVENT").await;
            }
        }
        assert_eq!(msg(&mut owner, "LH2:{}", "OK").await["delivered"], 0);
        fence(&mut viewer).await;
        fence(&mut chat).await;
        stop.send(true).unwrap();
        for task in [first, second, third] {
            task.await.unwrap().unwrap();
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn channel_emoji_uses_scene_identity_only_for_bound_clients() {
    timeout(Duration::from_secs(4), async {
        let service = Arc::new(Server::new("4").unwrap());
        let (stop, cancelled) = watch::channel(false);
        let mut game = Game::new().await;
        let (mut a, first) = peer(
            &service,
            Some(game.bind(7, 4).await),
            "Actor",
            cancelled.clone(),
        )
        .await;
        let (mut b, second) = peer(&service, None, "Guest", cancelled).await;
        let mut payload =
            json!({"channel":"4", "action":"send", "hash":"a".repeat(64), "name":"微笑"});
        a.write_all(&frame("EMOJI", &payload)).await.unwrap();
        let (id, hash) = game.speech(7, 4).await;
        assert_eq!(hash, [0xaa; 32]);
        game.allow_speech(id).await;
        let sent = receive(&mut a, "EMOJIMSG").await;
        assert_eq!(sent["fromUid"], 10007);
        assert_eq!(sent, receive(&mut b, "EMOJIMSG").await);
        receive(&mut a, "OK").await;
        b.write_all(&frame("EMOJI", &payload)).await.unwrap();
        assert!(receive(&mut b, "EMOJIMSG").await.get("fromUid").is_none());
        assert!(receive(&mut a, "EMOJIMSG").await.get("fromUid").is_none());
        receive(&mut b, "OK").await;
        payload["fromUid"] = 10007.into();
        b.write_all(&frame("EMOJI", &payload)).await.unwrap();
        assert_eq!(receive(&mut b, "ERR").await["code"], "bad_emoji");
        stop.send(true).unwrap();
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn bound_speech_requires_fresh_approval_without_holding_the_room() {
    timeout(Duration::from_secs(4), async {
        let service = Arc::new(Server::new("4").unwrap());
        let (stop, cancelled) = watch::channel(false);
        let mut game = Game::new().await;
        let (mut a, first) = peer(
            &service,
            Some(game.bind(7, 4).await),
            "A",
            cancelled.clone(),
        )
        .await;
        let (mut b, second) = peer(&service, None, "B", cancelled).await;
        let msg = |text: &str| frame("MSG", &json!({"channel":"4", "text": text}));
        let emoji = frame(
            "EMOJI",
            &json!({
                "channel":"4", "action":"send", "hash":"a".repeat(64), "name":"笑"
            }),
        );
        a.write_all(&emoji).await.unwrap();
        let (id, hash) = game.speech(7, 4).await;
        // A second member can broadcast during the pending authorization.
        b.write_all(&msg("legacy")).await.unwrap();
        receive(&mut b, "OK").await;
        assert_eq!(receive(&mut a, "MSG").await["text"], "legacy");
        game.authorize(id, false).await;
        assert_eq!(receive(&mut a, "ERR").await["code"], "chat_rejected");

        let fallback = format!("[mod-emoji:v2:n:]{}", "a".repeat(64));
        a.write_all(&msg(&fallback)).await.unwrap();
        let (id, legacy) = game.speech(7, 4).await;
        assert_eq!(legacy, hash);
        game.authorize(id, true).await; // Wrong kind of success cannot authorize a public message.
        assert_eq!(receive(&mut a, "ERR").await["code"], "chat_rejected");
        a.write_all(&msg("hello")).await.unwrap();
        let (id, _) = game.speech(7, 4).await;
        game.authorize(id, false).await;
        assert_eq!(receive(&mut a, "ERR").await["code"], "chat_rejected");
        // No IPC replies are supplied for gameplay. B's next read fences
        // all denied content, including EMOJIMSG and its legacy equivalent.
        for text in ["LHP1:on", "LHM1:chunk", "LHP1:off", "boat stop"] {
            a.write_all(&msg(text)).await.unwrap();
            receive(&mut a, "OK").await;
        }
        assert_eq!(receive(&mut b, "MSG").await["text"], "boat stop");
        a.write_all(&msg("late")).await.unwrap();
        let (id, _) = game.speech(7, 4).await;
        game.change_scope(7, 4).await;
        game.allow_speech(id).await;
        assert_eq!(receive(&mut a, "ERR").await["code"], "chat_rejected");
        b.write_all(b"PING\n").await.unwrap();
        receive(&mut b, "PONG").await;
        stop.send(true).unwrap();
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn shared_room_scoped_list_private_delivery_and_cleanup() {
    timeout(Duration::from_secs(3), async {
        let service = Arc::new(Server::new("4").unwrap());
        let (stop, cancelled) = watch::channel(false);
        let mut game = Game::new().await;
        let (mut a, first) = peer(
            &service,
            Some(game.bind(1, 4).await),
            "alpha",
            cancelled.clone(),
        )
        .await;
        let (mut b, second) = peer(&service, None, "beta", cancelled.clone()).await;
        let (mut c, third) = peer(
            &service,
            Some(game.bind(2, 8).await),
            "gamma",
            cancelled.clone(),
        )
        .await;
        a.write_all(b"LIST\nMSG {\"channel\":\"4\",\"text\":\"hello\"}\n")
            .await
            .unwrap();
        let list = receive(&mut a, "OK").await;
        assert_eq!(list["online"], 2);
        assert_eq!(list["channels"].as_array().unwrap().len(), 1);
        assert!(!list.to_string().contains("gamma"));
        let (id, _) = game.speech(1, 4).await;
        game.allow_speech(id).await;
        assert_eq!(receive(&mut a, "OK").await["delivered"], 1);
        assert_eq!(receive(&mut b, "MSG").await["from"], "alpha");
        let direct = |to| frame("EMOJIPRIVATE", &json!({"to":to, "hash":"f".repeat(64)}));
        c.write_all(&direct("beta")).await.unwrap();
        assert_eq!(receive(&mut c, "ERR").await["code"], "target_offline");
        b.write_all(&direct("gamma")).await.unwrap();
        assert_eq!(receive(&mut b, "ERR").await["code"], "target_offline");
        a.write_all(&direct("beta")).await.unwrap();
        assert_eq!(receive(&mut a, "ERR").await["code"], "target_offline");
        b.write_all(&direct("alpha")).await.unwrap();
        assert_eq!(receive(&mut b, "ERR").await["code"], "target_offline");
        let (mut d, fourth) = peer(&service, None, "delta", cancelled).await;
        b.write_all(&direct("delta")).await.unwrap();
        assert_eq!(receive(&mut d, "EMOJIPRIVATEMSG").await["from"], "beta");
        receive(&mut b, "OK").await;
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        assert!(!service.nicks.lock().unwrap().contains_key("ALPHA"));
        stop.send(true).unwrap();
        second.await.unwrap().unwrap();
        third.await.unwrap().unwrap();
        fourth.await.unwrap().unwrap();
        assert!(service.nicks.lock().unwrap().is_empty());
        assert!(service
            .rooms
            .iter()
            .all(|shard| shard.lock().unwrap().is_empty()));
        assert_eq!(service.bytes.available_permits(), PROCESS_BYTES);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn stalled_writer_is_reclaimed_with_its_budget() {
    let service = Arc::new(Server::new("general").unwrap());
    let (_stop, cancelled) = watch::channel(false);
    let (mut peer, task) = peer(&service, None, "slow", cancelled).await;
    // Stop reading. Oversized cumulative output fills the bounded writer and peer queue.
    let _ = peer.write_all(b"PING\n".repeat(230).as_slice()).await;
    timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(service.nicks.lock().unwrap().is_empty());
    assert_eq!(service.bytes.available_permits(), PROCESS_BYTES);
}

fn private(to: &str) -> Line {
    frame(
        "EMOJIPRIVATE",
        &json!({"id": 7, "to": to, "hash": "a".repeat(64)}),
    )
}

#[tokio::test]
async fn every_bound_private_emoji_requires_a_fresh_decision_even_in_one_room() {
    timeout(Duration::from_secs(3), async {
        for channel in [4, 8] {
            let service = Arc::new(Server::new("").unwrap());
            let (stop, cancelled) = watch::channel(false);
            let mut game = Game::new().await;
            let (mut a, first) = peer(
                &service,
                Some(game.bind(11, 4).await),
                "Alpha",
                cancelled.clone(),
            )
            .await;
            let (mut b, second) = peer(
                &service,
                Some(game.bind(22, channel).await),
                "Beta",
                cancelled,
            )
            .await;
            a.write_all(&private("missing")).await.unwrap();
            let offline = receive(&mut a, "ERR").await;
            assert_eq!(offline["code"], "target_offline");
            a.write_all(&private("Alpha")).await.unwrap();
            let check = game.check((11, "Alpha"), (11, "Alpha")).await;
            game.authorize(check, false).await;
            assert_eq!(receive(&mut a, "ERR").await, offline);
            a.write_all(&private("BETA")).await.unwrap();
            let check = game.check((11, "Alpha"), (22, "Beta")).await;
            // While the authority waits, no global nickname or room guard is held.
            b.write_all(b"LIST\n").await.unwrap();
            let list = receive(&mut b, "OK").await;
            assert_eq!(list["channels"].as_array().unwrap().len(), 1);
            assert_eq!(list["online"], if channel == 4 { 2 } else { 1 });
            game.authorize(check, false).await;
            assert_eq!(receive(&mut a, "ERR").await, offline);
            a.write_all(&private("Beta")).await.unwrap();
            let check = game.check((11, "Alpha"), (22, "Beta")).await;
            game.authorize(check, true).await;
            assert_eq!(
                receive(&mut b, "EMOJIPRIVATEMSG").await,
                json!({"from":"Alpha", "to":"Beta", "hash":"a".repeat(64)})
            );
            assert_eq!(receive(&mut a, "OK").await["id"], 7);
            b.write_all(&private("Alpha")).await.unwrap();
            let check = game.check((22, "Beta"), (11, "Alpha")).await;
            game.authorize(check, true).await;
            assert_eq!(receive(&mut a, "EMOJIPRIVATEMSG").await["from"], "Beta");
            receive(&mut b, "OK").await;
            if channel != 4 {
                a.write_all(b"BOARD {\"channel\":\"8\",\"text\":\"outside\"}\n")
                    .await
                    .unwrap();
                assert_eq!(receive(&mut a, "ERR").await["code"], "not_in_channel");
            }
            // A previous allowance is never cached (unfriend, block or rename).
            a.write_all(&private("Beta")).await.unwrap();
            let check = game.check((11, "Alpha"), (22, "Beta")).await;
            game.authorize(check, false).await;
            assert_eq!(receive(&mut a, "ERR").await, offline);
            // Older game builds only checked relationships and blocks.
            a.write_all(&private("Beta")).await.unwrap();
            let check = game.check((11, "Alpha"), (22, "Beta")).await;
            game.legacy_approval(check).await;
            assert_eq!(receive(&mut a, "ERR").await, offline);
            b.write_all(b"PING\n").await.unwrap();
            receive(&mut b, "PONG").await;
            stop.send(true).unwrap();
            first.await.unwrap().unwrap();
            second.await.unwrap().unwrap();
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_late_approval_cannot_reach_a_reconnected_namesake() {
    timeout(Duration::from_secs(3), async {
        let service = Arc::new(Server::new("").unwrap());
        let (stop, cancelled) = watch::channel(false);
        let mut game = Game::new().await;
        let (mut a, first) = peer(
            &service,
            Some(game.bind(1, 4).await),
            "a",
            cancelled.clone(),
        )
        .await;
        let (_old, old) = peer(
            &service,
            Some(game.bind(2, 8).await),
            "b",
            cancelled.clone(),
        )
        .await;
        a.write_all(&private("b")).await.unwrap();
        let check = game.check((1, "a"), (2, "b")).await;
        old.abort();
        assert!(old.await.unwrap_err().is_cancelled());
        let (mut b, second) = peer(&service, Some(game.bind(3, 8).await), "b", cancelled).await;
        game.authorize(check, true).await;
        assert_eq!(receive(&mut a, "ERR").await["code"], "target_offline");
        b.write_all(b"PING\n").await.unwrap();
        receive(&mut b, "PONG").await;
        a.write_all(&private("b")).await.unwrap();
        let check = game.check((1, "a"), (3, "b")).await;
        game.authorize(check, true).await;
        assert_eq!(receive(&mut b, "EMOJIPRIVATEMSG").await["from"], "a");
        receive(&mut a, "OK").await;
        stop.send(true).unwrap();
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn denied_lookups_still_consume_private_budget() {
    timeout(Duration::from_secs(3), async {
        let service = Arc::new(Server::new("").unwrap());
        let (stop, cancelled) = watch::channel(false);
        let mut game = Game::new().await;
        let (mut client, task) = peer(&service, Some(game.bind(1, 4).await), "a", cancelled).await;
        for _ in 0..240 {
            client.write_all(&private("missing")).await.unwrap();
            assert_eq!(receive(&mut client, "ERR").await["code"], "target_offline");
        }
        client.write_all(&private("missing")).await.unwrap();
        assert_eq!(receive(&mut client, "ERR").await["code"], "rate_limited");
        stop.send(true).unwrap();
        task.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn authorization_fails_closed_on_revoke_move_and_ipc_loss() {
    timeout(Duration::from_secs(3), async {
        for case in ["sender", "target", "scope", "pipe"] {
            let service = Arc::new(Server::new("").unwrap());
            let (stop, cancelled) = watch::channel(false);
            let mut game = Game::new().await;
            let (mut a, first) = peer(
                &service,
                Some(game.bind(1, 4).await),
                "a",
                cancelled.clone(),
            )
            .await;
            let (mut b, second) = peer(&service, Some(game.bind(2, 8).await), "b", cancelled).await;
            a.write_all(&private("b")).await.unwrap();
            let check = game.check((1, "a"), (2, "b")).await;
            if case == "pipe" {
                drop(game);
            } else {
                match case {
                    "sender" => game.revoke(1).await,
                    "target" => game.revoke(2).await,
                    _ => game.change_scope(2, 8).await, // same channel, new generation
                }
                game.authorize(check, true).await;
            }
            assert_eq!(receive(&mut a, "ERR").await["code"], "target_offline");
            b.write_all(b"PING\n").await.unwrap();
            receive(&mut b, "PONG").await;
            stop.send(true).unwrap();
            first.await.unwrap().unwrap();
            second.await.unwrap().unwrap();
        }
    })
    .await
    .unwrap();
}
