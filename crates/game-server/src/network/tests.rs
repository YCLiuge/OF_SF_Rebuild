use super::*;
use std::collections::HashSet;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct TestAuthority {
    available: Mutex<HashSet<String>>,
    released: Mutex<Vec<i64>>,
    departed: Mutex<Vec<u64>>,
}

fn player() -> Player {
    Player {
        uid: 1000001,
        epoch: 1,
        explorer: false,
        slot: "private-role".into(),
        name: "Native".into(),
        registered_at: 123,
        timezone: 0,
        scene: 9999,
        channel: 1,
    }
}

#[test]
fn partner_pair_refunds_both_budgets_and_slots_on_second_frame_refusal() {
    let pair = [(1208, Bytes::from_static(b"A")), (1206, Bytes::from_static(b"B"))];
    let weight = pair[0].1.len() + 32;
    for (local, total) in [
        (PEER_BYTES * 3 / 4 + weight - 1, OUTPUT_BYTES),
        (PEER_BYTES, OUTPUT_BYTES / 2 + weight - 1),
    ] {
        let (mut peer, mut out) = Peer::new(player(), 1, Arc::new(OutputBudget::new(total)));
        peer.bytes = ByteBudget::new(local);
        for _ in 0..3 {
            assert!(!peer.partner_frames(&pair));
            assert_eq!(peer.bytes.available_permits(), local);
            assert_eq!(peer.total.available_permits(), total);
            assert_eq!(peer.queue.capacity(), PEER_FRAMES);
            assert_eq!(peer.control.available_permits(), CONTROL_BYTES);
            assert!(out.try_recv().is_err());
            assert!(!peer.is_disconnected());
        }
        assert!(peer.partner_frame(1208, pair[0].1.clone()));
        assert_eq!(out.try_recv().unwrap().packet.msg_id, 1208);
    }
}

#[test]
fn partner_pair_accepts_exact_watermarks_and_keeps_native_control_available() {
    let pair = [(1208, Bytes::from_static(b"A")), (1206, Bytes::from_static(b"B"))];
    let weight = pair[0].1.len() + 32;
    let total = OUTPUT_BYTES / 2 + weight;
    let local = PEER_BYTES * 3 / 4 + weight;
    let (mut peer, mut out) = Peer::new(player(), 1, Arc::new(OutputBudget::new(total)));
    peer.bytes = ByteBudget::new(local);
    assert!(!peer.partner_frames(&[(1208, Bytes::new()), (1206, vec![0; 65537].into())]));
    assert!(!peer.partner_frames(&[(1208, Bytes::new()), (1010, Bytes::new())]));
    assert!(!peer.partner_frames(&[(1206, Bytes::new()), (1208, Bytes::new())]));
    assert_eq!(peer.queue.capacity(), PEER_FRAMES);
    assert!(peer.partner_frames(&pair));
    assert_eq!(peer.bytes.available_permits(), local - 2 * weight);
    assert_eq!(peer.total.available_permits(), total - 2 * weight);
    assert!(!peer.partner_frame(1936, Bytes::new()));
    peer.send(1008, 7, Bytes::new()).unwrap();
    for id in [1208, 1206, 1008] {
        assert_eq!(out.try_recv().unwrap().packet.msg_id, id);
    }
    assert_eq!(peer.bytes.available_permits(), local);
    assert_eq!(peer.total.available_permits(), total);
    assert_eq!(peer.queue.capacity(), PEER_FRAMES);
    peer.disconnect();
    assert!(!peer.partner_frames(&pair));
    assert!(out.try_recv().is_err());
}

impl GameRuntime for TestAuthority {
    async fn consume_ticket(&self, token: &str, slot: Option<&str>) -> io::Result<Option<Player>> {
        Ok((slot.is_none_or(|s| s == "private-role")
            && self.available.lock().unwrap().remove(token))
        .then(|| Player {
            epoch: match token {
                "broken" => 2,
                "resume" => 3,
                _ => 1,
            },
            ..player()
        }))
    }
    async fn activate(&self, player: &Player) -> io::Result<bool> {
        if player.epoch == 2 {
            return Err(io::Error::other("fixture rejected promotion"));
        }
        Ok(true)
    }
    async fn release_reservation(&self, p: &Player) {
        self.released.lock().unwrap().push(p.epoch);
    }
    async fn dispatch(&self, peer: &Peer, packet: Packet) -> io::Result<()> {
        if packet.msg_id == 9099 {
            assert_eq!(peer.client_version.as_ref(), "mod");
            assert_eq!(peer.resource_version.as_ref(), "community");
        }
        peer.send(packet.msg_id + 1, packet.packet_id, packet.body)
    }
    async fn disconnected(&self, peer: &Peer) {
        self.departed.lock().unwrap().push(peer.generation);
    }
}

