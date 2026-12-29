use super::*;
use crate::policy::Address;

fn start() -> Start {
    Start {
        target: Address {
            ip: "192.0.2.4".parse().unwrap(),
            port: 11000,
        },
        expected_prefix: "Demo".to_owned(),
        rooms: vec![1],
        channels: vec![6],
    }
}
fn hello(b: &Bridge) -> Hello {
    Hello {
        kind: 4,
        conv: b.conv,
        server_name: "Demo&81f0aa03&2026-01-01 00:00:00".into(),
        protocol_version: 2,
        instance_id: nonce(),
        challenge: nonce(),
        challenge_for: b.instance.clone(),
        ..Default::default()
    }
}
fn accept(b: &mut Bridge, mut h: Hello) {
    let p = b.negotiate(&h.encode_to_vec()).unwrap().unwrap();
    assert_eq!(p[0], 1);
    let echo = Hello::decode(&p[1..]).unwrap();
    assert!(!echo.is_public);
    assert_eq!(echo.challenge, h.challenge);
    assert_eq!(echo.conv, h.conv);
    assert_eq!(echo.instance_id, b.instance);
    h.kind = 1;
    h.challenge.clear();
    h.challenge_for.clear();
    b.negotiate(&h.encode_to_vec()).unwrap();
    assert!(b.accepted);
}
fn remote(b: &Bridge, kind: u32) -> Link {
    Link {
        kind,
        id: nonce(),
        origin: b.remote.clone(),
        ..Default::default()
    }
}
fn online() -> Bridge {
    let mut b = Bridge::new(start());
    let h = hello(&b);
    accept(&mut b, h);
    let mut heartbeat = remote(&b, HEARTBEAT);
    heartbeat.peer_names.push(b.me.clone());
    heartbeat.has_state = true;
    heartbeat.state_version = 12;
    let mut events = vec![];
    b.receive(&pack(&heartbeat).unwrap(), 10, &mut events, &mut vec![])
        .unwrap();
    assert!(matches!(&events[..],[Up::Ready(name)] if name=="Demo"));
    b.receive(&pack(&heartbeat).unwrap(), 30, &mut vec![], &mut vec![])
        .unwrap();
    assert_eq!(b.last_beat, Some(10));
    b
}
fn guest(id: u32) -> Avatar {
    Avatar {
        id,
        name: "小林".into(),
        channel: 1,
        hero: 101001,
        pose: Pose {
            pos: [17, -1, 3, 4],
            rot: [0; 4],
        },
        issued: [0, 2, 3],
    }
}
fn receive(b: &mut Bridge, m: &Link) -> Vec<Item> {
    let mut out = vec![];
    b.receive(&pack(m).unwrap(), 50, &mut vec![], &mut out)
        .unwrap();
    out
}
#[test]
fn require_correlated_handshake_and_direct_state() {
    for i in 0..5 {
        let mut b = Bridge::new(start());
        let mut h = hello(&b);
        match i {
            0 => h.kind = 1,
            1 => h.challenge_for = nonce(),
            2 => h.server_name = "other".into(),
            3 => h.protocol_version += 1,
            _ => h.instance_id.clear(),
        }
        assert!(b.negotiate(&h.encode_to_vec()).is_err());
        assert!(!b.accepted);
    }
    let mut b = Bridge::new(start());
    let h = hello(&b);
    accept(&mut b, h);
    assert!(b.transmit(vec![Item::Enter(guest(1))]).is_err());
    let mut m = remote(&b, PLAYER);
    m.player_info = Some(profile(guest(1)));
    m.state_version = 13;
    assert!(receive(&mut b, &m).is_empty());
    assert!(b.directory.is_empty());
}
#[test]
fn reject_discovery_indirect_origins_and_foreign_targets() {
    for i in 0..5 {
        let mut b = online();
        let mut m = remote(&b, DATA);
        match i {
            0 => m.origin = "another".into(),
            1 => m.peer_names.push("other".into()),
            2 => m.relay_to.push("other".into()),
            3 => {
                m.kind = SERVERS;
                m.addrs.push(vec![])
            }
            _ => m.player_servers.push("third".into()),
        }
        assert!(matches!(
            b.receive(&pack(&m).unwrap(), 20, &mut vec![], &mut vec![]),
            Err(Fault::Topology)
        ))
    }
}
#[test]
fn discard_old_directory_private_and_rich_messages() {
    let mut b = online();
    let mut player = remote(&b, PLAYER);
    player.state_version = 121;
    player.player_info = Some(profile(guest(1)));
    let mut say = remote(&b, DATA);
    say.msg_id = CHAT;
    say.datas = vec![6, PLAZA, 1];
    let mut chat = Chat {
        status: 1,
        kind: 1,
        msg: Some(MessageBody {
            player_id: 1,
            name: "伪造".into(),
            text: "你好".into(),
            ..Default::default()
        }),
    };
    say.payload = chat.encode_to_vec();
    assert!(receive(&mut b, &say).is_empty());
    assert!(matches!(
        receive(&mut b, &player).as_slice(),
        [Item::Enter(_)]
    ));
    for k in [0, 1] {
        say.id = nonce();
        chat.kind = k;
        say.payload = chat.encode_to_vec();
        assert!(
            matches!(receive(&mut b,&say).as_slice(),[Item::Say(t)] if t.name=="小林" && t.body=="你好" && t.world==(k==1))
        );
        assert!(receive(&mut b, &say).is_empty());
    }
    for text in [
        "[em:42]",
        "<a>文本",
        "/gm",
        "/collapse",
        "\u{202e}",
        "a\nb",
        "!cmd",
    ] {
        say.id = nonce();
        chat.msg.as_mut().unwrap().text = text.into();
        say.payload = chat.encode_to_vec();
        assert!(receive(&mut b, &say).is_empty())
    }
    for k in [0, 1, 2, 3] {
        player.id = nonce();
        player.state_version += 2;
        let mut info = profile(guest(1));
        match k {
            0 => info.dungeon_id = 3,
            1 => info.channel_owner_id = 1,
            2 => info.offline = true,
            _ => info.scene_id = 8888,
        }
        player.player_info = Some(info);
        assert_eq!(receive(&mut b, &player), [Item::Leave(1)]);
        player.id = nonce();
        player.state_version -= 1;
        player.player_info = Some(profile(guest(1)));
        assert!(receive(&mut b, &player).is_empty());
        player.state_version += 2;
        player.id = nonce();
        assert_eq!(receive(&mut b, &player).len(), 1);
    }
}
#[test]
fn message_size_limits_and_minimal_egress() {
    let mut b = online();
    let oversized = snap::raw::Encoder::new()
        .compress_vec(&vec![0u8; CAP + 1])
        .unwrap();
    assert!(matches!(unpack(&oversized), Err(Fault::Capacity)));
    assert!(matches!(unpack(&vec![0; CAP + 1]), Err(Fault::Capacity)));
    let h = b.heartbeat(&[1, 2]);
    assert_eq!(h.subs, &[(u64::from(PLAZA) << 32) + 1]);
    assert!(h.addrs.is_empty());
    let player = guest(99);
    let mut items = b
        .transmit(vec![
            Item::Enter(player.clone()),
            Item::Move {
                id: 99,
                channel: 1,
                hero: player.hero,
                pose: player.pose,
            },
        ])
        .unwrap();
    let m = items.pop().unwrap();
    assert_eq!(m.datas, [PLAZA, 1]);
    assert_eq!(m.relay_to, [b.remote]);
    let i = items.pop().unwrap().player_info.unwrap();
    assert_eq!(i.player_id, 99);
    assert_eq!(i.chat_channel_id, 0);
    assert_eq!(i.badge_id, 0);
    assert_eq!(i.dungeon_id, 0);
}
