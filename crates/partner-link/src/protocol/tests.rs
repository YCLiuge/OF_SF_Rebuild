use super::*;
use crate::policy::{Address, PLAZA};

fn start() -> Start {
    Start {
        target: Address {
            ip: "192.0.2.4".parse().unwrap(),
            port: 11000,
        },
        expected_prefix: "Demo".to_owned(),
        rooms: vec![1],
        channels: vec![6],
        mesh: false,
        ignored: vec![],
        site: String::new(),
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

#[test]
fn public_suggestions_are_not_node_bindings_and_wait_for_the_first_heartbeat() {
    let mut cfg = start();
    cfg.mesh = true;
    let mut b = Bridge::new(cfg);
    let original = b.start.target.clone();
    let h = hello(&b);
    accept(&mut b, h);
    let hint = |host: &str, port| {
        ServerAddr {
            host: host.into(),
            port,
        }
        .encode_to_vec()
    };
    let mut msg = remote(&b, SERVERS);
    msg.addrs = vec![
        hint("127.0.0.1", 11000),
        hint("example.com", 11000),
        hint("8.8.4.4", 65536),
        hint("8.8.4.4", 999),
        hint("9.9.9.9", 12000),
        hint("9.9.9.9", 12000),
        vec![0xff],
    ];
    let mut events = Vec::new();
    b.receive(&pack(&msg).unwrap(), 5, &mut events, &mut vec![])
        .unwrap();
    assert!(events.is_empty());
    let mut beat = remote(&b, HEARTBEAT);
    beat.has_state = true;
    beat.state_version = 1;
    beat.peer_names = vec![b.me.clone()];
    b.receive(&pack(&beat).unwrap(), 10, &mut events, &mut vec![])
        .unwrap();
    assert!(
        matches!(&events[..],[Up::Ready(_),Up::Suggestions(v)] if v.len()==1 && v[0].socket().to_string()=="9.9.9.9:12000")
    );
    events.clear();
    msg.id = nonce();
    msg.origin = "Other".into();
    b.receive(&pack(&msg).unwrap(), 5010, &mut events, &mut vec![])
        .unwrap();
    assert!(events.is_empty());
    msg.id = nonce();
    msg.origin = b.remote.clone();
    msg.addrs = (10001..10101).map(|p| hint("9.9.9.9", p)).collect();
    b.receive(&pack(&msg).unwrap(), 5011, &mut events, &mut vec![])
        .unwrap();
    assert!(
        matches!(&events[..], [Up::Suggestions(v), Up::Refresh] if v.len()==crate::policy::MAX_SUGGESTIONS)
    );
    assert_eq!(b.start.target, original);
    assert_eq!(b.last_beat, Some(10));
}

#[test]
fn web_directory_excludes_non_public_destinations() {
    let addr = |ip: &str| Address {
        ip: ip.parse().unwrap(),
        port: 12000,
    };
    for ip in [
        "0.1.2.3",
        "10.0.0.1",
        "100.64.8.1",
        "127.1.0.1",
        "169.254.169.254",
        "172.31.255.255",
        "192.168.0.1",
        "192.0.0.8",
        "192.0.2.1",
        "192.88.99.1",
        "198.18.0.5",
        "198.51.100.1",
        "203.0.113.1",
        "224.1.2.3",
        "255.255.255.255",
    ] {
        assert!(!addr(ip).public_partner(), "{ip}");
    }
    assert!(addr("9.9.9.9").public_partner());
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
    m.player_info = Some(profile(guest(1)).unwrap());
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
    player.player_info = Some(profile(guest(1)).unwrap());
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
        let mut info = profile(guest(1)).unwrap();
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
        player.player_info = Some(profile(guest(1)).unwrap());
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

// Build a v2 message from the other end without opening a transport.
fn from_peer(origin: &str, link: &Link) -> Link {
    Link {
        origin: origin.into(),
        id: nonce(),
        relay_to: vec![],
        ..link.clone()
    }
}
fn motion(a: &Avatar, x: i32) -> Item {
    let mut pose = a.pose;
    pose.pos[0] = x;
    Item::Move {
        id: a.id,
        channel: a.channel,
        hero: a.hero,
        pose,
    }
}
fn speech(a: &Avatar, world: bool) -> Item {
    Item::Say(Text {
        id: a.id,
        name: a.name.clone(),
        world,
        channel: if world { 6 } else { a.channel },
        body: "你好".into(),
    })
}

#[test]
fn all_public_maps_round_trip_v2_fields_and_keep_world_channels_raw() {
    let mut b = online();
    let direct = b.remote.clone();
    let scenes = [PLAZA, 1000, 1001, 1002, 1003];
    b.start.rooms = scenes.iter().map(|&s| room_key(s, 1).unwrap()).collect();
    let mut occupied = b.start.rooms.clone();
    occupied.extend([room_key(1000, 2).unwrap(), 0, u32::MAX]);
    let subs = b.heartbeat(&occupied).subs;
    assert_eq!(subs, scenes.map(|s| (u64::from(s) << 32) | 1));
    for scene in scenes {
        let mut a = guest(42);
        a.channel = room_key(scene, 1).unwrap();
        let nearby = speech(&a, false);
        let world = speech(&a, true);
        let movement = motion(&a, 456);
        let sent = b
            .transmit(vec![
                Item::Enter(a.clone()),
                nearby.clone(),
                world.clone(),
                movement.clone(),
            ])
            .unwrap();
        let [player, say, say_world, moving] = sent.as_slice() else {
            panic!("expected four v2 messages")
        };
        let info = player.player_info.as_ref().unwrap();
        assert_eq!((info.scene_id, info.channel_id), (scene, 1));
        assert_eq!(say.datas, [0, scene, 1]);
        assert_eq!(say_world.datas, [6, 0, 0]);
        assert_eq!(moving.datas, [scene, 1]);
        a.issued = [0; 3];
        assert_eq!(
            receive(&mut b, &from_peer(&direct, player)),
            [Item::Enter(a)]
        );
        assert_eq!(receive(&mut b, &from_peer(&direct, say)), [nearby]);
        assert_eq!(receive(&mut b, &from_peer(&direct, say_world)), [world]);
        assert_eq!(receive(&mut b, &from_peer(&direct, moving)), [movement]);
    }
}

#[test]
fn nearby_chat_and_motion_require_the_current_scene_as_well_as_the_channel() {
    let mut b = online();
    let direct = b.remote.clone();
    let key = room_key(1000, 1).unwrap();
    b.start
        .rooms
        .extend([key, room_key(1000, 2).unwrap(), room_key(1001, 1).unwrap()]);
    let mut a = guest(42);
    a.channel = key;
    let sent = b
        .transmit(vec![
            Item::Enter(a.clone()),
            speech(&a, false),
            motion(&a, 123),
        ])
        .unwrap();
    let mut player = from_peer(&direct, &sent[0]);
    assert!(matches!(
        receive(&mut b, &player).as_slice(),
        [Item::Enter(_)]
    ));
    for (scene, channel) in [
        (PLAZA, 1),
        (1001, 1),
        (1000, 2),
        (1000, 0),
        (1000, 100_000),
        (PLAZA, key),
        (1000, key),
        (1004, 1),
        (0, 1),
    ] {
        let mut say = from_peer(&direct, &sent[1]);
        say.datas = vec![6, scene, channel];
        let mut movement = from_peer(&direct, &sent[2]);
        movement.datas = vec![scene, channel];
        assert!(receive(&mut b, &say).is_empty());
        assert!(receive(&mut b, &movement).is_empty());
    }
    assert_eq!(b.directory[&42].actor.as_ref().unwrap().pose, a.pose);
    assert_eq!(
        receive(&mut b, &from_peer(&direct, &sent[1])),
        [speech(&a, false)]
    );
    assert_eq!(
        receive(&mut b, &from_peer(&direct, &sent[2])),
        [motion(&a, 123)]
    );

    // A packed key sent as a raw plaza channel must withdraw the old actor.
    player.id = nonce();
    player.state_version += 1;
    let info = player.player_info.as_mut().unwrap();
    info.scene_id = PLAZA;
    info.channel_id = key;
    assert_eq!(receive(&mut b, &player), [Item::Leave(42)]);
    assert!(receive(&mut b, &from_peer(&direct, &sent[1])).is_empty());
    assert!(receive(&mut b, &from_peer(&direct, &sent[2])).is_empty());
    let world = b.transmit(vec![speech(&a, true)]).unwrap().pop().unwrap();
    assert_eq!(
        receive(&mut b, &from_peer(&direct, &world)),
        [speech(&a, true)]
    );
}

const EAST: &str = "East&aaaa0001&10";
const LEAF: &str = "Leaf&bbbb0002&20";
const SITE: &str = "0123456789abcdef";

fn mesh() -> Bridge {
    let mut b = Bridge::new(Start {
        mesh: true,
        site: SITE.into(),
        ignored: vec!["Mute".into()],
        ..start()
    });
    let h = hello(&b);
    accept(&mut b, h);
    b
}

fn state(origin: &str, version: u64, peers: &[&str], rooms: &[u32]) -> Link {
    Link {
        kind: HEARTBEAT,
        id: nonce(),
        origin: origin.into(),
        has_state: true,
        state_version: version,
        peer_names: peers.iter().map(|s| (*s).to_owned()).collect(),
        subs: rooms
            .iter()
            .map(|&c| (u64::from(PLAZA) << 32) | u64::from(c))
            .collect(),
        ..Default::default()
    }
}

fn visitor(origin: &str, id: u32, version: u64) -> Link {
    Link {
        kind: PLAYER,
        id: nonce(),
        origin: origin.into(),
        state_version: version,
        player_info: Some(profile(guest(id)).unwrap()),
        ..Default::default()
    }
}

fn enter(b: &mut Bridge, origin: &str, raw: u32, version: u64) -> Avatar {
    let items = receive(b, &visitor(origin, raw, version));
    let [Item::Enter(actor)] = items.as_slice() else {
        panic!("expected one visitor from {origin}, got {items:?}");
    };
    actor.clone()
}

#[test]
fn mesh_requires_the_selected_neighbour_and_every_reciprocal_hop() {
    let mut b = mesh();
    let (direct, me) = (b.remote.clone(), b.me.clone());
    let anonymous = "&00000000&0";
    receive(&mut b, &state(EAST, 1, &[&direct], &[]));
    receive(&mut b, &state(&direct, 1, &[EAST], &[]));
    assert!(b.last_beat.is_none());
    receive(&mut b, &state(&direct, 2, &[&me, EAST, anonymous], &[]));
    receive(&mut b, &state(anonymous, 1, &[&direct], &[]));
    receive(&mut b, &state(LEAF, 1, &[EAST], &[1]));
    receive(&mut b, &state(EAST, 2, &[LEAF], &[]));
    assert!(b
        .graph
        .status()
        .iter()
        .any(|n| n.origin == EAST && !n.confirmed));
    for origin in [anonymous, EAST, LEAF, "Unknown"] {
        assert!(receive(&mut b, &visitor(origin, 7, 15)).is_empty());
    }
    assert!(b.directory.is_empty());

    receive(&mut b, &state(EAST, 3, &[&direct, LEAF], &[]));
    let local = enter(&mut b, &direct, 7, 100);
    let east = enter(&mut b, EAST, 7, 14);
    let leaf = enter(&mut b, LEAF, 7, 1);
    assert_eq!(HashSet::from([local.id, east.id, leaf.id]).len(), 3);
    assert_eq!(east.name, "East·小林");
    assert_eq!(leaf.name, "Leaf·小林");
    let (nodes, _) = b.maintain(60, &mut vec![]);
    let nodes = nodes.unwrap();
    assert_eq!(nodes.len(), 3);
    for (node, name) in nodes.iter().zip([&*direct, EAST, LEAF]) {
        assert_eq!(node.origin, name);
        assert!(node.confirmed && node.visitors == 1);
    }
    assert_eq!(nodes.iter().map(|n| n.hops).collect::<Vec<_>>(), [1, 2, 3]);

    // A stale edge cannot keep a leaf alive after the intermediate server drops it.
    assert_eq!(
        receive(&mut b, &state(EAST, 4, &[&direct], &[])),
        [Item::Leave(leaf.id)]
    );
    receive(&mut b, &state(EAST, 3, &[&direct, LEAF], &[]));
    assert!(receive(&mut b, &visitor(LEAF, 7, 2)).is_empty());
    assert_eq!(b.directory[&east.id].actor.as_ref(), Some(&east));
    receive(&mut b, &state(EAST, 5, &[&direct, LEAF], &[]));
    assert_eq!(enter(&mut b, LEAF, 7, 3), leaf);
    let mut gone = visitor(LEAF, 7, 4);
    gone.player_info.as_mut().unwrap().offline = true;
    assert_eq!(receive(&mut b, &gone), [Item::Leave(leaf.id)]);
    assert!(receive(&mut b, &visitor(LEAF, 7, 3)).is_empty());
    let mut out = vec![];
    b.maintain(15_050, &mut out);
    assert_eq!(out, [Item::Leave(east.id)]);
    assert_eq!(b.directory[&local.id].actor.as_ref(), Some(&local));
}

#[test]
fn mesh_ignores_the_exact_source_name_across_restarts() {
    let mut b = mesh();
    let (direct, me) = (b.remote.clone(), b.me.clone());
    let other = "Mute2&33333333&10";
    for (version, name) in [(1, "Mute&11111111&10"), (2, "mUTE&22222222&20")] {
        receive(&mut b, &state(&direct, version, &[&me, name, other], &[]));
        receive(&mut b, &state(name, 1, &[&direct], &[1]));
        receive(&mut b, &state(other, version, &[&direct], &[1]));
        assert!(receive(&mut b, &visitor(name, 19, 1)).is_empty());
        assert!(b.known_id(name, 19).is_none());
        assert!(b
            .graph
            .status()
            .iter()
            .any(|n| { n.origin == name && n.confirmed && n.ignored && n.dropped == 1 }));
        assert_eq!(b.graph.destinations(&direct, None), [other]);
    }
    assert_eq!(enter(&mut b, other, 19, 1).name, "Mute2·小林");
}

#[test]
fn mesh_routes_movement_by_subscription_and_suppresses_local_reflections() {
    let mut b = mesh();
    let (direct, me) = (b.remote.clone(), b.me.clone());
    let sibling = format!("Rota&{SITE}-88888888&20");
    receive(&mut b, &state(&direct, 1, &[&me, EAST, &sibling], &[]));
    receive(&mut b, &state(&sibling, 1, &[&direct], &[1]));
    receive(&mut b, &state(EAST, 1, &[&direct, LEAF], &[2]));
    receive(&mut b, &state(LEAF, 1, &[EAST], &[1]));
    let actor = guest(42);
    let movement = Item::Move {
        id: actor.id,
        channel: actor.channel,
        hero: actor.hero,
        pose: actor.pose,
    };
    let say = |world| {
        Item::Say(Text {
            id: 42,
            name: "小林".into(),
            world,
            channel: if world { 6 } else { 1 },
            body: "你好".into(),
        })
    };
    let sent = b
        .transmit(vec![
            Item::Enter(actor),
            say(false),
            say(true),
            movement.clone(),
        ])
        .unwrap();
    assert!(sent[0].relay_to.is_empty());
    for m in &sent[1..3] {
        assert_eq!(m.msg_id, CHAT);
        assert_eq!(m.relay_to, [EAST, LEAF]);
    }
    assert_eq!(sent[3].msg_id, MOVEMENT);
    assert_eq!(sent[3].relay_to, [LEAF]);
    for m in &sent {
        assert!(receive(&mut b, m).is_empty());
    }
    assert!(receive(&mut b, &visitor(&sibling, 42, 2)).is_empty());
    assert!(b.directory.is_empty());
    receive(&mut b, &state(LEAF, 2, &[EAST], &[]));
    assert!(b.transmit(vec![movement.clone()]).unwrap().is_empty());
    receive(&mut b, &state(&direct, 2, &[&me, EAST], &[1]));
    assert!(b.transmit(vec![movement]).unwrap()[0].relay_to.is_empty());

    let bridge = "Rota&fedcba9876543210-88888888&20";
    receive(&mut b, &state(&direct, 3, &[&me, bridge], &[]));
    receive(&mut b, &state(bridge, 1, &[&direct], &[1]));
    assert_ne!(enter(&mut b, bridge, TRANSIT_BASE, 1).id & TRANSIT_BIT, 0);
    assert_eq!(enter(&mut b, &direct, TRANSIT_BASE, 1).id & TRANSIT_BIT, 0);
}

#[test]
fn mesh_separates_same_numbered_subscriptions_and_same_player_ids_by_source() {
    let mut b = mesh();
    let (direct, me) = (b.remote.clone(), b.me.clone());
    let stage = room_key(1000, 1).unwrap();
    b.start.rooms.push(stage);
    let mut bad = state(&direct, 1, &[&me, EAST], &[]);
    bad.subs = vec![
        (u64::from(PLAZA) << 32) | u64::from(stage),
        1,
        1000u64 << 32,
        (1000u64 << 32) | 100_000,
    ];
    receive(&mut b, &bad);
    assert!(!b.graph.subscribed(&direct, stage));
    assert!(!b.graph.subscribed(&direct, 1));
    receive(&mut b, &state(EAST, 1, &[&direct, LEAF], &[1]));
    let mut leaf = state(LEAF, 1, &[EAST], &[]);
    leaf.subs.push((1000u64 << 32) | 1);
    receive(&mut b, &leaf);
    let plaza_actor = enter(&mut b, EAST, 42, 1);
    let mut player = visitor(LEAF, 42, 1);
    player.player_info.as_mut().unwrap().scene_id = 1000;
    let entered = receive(&mut b, &player);
    let [Item::Enter(stage_actor)] = entered.as_slice() else {
        panic!("missing stage visitor")
    };
    assert_eq!(stage_actor.channel, stage);
    assert_ne!(plaza_actor.id, stage_actor.id);

    let raw = Avatar {
        channel: stage,
        ..guest(42)
    };
    let sent = b
        .transmit(vec![
            motion(&raw, 222),
            motion(&guest(42), 333),
            speech(&raw, false),
        ])
        .unwrap();
    let [say, plaza_move, stage_move] = sent.as_slice() else {
        panic!("movements must be batched separately for each map")
    };
    assert_eq!(say.datas, [0, 1000, 1]);
    assert_eq!(say.relay_to, [EAST, LEAF]);
    assert_eq!(plaza_move.datas, [PLAZA, 1]);
    assert_eq!(plaza_move.relay_to, [EAST]);
    assert_eq!(stage_move.datas, [1000, 1]);
    assert_eq!(stage_move.relay_to, [LEAF]);
    assert!(receive(&mut b, &from_peer(EAST, say)).is_empty());
    assert!(receive(&mut b, &from_peer(EAST, stage_move)).is_empty());
    assert!(receive(&mut b, &from_peer(LEAF, plaza_move)).is_empty());
    assert_eq!(
        receive(&mut b, &from_peer(LEAF, say)),
        [speech(stage_actor, false)]
    );
    assert_eq!(
        receive(&mut b, &from_peer(LEAF, stage_move)),
        [motion(stage_actor, 222)]
    );
    assert_eq!(
        receive(&mut b, &from_peer(EAST, plaza_move)),
        [motion(&plaza_actor, 333)]
    );

    receive(&mut b, &state(LEAF, 2, &[EAST], &[]));
    assert!(b.transmit(vec![motion(&raw, 555)]).unwrap().is_empty());
    let mut own = state(&direct, 2, &[&me, EAST], &[]);
    own.subs = leaf.subs;
    receive(&mut b, &own);
    let target = b.transmit(vec![motion(&raw, 555)]).unwrap();
    assert_eq!(target.len(), 1);
    assert!(target[0].relay_to.is_empty());
}

fn offline(origin: &str, raw: u32, version: u64) -> Link {
    let mut m = visitor(origin, raw, version);
    m.player_info.as_mut().unwrap().offline = true;
    m
}

#[test]
fn mesh_orders_offline_first_and_out_of_scope_without_allocating_aliases() {
    let mut b = mesh();
    let (direct, me) = (b.remote.clone(), b.me.clone());
    receive(&mut b, &state(&direct, 1, &[&me, EAST], &[]));
    receive(&mut b, &state(EAST, 1, &[&direct], &[]));
    assert!(receive(&mut b, &offline(EAST, 42, 4)).is_empty());
    assert!(receive(&mut b, &visitor(EAST, 42, 3)).is_empty());
    assert!(b.aliases.is_empty() && b.directory.is_empty());
    let other = enter(&mut b, &direct, 42, 1);
    let live = enter(&mut b, EAST, 42, 5);
    assert_ne!(live.id, other.id);
    receive(&mut b, &state(&direct, 2, &[&me], &[]));
    assert!(b.known_id(EAST, 42).is_none());
    assert!(!b.directory.contains_key(&live.id));
    assert_eq!(b.known_id(&direct, 42), Some(other.id));
    receive(&mut b, &state(&direct, 3, &[&me, EAST], &[]));
    assert!(receive(&mut b, &visitor(EAST, 42, 5)).is_empty());
    assert_eq!(enter(&mut b, EAST, 42, 6), live);
    b.start.channels.clear();
    let mut elsewhere = visitor(EAST, 43, 8);
    elsewhere.player_info.as_mut().unwrap().channel_id = 12;
    assert!(receive(&mut b, &elsewhere).is_empty());
    assert!(receive(&mut b, &visitor(EAST, 43, 7)).is_empty());
    assert!(b.known_id(EAST, 43).is_none());
}

#[test]
fn mesh_releases_inactive_directory_slots_without_reassigning_ids() {
    let mut b = mesh();
    let (direct, me) = (b.remote.clone(), b.me.clone());
    receive(&mut b, &state(&direct, 1, &[&me], &[]));
    let permanent = enter(&mut b, &direct, 1, 1);
    let mut last = permanent.id;
    for raw in 2..=MAX_IDS as u32 + 3 {
        let current = enter(&mut b, &direct, raw, 1);
        assert!(current.id > last);
        last = current.id;
        assert_eq!(
            receive(&mut b, &offline(&direct, raw, 2)),
            [Item::Leave(last)]
        );
        assert!(b.known_id(&direct, raw).is_none());
    }
    assert_eq!(b.directory.len(), 1);
    assert_eq!(b.aliases[&direct].len(), 1);
    assert_eq!(b.known_id(&direct, 1), Some(permanent.id));
    for raw in 1..=RETIRED_LIMIT as u32 {
        b.retired.record((EAST.into(), raw), 4, None);
        b.retired.record((EAST.into(), raw), 5, None);
    }
    assert_eq!(b.retired.latest.len(), RETIRED_LIMIT);
    assert_eq!(b.retired.order.len(), RETIRED_LIMIT);
    // Even after forgetting a version, an old IPC alias is never reused.
    assert!(enter(&mut b, &direct, 2, 10).id > last);
}

#[test]
fn mesh_promotes_waiting_visitor_with_latest_pose_only_after_a_departure() {
    let mut b = mesh();
    let (direct, me) = (b.remote.clone(), b.me.clone());
    receive(&mut b, &state(&direct, 1, &[&me], &[1]));
    for raw in 1..=MAX_VISITORS as u32 {
        enter(&mut b, &direct, raw, 1);
    }
    let raw = MAX_VISITORS as u32 + 1;
    assert!(receive(&mut b, &visitor(&direct, raw, 1)).is_empty());
    let id = b.known_id(&direct, raw).unwrap();
    let mut spare = guest(raw);
    spare.pose.pos[0] = 999;
    let mut movement = b
        .transmit(vec![Item::Move {
            id: raw,
            channel: 1,
            hero: spare.hero,
            pose: spare.pose,
        }])
        .unwrap()
        .pop()
        .unwrap();
    movement.origin = direct.clone();
    assert!(receive(&mut b, &movement).is_empty());
    assert_eq!(b.visible.len(), MAX_VISITORS);
    assert!(b.waiting.contains(&id));
    let old = b.known_id(&direct, 1).unwrap();
    spare.id = id;
    spare.issued = [0; 3];
    assert_eq!(
        receive(&mut b, &offline(&direct, 1, 2)),
        [Item::Leave(old), Item::Enter(spare)]
    );
    assert_eq!(b.visible.len(), MAX_VISITORS);
    assert!(b.waiting.is_empty());
}

#[test]
fn mesh_full_directory_requests_a_snapshot_only_after_space_returns() {
    let mut b = mesh();
    let (direct, me) = (b.remote.clone(), b.me.clone());
    receive(&mut b, &state(&direct, 1, &[&me], &[]));
    for raw in 1..=MAX_IDS as u32 + 1 {
        let info = Info {
            player_id: raw,
            scene_id: 8888,
            ..Default::default()
        };
        b.update(&direct, info, 1, &mut vec![]).unwrap();
    }
    let extra = MAX_IDS as u32 + 1;
    assert!(b.known_id(&direct, extra).is_none());
    assert_eq!(b.directory.len(), MAX_IDS);
    assert!(!b.maintain(2000, &mut vec![]).1);
    assert!(receive(&mut b, &offline(&direct, 1, 2)).is_empty());
    assert!(b.maintain(2001, &mut vec![]).1);
    assert!(!b.maintain(2002, &mut vec![]).1);
    assert!(receive(&mut b, &visitor(&direct, extra, 1)).is_empty());
    assert!(enter(&mut b, &direct, extra, 2).id > MAX_IDS as u32);
}

#[test]
fn v2_control_messages_are_not_generic_protocol_errors() {
    for (kind, version, expected) in [
        (PROPOSE, 2, Fault::NegotiationConflict),
        (CONFLICT, 2, Fault::NegotiationConflict),
        (REJECT_VERSION, 2, Fault::VersionRejected),
        (REJECT_VERSION, 3, Fault::VersionRejected),
        (ACCEPT, 3, Fault::VersionMismatch),
        (CONFLICT, 1, Fault::VersionMismatch),
        (17, 2, Fault::NegotiationType),
    ] {
        let mut b = Bridge::new(start());
        assert!((1..=0x7fff_ffff).contains(&b.conv));
        let mut response = hello(&b);
        response.kind = kind;
        response.protocol_version = version;
        response.challenge.clear();
        response.challenge_for.clear();
        assert_eq!(b.negotiate(&response.encode_to_vec()), Err(expected));
        assert!(!b.accepted && b.last_beat.is_none() && b.remote.is_empty());
        assert!(b.transmit(vec![Item::Enter(guest(1))]).is_err());
        let bytes = crate::ipc::encode(&Up::End(expected)).unwrap();
        assert!(matches!(
            crate::ipc::read(&mut bytes.as_slice()).unwrap(),
            Up::End(actual) if actual == expected
        ));
    }
}

#[test]
fn conflicts_must_match_the_current_outbound_exchange() {
    let mut b = Bridge::new(start());
    let h = hello(&b);
    let mut conflict = h.clone();
    conflict.kind = CONFLICT;
    conflict.conv += 1;
    assert_eq!(b.negotiate(&conflict.encode_to_vec()), Ok(None));
    conflict.conv = b.conv;
    conflict.server_name = "Another".into();
    assert_eq!(b.negotiate(&conflict.encode_to_vec()), Err(Fault::Identity));
    assert!(!b.accepted);
    conflict.server_name = h.server_name.clone();
    accept(&mut b, h);
    assert_eq!(b.negotiate(&conflict.encode_to_vec()), Ok(None));
    assert!(b.accepted && b.last_beat.is_none());
}

#[test]
fn format_faults_do_not_admit_a_guest_or_echo_the_input() {
    let mut b = Bridge::new(start());
    assert_eq!(b.negotiate(&[0x80]), Err(Fault::NegotiationFormat));
    assert!(matches!(unpack(&[0x80]), Err(Fault::Compression)));
    let unframed = snap::raw::Encoder::new().compress_vec(&[0x80]).unwrap();
    assert!(matches!(unpack(&unframed), Err(Fault::EnvelopeFormat)));
    let mut b = mesh();
    let mut invalid = state(&b.remote, 1, &[&b.me], &[]);
    invalid.id.clear();
    let mut out = vec![];
    assert_eq!(
        b.receive(&pack(&invalid).unwrap(), 11, &mut vec![], &mut out),
        Err(Fault::MessageId)
    );
    assert!(out.is_empty() && b.directory.is_empty());
    assert_eq!(
        b.transmit(vec![Item::Leave(0)]).unwrap_err(),
        Fault::OutboundFrame
    );
}

#[test]
fn missing_id_never_enters_the_directory_or_updates_a_lease() {
    let mut b = mesh();
    let (direct, me) = (b.remote.clone(), b.me.clone());
    receive(&mut b, &state(&direct, 1, &[&me, EAST], &[]));
    receive(&mut b, &state(EAST, 1, &[&direct], &[]));
    let count = b.seen.order.len();
    for origin in [&*direct, EAST] {
        let mut malformed = visitor(origin, 7, 6);
        malformed.id.clear();
        assert!(receive(&mut b, &malformed).is_empty());
        let mut beat = state(origin, 8, &[&me], &[]);
        beat.id = "invalid".into();
        b.receive(&pack(&beat).unwrap(), 89, &mut vec![], &mut vec![])
            .unwrap();
    }
    assert_eq!(b.last_beat, Some(50));
    assert_eq!(b.id_drops, [2, 2]);
    assert_eq!(b.seen.order.len(), count);
    assert!(b.directory.is_empty());
    enter(&mut b, EAST, 7, 7);
    enter(&mut b, &direct, 7, 7);
}

#[test]
fn uuid_spelling_is_canonical_only_for_envelopes() {
    let id = "B6FF030A-488e-417A-961F-f72a5377773d";
    let mut b = online();
    assert!(!uuid(id));
    for bad in [
        "B6FF030-A488e-417A-961F-f72a5377773d",
        "B6FF030A-488e-417A-961F-f72a5377773z",
        "B6FF030A488e417A961Ff72a5377773d    ",
        "B6FF030A-488e-417A-961F-f72a5377773 ",
    ] {
        assert!(message_key(bad).is_none());
    }
    let mut packet = visitor(&b.remote, 7, 1);
    packet.id = id.into();
    assert!(matches!(&receive(&mut b, &packet)[..], [Item::Enter(_)]));
    let mut again = visitor(&b.remote, 99, 2);
    again.id = id.replace('-', "").to_ascii_lowercase();
    assert!(receive(&mut b, &again).is_empty());
    assert_eq!(b.directory.len(), 1);
}