async fn send(socket: &mut (impl AsyncWrite + Unpin), kind: u32, id: u32, body: Bytes) {
    let packet = Packet {
        msg_id: kind,
        packet_id: id,
        body,
    };
    let mut raw = wire::header(&packet, 0);
    raw.extend_from_slice(&packet.body);
    socket.write_all(&raw).await.unwrap();
}

#[derive(Clone, Copy, PartialEq, Message)]
struct Received {
    #[prost(uint32, tag = "1")]
    packet_id: u32,
    #[prost(uint32, tag = "2")]
    msg_id: u32,
    #[prost(uint32, tag = "4")]
    length: u32,
    #[prost(uint32, tag = "6")]
    seq: u32,
}

async fn receive(socket: &mut (impl AsyncRead + Unpin)) -> (Received, Vec<u8>) {
    let mut header = vec![0u8; socket.read_u16().await.unwrap() as usize];
    socket.read_exact(&mut header).await.unwrap();
    let h = Received::decode(header.as_slice()).unwrap();
    let mut body = vec![0u8; h.length as usize];
    socket.read_exact(&mut body).await.unwrap();
    (h, body)
}

async fn verify(socket: &mut TcpStream, token: &str) -> Vec<u8> {
    let mut data = VerifyLoginTokenReq {
        login_token: token.to_string(),
        ..Default::default()
    }
    .encode_to_vec();
    // Unknown MOD protobuf field 100 with a 1024-byte payload.
    data.extend_from_slice(&[0xa2, 0x06, 0x80, 0x08]);
    data.resize(data.len() + 1024, 0x42);
    send(socket, 1001, 71, data.into()).await;
    let (h, body) = receive(socket).await;
    assert_eq!((h.msg_id, h.packet_id, h.seq), (1002, 71, 0));
    body
}

#[tokio::test]
async fn graceful_close_finishes_a_partially_written_batch() {
    timeout(Duration::from_secs(3), async {
        let (peer, outgoing) = Peer::new(player(), 1, Arc::new(OutputBudget::new(OUTPUT_BYTES)));
        let (socket, mut remote) = tokio::io::duplex(16);
        let task = tokio::spawn(writer(
            socket,
            outgoing,
            peer.closed.subscribe(),
            WRITE_TIMEOUT,
        ));
        let payload = Bytes::from(vec![0x43; 8192]);
        peer.send(1212, 17, payload.clone()).unwrap();
        // Reading the header proves the writer owns a batch larger than the pipe.
        let size = remote.read_u16().await.unwrap();
        let mut header = vec![0; usize::from(size)];
        remote.read_exact(&mut header).await.unwrap();
        let packet = Received::decode(header.as_slice()).unwrap();
        assert_eq!(
            (packet.msg_id, packet.packet_id, packet.length),
            (1212, 17, 8192)
        );
        peer.disconnect();
        let mut body = vec![];
        remote.read_to_end(&mut body).await.unwrap();
        assert_eq!(body.as_slice(), payload.as_ref());
        task.await.unwrap().unwrap();
        assert_eq!(peer.bytes.available_permits(), PEER_BYTES);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn stalled_partial_frame_ends_the_stream_and_releases_budget() {
    let (peer, queue) = Peer::new(player(), 1, Arc::new(OutputBudget::new(OUTPUT_BYTES)));
    let (socket, mut remote) = tokio::io::duplex(40);
    peer.send(1212, 17, Bytes::from(vec![0x43; 8192])).unwrap();
    peer.send(1214, 18, Bytes::from_static(b"second frame"))
        .unwrap();
    let task = tokio::spawn(writer(
        socket,
        queue,
        peer.closed.subscribe(),
        Duration::from_millis(50),
    ));
    let error = timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    let mut prefix = vec![];
    remote.read_to_end(&mut prefix).await.unwrap();
    assert_eq!(prefix.len(), 40);
    let header = usize::from(u16::from_be_bytes([prefix[0], prefix[1]])) + 2;
    assert_eq!(Received::decode(&prefix[2..header]).unwrap().packet_id, 17);
    assert!(prefix[header..].iter().all(|&b| b == 0x43));
    assert_eq!(peer.bytes.available_permits(), PEER_BYTES);
}

#[tokio::test]
async fn read_eof_releases_the_session_while_the_last_write_is_blocked() {
    let server = Arc::new(Server::new());
    let rt = Arc::new(TestAuthority {
        available: Mutex::new(["one".into()].into()),
        released: Default::default(),
        departed: Mutex::default(),
    });
    let (_stop, shutdown) = watch::channel(false);
    let (mut client, input) = tokio::io::duplex(16);
    let (output, mut stalled) = tokio::io::duplex(1);
    let old = tokio::spawn(connection(
        input,
        output,
        Some((1, "one".into())),
        None,
        server.clone(),
        rt.clone(),
        shutdown,
    ));
    // The transport has started (but cannot finish) the verification reply.
    let first = stalled.read_u8().await.unwrap();
    client.shutdown().await.unwrap();
    timeout(Duration::from_millis(500), async {
        while rt.departed.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("stalled output held the resume ticket after EOF");
    assert!(!old.is_finished());
    assert!(server.active.lock().unwrap().by_uid[&player().uid]
        .active
        .is_none());
    let mut frame = vec![first];
    stalled.read_to_end(&mut frame).await.unwrap();
    old.await.unwrap().unwrap_err(); // EOF at the next frame header
    assert_eq!(rt.departed.lock().unwrap().as_slice(), &[1]);
    assert!(frame.len() > 2);
}

#[tokio::test]
async fn native_login_prelogin_archive_sequences_takeover_and_shutdown() {
    timeout(Duration::from_secs(10), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let rt = Arc::new(TestAuthority {
            available: Mutex::new(["one".into(), "resume".into()].into()),
            released: Default::default(),
            departed: Mutex::new(Vec::new()),
        });
        let (stop, shutdown) = watch::channel(false);
        let server = tokio::spawn(serve(listener, rt.clone(), 8, shutdown));
        let mut socket = TcpStream::connect(addr).await.unwrap();
        assert_eq!(
            verify(&mut socket, "one").await,
            auth::verified(Some(&player()))
        );
        send(&mut socket, 1213, 72, Bytes::from_static(b"archive")).await;
        let (h, data) = receive(&mut socket).await;
        assert_eq!((h.msg_id, h.packet_id, h.seq), (1214, 72, 1));
        assert_eq!(data, b"archive");
        send(
            &mut socket,
            1003,
            73,
            PlayerLoginReq {
                client_version: "mod".into(),
                resource_version: "community".into(),
                ..Default::default()
            }
            .encode_to_vec()
            .into(),
        )
        .await;
        let (h, _) = receive(&mut socket).await;
        assert_eq!((h.msg_id, h.packet_id, h.seq), (1004, 73, 0));
        for (kind, seq) in [(1007, 0), (9099, 2), (9199, 3)] {
            send(&mut socket, kind, 74, Bytes::from_static(b"unchanged")).await;
            let (h, data) = receive(&mut socket).await;
            assert_eq!((h.msg_id, h.packet_id, h.seq), (kind + 1, 74, seq));
            assert_eq!(data, b"unchanged");
        }
        let mut duplicate = TcpStream::connect(addr).await.unwrap();
        assert_eq!(verify(&mut duplicate, "one").await, auth::verified(None));
        let mut renewed = TcpStream::connect(addr).await.unwrap();
        assert_eq!(
            verify(&mut renewed, "resume").await,
            auth::verified(Some(&player()))
        );
        assert_eq!(socket.read(&mut [0]).await.unwrap(), 0);
        assert_eq!(rt.departed.lock().unwrap().len(), 1);
        stop.send(true).unwrap();
        server.await.unwrap().unwrap();
        assert_eq!(rt.departed.lock().unwrap().len(), 2);
        assert!(rt.released.lock().unwrap().is_empty());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn promotion_error_preserves_active_socket_and_its_next_game_commands() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let rt = Arc::new(TestAuthority {
        available: Mutex::new(["one".into(), "broken".into(), "resume".into()].into()),
        released: Default::default(),
        departed: Default::default(),
    });
    let (stop, shutdown) = watch::channel(false);
    let server = tokio::spawn(serve(listener, rt.clone(), 8, shutdown));
    let mut old = TcpStream::connect(addr).await.unwrap();
    assert_eq!(
        verify(&mut old, "one").await,
        auth::verified(Some(&player()))
    );
    send(&mut old, 1003, 2, Bytes::new()).await;
    assert_eq!(receive(&mut old).await.0.msg_id, 1004);
    let mut attempted = TcpStream::connect(addr).await.unwrap();
    assert_eq!(verify(&mut attempted, "broken").await, auth::verified(None));
    // EOF confirms both the rejection and ticket release have completed.
    // World departure would also release the live owner's UID-scoped furniture.
    assert_eq!(attempted.read(&mut [0]).await.unwrap(), 0);
    assert_eq!(*rt.released.lock().unwrap(), [2]);
    assert!(rt.departed.lock().unwrap().is_empty());
    for (kind, id) in [(1007, 4), (1211, 5)] {
        send(&mut old, kind, id, Bytes::from_static(b"still connected")).await;
        let (h, body) = receive(&mut old).await;
        assert_eq!((h.msg_id, h.packet_id), (kind + 1, id));
        assert_eq!(body, b"still connected");
    }
    let mut replacement = TcpStream::connect(addr).await.unwrap();
    assert_eq!(
        verify(&mut replacement, "resume").await,
        auth::verified(Some(&player()))
    );
    assert_eq!(old.read(&mut [0]).await.unwrap(), 0);
    stop.send(true).unwrap();
    server.await.unwrap().unwrap();
    assert_eq!(*rt.released.lock().unwrap(), [2]);
    assert_eq!(*rt.departed.lock().unwrap(), [1, 3]);
}

#[test]
fn loading_hint_accepts_missing_and_variant_android_labels_only() {
    for value in ["", "  ", "ANDROID", "Android OS 13", "Unity/Android"] {
        assert!(recover_initial_roster(value));
    }
    for value in ["Windows", "win32", "Linux", "iOS"] {
        assert!(!recover_initial_roster(value));
    }
}

#[test]
fn invalid_publication_leaves_recipient_available_for_control_frames() {
    let (peer, mut out) = Peer::for_test(player(), 1);
    Broadcast::from_wire_ids(0, Bytes::new()).offer(&peer);
    assert!(out.try_recv().is_err());
    peer.send(1008, 43, Bytes::new()).unwrap();
    assert_eq!(out.try_recv().unwrap().packet_id, 43);
}

#[test]
fn slow_recipient_is_disconnected_without_blocking_another_peer() {
    let (slow, mut out) = Peer::for_test(player(), 1);
    for id in 0..PEER_FRAMES {
        slow.send(9111, id as u32, Bytes::new()).unwrap();
    }
    assert!(slow.send(9111, 0, Bytes::new()).is_err());
    assert!(*slow.closed.borrow());
    assert_eq!(out.try_recv().unwrap().packet_id, 0);
    let (healthy, mut out) = Peer::for_test(player(), 2);
    healthy.send(9113, 99, Bytes::new()).unwrap();
    assert_eq!(out.try_recv().unwrap().packet_id, 99);
}

#[tokio::test]
async fn full_write_batch_survives_partial_vectored_writes_and_sequence_wrap() {
    let (p, mut outgoing) = Peer::new(player(), 1, Arc::new(OutputBudget::new(131072)));
    let mut want = Vec::new();
    let mut next = u32::MAX - 1;
    for i in 0..WRITE_BATCH as u32 {
        let id = if i % 6 == 0 { 1008 } else { 1206 };
        let data = if i % 4 == 0 { vec![] } else { vec![i as u8; 300] };
        let packet = Packet { packet_id: i, msg_id: id, body: data.into() };
        want.extend(wire::header(&packet, next_sequence(id, &mut next)));
        want.extend_from_slice(&packet.body);
        p.send(id, i, packet.body).unwrap();
    }
    let mut batch = Vec::new();
    assert_eq!(outgoing.recv_many(&mut batch, WRITE_BATCH).await, WRITE_BATCH);
    let (mut read, mut write) = tokio::io::duplex(41);
    let mut actual = vec![0; want.len()];
    let mut seq = u32::MAX - 1;
    let mut headers = Vec::new();
    let (_, ()) = tokio::try_join!(
        read.read_exact(&mut actual),
        write_batch(&mut write, &batch, &mut seq, &mut headers)
    ).unwrap();
    assert_eq!(seq, next);
    assert_eq!(actual, want);
    assert!(headers.len() <= WRITE_BATCH * 26);
}

#[tokio::test]
async fn graceful_logout_flushes_previous_frames_then_1010_and_ignores_new_notices() {
    let (p, outgoing) = Peer::new(player(), 1, Arc::new(OutputBudget::new(1024)));
    p.send(1212, 30, Bytes::from_static(b"first")).unwrap();
    p.send(1010, 31, Bytes::from_static(b"logout")).unwrap();
    p.send(1208, 0, Bytes::from_static(b"broadcast from another actor"))
        .unwrap();
    let (mut read, write) = tokio::io::duplex(2048);
    writer(write, outgoing, p.closed.subscribe(), WRITE_TIMEOUT)
        .await
        .unwrap();
    let mut actual = Vec::new();
    read.read_to_end(&mut actual).await.unwrap();
    let mut expected = Vec::new();
    for (msg_id, packet_id, seq, body) in
        [(1212, 30, 1, &b"first"[..]), (1010, 31, 2, &b"logout"[..])]
    {
        let frame = Packet {
            msg_id,
            packet_id,
            body: Bytes::copy_from_slice(body),
        };
        expected.extend(wire::header(&frame, seq));
        expected.extend(body);
    }
    assert_eq!(expected, actual);
}

#[tokio::test]
async fn stalled_world_budget_preserves_small_control_replies_in_wire_order() {
    let total = Arc::new(OutputBudget::new(1024));
    let (slow, mut slow_rx) = Peer::new(player(), 1, total.clone());
    let (healthy, mut healthy_rx) = Peer::new(player(), 2, total.clone());
    slow.send(9111, 1, vec![7; 992].into()).unwrap();
    assert_eq!(total.available_permits(), 0);
    healthy
        .send(1008, 2, Bytes::from_static(b"heartbeat"))
        .unwrap();
    healthy.send(1212, 3, Bytes::from_static(b"ack")).unwrap();
    assert!(!*healthy.closed.borrow());
    // The first two frames use the peer reserve; the third uses the recovered global pool.
    drop(slow_rx.recv().await);
    healthy
        .send(9113, 4, Bytes::from_static(b"normal"))
        .unwrap();
    for want in [2, 3, 4] {
        assert_eq!(healthy_rx.recv().await.unwrap().packet.packet_id, want);
    }
    assert_eq!(healthy.control.available_permits(), CONTROL_BYTES);
    assert_eq!(total.available_permits(), 1024);
    slow.send(9111, 5, vec![7; 992].into()).unwrap();
    for id in 0..(CONTROL_BYTES / CONTROL_FRAME as usize) {
        healthy
            .send(1214, id as u32, vec![0; CONTROL_FRAME as usize - 32].into())
            .unwrap();
    }
    assert!(healthy.send(1008, 7, Bytes::new()).is_err());
    let (fresh, mut out) = Peer::new(player(), 3, total);
    fresh.send(1008, 9, Bytes::new()).unwrap();
    assert_eq!(out.recv().await.unwrap().packet.packet_id, 9);
}

#[derive(Default)]
struct BlockedTransaction {
    reserved: AtomicU64,
    active: AtomicU64,
    entered: tokio::sync::Notify,
    commit: tokio::sync::Notify,
    events: Mutex<Vec<(i64, &'static str)>>,
}

#[test]
fn oversized_utf8_mod_label_is_accepted_with_bounded_retained_metadata() {
    let large = "界".repeat(70_000);
    let retained = version_label(large.clone());
    assert!(large.starts_with(&*retained));
    assert_eq!(retained.len(), VERSION_LABEL_BYTES / 3 * 3);
    assert_eq!(&*version_label("community-build".into()), "community-build");
}

#[tokio::test]
async fn explorer_login_and_resume_require_a_matching_ticket_and_resource_label() {
    use crate::{profile::roster, proto as pb};
    const ENABLED: &str = "5099-03-01-06-20-13";
    const HERO: u32 = roster::EXPLORER;

    // Exercise the real 1001/1003 socket path. Only the ticket store and
    // the database-backed character and friend queries are substituted.
    struct Launches(Mutex<HashMap<String, Player>>);
    impl GameRuntime for Launches {
        async fn consume_ticket(&self, token: &str, _: Option<&str>) -> io::Result<Option<Player>> {
            Ok(self.0.lock().unwrap().remove(token))
        }
        async fn dispatch(&self, peer: &Peer, packet: Packet) -> io::Result<()> {
            assert_eq!(packet.msg_id, 1005);
            let mut main = pb::PlayerMainDataRsp::decode(
                include_bytes!("../../content/starter-main.pb").as_slice()
            ).unwrap();
            main.characters.push(pb::Character { character_id: HERO, ..Default::default() });
            main.team = Some(pb::Team { char1: HERO, char2: 101002, char3: 0 });
            roster::main_view(&mut main, &peer.resource_version);
            peer.send(1006, packet.packet_id, main.encode_to_vec().into())?;
            let public = pb::FriendSearchRsp {
                status: 1,
                data: Some(pb::PlayerBriefInfo { player_id: 1000002, character_id: HERO, ..Default::default() }),
                ..Default::default()
            };
            peer.send(1728, 0, public.encode_to_vec().into())
        }
        async fn disconnected(&self, _: &Peer) {}
    }
    timeout(Duration::from_secs(10), async {
        let cases = [
            (true, ENABLED, 37),
            (false, ENABLED, 36), // Previous resource cache, new ordinary launch.
            (true, "5099-03-01-06-20-12", 36),
            (false, "5072-07-23-21-41-38", 36),
            (true, "5099-03-01-06-20-13 ", 27),
            (true, "", 27),
            (false, "", 27),
            (true, ENABLED, 37),
        ];
        let tickets = cases.iter().enumerate().map(|(i, &(explorer, _, _))| {
            (format!("launch-{i}"), Player { epoch: i as i64 + 1, explorer, ..player() })
        }).collect();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, shutdown) = watch::channel(false);
        let server = tokio::spawn(serve(listener, Arc::new(Launches(Mutex::new(tickets))), 8, shutdown));
        for (i, (_, label, count)) in cases.into_iter().enumerate() {
            let mut socket = TcpStream::connect(addr).await.unwrap();
            assert_eq!(verify(&mut socket, &format!("launch-{i}")).await, auth::verified(Some(&player())));
            let login = PlayerLoginReq {
                resource_version: label.into(),
                client_version: ENABLED.into(),
                os_name: if label.is_empty() { "Android" } else { "Windows" }.into(),
                is_reconnect: i != 0,
                ..Default::default()
            };
            send(&mut socket, 1003, 72, login.encode_to_vec().into()).await;
            assert_eq!(receive(&mut socket).await.0.msg_id, 1004);
            send(&mut socket, 1005, 73, Bytes::new()).await;
            let (h, data) = receive(&mut socket).await;
            assert_eq!((h.msg_id, h.packet_id), (1006, 73));
            let main = pb::PlayerMainDataRsp::decode(data.as_slice()).unwrap();
            assert_eq!(main.characters.len(), count, "launch {i}");
            assert_eq!(main.team.unwrap().char1, if count == 37 { HERO } else { 101002 });
            let (h, data) = receive(&mut socket).await;
            assert_eq!(h.msg_id, 1728);
            let public = pb::FriendSearchRsp::decode(data.as_slice()).unwrap().data.unwrap();
            assert_eq!(public.character_id, if count == 37 { HERO } else { roster::EXPLORER_FALLBACK });
        }
        stop.send(true).unwrap();
        server.await.unwrap().unwrap();
    }).await.unwrap();
}

impl GameRuntime for BlockedTransaction {
    async fn local_launcher(
        &self,
        _: crate::accounts::seats::Endpoints,
        req: &VerifyLoginTokenReq,
    ) -> io::Result<Option<crate::accounts::seats::LauncherTicket>> {
        match req.login_token.as_str() {
            "slow-proof" => std::future::pending().await,
            "verified-proof" => Ok(Some(crate::accounts::seats::LauncherTicket::new(
                "oft_17".into(),
                player().slot,
            ))),
            _ => Ok(None),
        }
    }
    async fn consume_ticket(&self, token: &str, slot: Option<&str>) -> io::Result<Option<Player>> {
        let epoch: u64 = token.strip_prefix("oft_").unwrap_or(token).parse().unwrap();
        self.reserved.fetch_max(epoch, Ordering::SeqCst);
        if epoch == 17 {
            assert_eq!(slot, Some("private-role"));
            self.entered.notify_one();
            self.commit.notified().await;
        }
        Ok(Some(Player {
            epoch: epoch as i64,
            ..player()
        }))
    }
    async fn activate(&self, player: &Player) -> io::Result<bool> {
        if self.reserved.load(Ordering::SeqCst) != player.epoch as u64 {
            return Ok(false);
        }
        self.active.store(player.epoch as u64, Ordering::SeqCst);
        self.events.lock().unwrap().push((player.epoch, "activate"));
        Ok(true)
    }
    async fn release_reservation(&self, p: &Player) {
        self.events.lock().unwrap().push((p.epoch, "released"));
    }
    async fn dispatch(&self, p: &Peer, _: Packet) -> io::Result<()> {
        assert_eq!(p.player.epoch, 1);
        self.entered.notify_one();
        self.commit.notified().await;
        assert_eq!(
            self.active.load(Ordering::SeqCst),
            1,
            "rejected takeover fenced a live transaction"
        );
        self.events.lock().unwrap().push((1, "commit"));
        Ok(())
    }
    async fn disconnected(&self, p: &Peer) {
        self.events.lock().unwrap().push((p.player.epoch, "closed"));
    }
}

#[tokio::test]
async fn local_login_bounds_proof_but_preserves_late_committed_epoch_for_rejection() {
    let addr = ([127, 0, 0, 1], 10001).into();
    timeout(Duration::from_secs(3), async {
        for (token, identity, budget_ms, commit) in [
            ("slow-proof", "sdk-identity", 20, false),
            ("verified-proof", "sdk-identity", 0, false),
            ("oft_17", "private-role", 0, false),
            ("verified-proof", "sdk-identity", 80, true),
            ("oft_17", "private-role", 80, true),
        ] {
            let db = Arc::new(BlockedTransaction::default());
            db.active.store(1, Ordering::SeqCst);
            let server = Arc::new(Server::new());
            let (mut client, worker) = tokio::io::duplex(4096);
            let (read, write) = tokio::io::split(worker);
            let (_stop, shutdown) = watch::channel(false);
            let req = VerifyLoginTokenReq {
                login_token: token.into(),
                sdk_uid: identity.into(),
                ..Default::default()
            };
            send(&mut client, auth::VERIFY_REQ, 71, req.encode_to_vec().into()).await;
            let deadline = Instant::now() + Duration::from_millis(budget_ms);
            let login = session::Login {
                deadline,
                public_ticket: None,
                launcher: Some((addr, addr)),
            };
            let (result, ()) = tokio::join!(
                session::run(read, write, login, server, db.clone(), shutdown),
                async {
                    if commit {
                        db.entered.notified().await;
                        tokio::time::sleep_until(deadline + Duration::from_millis(10)).await;
                        db.commit.notify_one();
                    }
                }
            );
            assert_eq!(db.active.load(Ordering::SeqCst), 1);
            if !commit {
                assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::TimedOut));
                assert_eq!(db.reserved.load(Ordering::SeqCst), 0);
                assert!(db.events.lock().unwrap().is_empty());
                continue;
            }
            result.unwrap();
            let (header, body) = receive(&mut client).await;
            assert_eq!((header.msg_id, header.packet_id), (auth::VERIFY_RSP, 71));
            assert_eq!(body, auth::verified(None));
            assert_eq!(*db.events.lock().unwrap(), [(17, "released")]);
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn blocked_predecessor_rejects_reconnect_within_deadline_and_retains_handoff_order() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let db = Arc::new(BlockedTransaction::default());
    let (stop, shutdown) = watch::channel(false);
    let server = tokio::spawn(serve(listener, db.clone(), 16, shutdown));
    let mut first = TcpStream::connect(addr).await.unwrap();
    assert_eq!(
        verify(&mut first, "1").await,
        auth::verified(Some(&player()))
    );
    send(&mut first, 1003, 2, Bytes::new()).await;
    assert_eq!(receive(&mut first).await.0.msg_id, 1004);
    send(&mut first, 9099, 3, Bytes::new()).await;
    db.entered.notified().await;
    let try_ticket = |epoch: &'static str| async move {
        let mut s = TcpStream::connect(addr).await.unwrap();
        let body = verify(&mut s, epoch).await;
        (s, body)
    };
    let started = Instant::now();
    let (_, second) = timeout(HANDOFF + Duration::from_secs(1), try_ticket("2"))
        .await
        .unwrap();
    assert_eq!(second, auth::verified(None));
    assert_eq!(db.active.load(Ordering::SeqCst), 1);
    assert!(started.elapsed() >= HANDOFF);
    assert!(!db.events.lock().unwrap().contains(&(1, "commit")));
    // A fourth connection arriving before epoch 3 completes must not jump over epoch 1.
    let third = tokio::spawn(try_ticket("3"));
    timeout(Duration::from_secs(1), async {
        while db.reserved.load(Ordering::SeqCst) < 3 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let fourth = tokio::spawn(try_ticket("4"));
    timeout(Duration::from_secs(1), async {
        while db.reserved.load(Ordering::SeqCst) < 4 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!third.is_finished() && !fourth.is_finished());
    db.commit.notify_one();
    let (_, third) = third.await.unwrap();
    let (last, fourth) = fourth.await.unwrap();
    assert_eq!(third, auth::verified(None));
    assert_eq!(fourth, auth::verified(Some(&player())));
    let events = db.events.lock().unwrap().clone();
    assert_eq!(db.active.load(Ordering::SeqCst), 4);
    assert_eq!(
        events
            .iter()
            .filter(|e| e.1 == "activate")
            .copied()
            .collect::<Vec<_>>(),
        vec![(1, "activate"), (4, "activate")]
    );
    assert!(
        events.iter().position(|e| *e == (1, "commit")).unwrap()
            < events.iter().position(|e| *e == (1, "closed")).unwrap()
    );
    drop(last);
    stop.send(true).unwrap();
    server.await.unwrap().unwrap();
    let events = db.events.lock().unwrap();
    let epochs = |event: &str| {
        let mut result = events
            .iter()
            .filter_map(|&(epoch, kind)| (kind == event).then_some(epoch))
            .collect::<Vec<_>>();
        result.sort_unstable();
        result
    };
    assert_eq!(epochs("released"), [2, 3]); // handoff timeout and superseded reservation
    assert_eq!(epochs("closed"), [1, 4]); // replaced owner and final shutdown
}

#[tokio::test]
async fn expired_public_ticket_never_reserves_the_player() {
    let db = Arc::new(BlockedTransaction::default());
    let (_client, worker) = tokio::io::duplex(1024);
    let (read, write) = tokio::io::split(worker);
    let (_stop, shutdown) = watch::channel(false);
    let login = session::Login {
        deadline: Instant::now(),
        public_ticket: Some((71, "oft_18".into())),
        launcher: None,
    };
    let result = session::run(read, write, login, Arc::new(Server::new()), db.clone(), shutdown).await;
    assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::TimedOut));
    assert_eq!(db.reserved.load(Ordering::SeqCst), 0);
    assert!(db.events.lock().unwrap().is_empty());
}

#[tokio::test]
async fn waiting_for_the_uid_gate_cannot_extend_the_handshake() {
    let server = Server::new();
    let runtime = BlockedTransaction::default();
    let lane = Arc::new(tokio::sync::Mutex::new(()));
    let (_stop, shutdown) = watch::channel(false);
    for id in [auth::LOGIN_REQ, auth::ARCHIVE_REQ] {
        for busy in [false, true] {
            let (mut peer, mut queue) = Peer::new(player(), 1, server.output.clone());
            let (mut client, mut reader) = tokio::io::duplex(1024);
            send(&mut client, id, 12, Bytes::new()).await;
            let _busy = busy.then(|| lane.try_lock().unwrap());
            let deadline = Instant::now() + Duration::from_millis(if busy { 25 } else { 0 });
            let result = timeout(
                Duration::from_secs(1),
                session::gameplay(&runtime, &server, &lane, &mut peer, &mut reader, shutdown.clone(), deadline),
            )
            .await
            .expect("a pending handoff cannot block a handshake forever");
            assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::TimedOut));
            assert!(queue.try_recv().is_err());
        }
    }
}
