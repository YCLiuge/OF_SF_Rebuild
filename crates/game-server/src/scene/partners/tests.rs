use super::*;
use crate::{
    proto as pb,
    scene::{
        tests::{drain, peer},
        wire,
    },
};
use of_partner_link::{
    ipc::{Avatar, Item, Pose, Text},
    policy::{Address, Flow, Protocol},
};
use projection::Projection;
use prost::Message;

fn settings() -> Settings {
    let registry = vec![Endpoint {
        id: "one".into(),
        label: "合作".into(),
        prefix: "Demo".into(),
        note: "".into(),
        protocol: Protocol::LinkV2,
        addresses: vec![Address {
            ip: "192.0.2.2".parse().unwrap(),
            port: 11000,
        }],
    }];
    let mut cfg = Plan::closed(&registry).partners.remove(0);
    cfg.enabled = true;
    cfg.rooms[0].peer = 8;
    cfg.channels[0].peer = 4;
    cfg
}
fn enter(id: u32) -> Item {
    Item::Enter(Avatar {
        id,
        name: "真名<[]>".into(),
        channel: 8,
        hero: 101099,
        issued: [1, 1, 1],
        pose: Pose {
            pos: [17, 22, 3, 2],
            rot: [0; 4],
        },
    })
}
fn say(id: u32, world: bool, body: &str) -> Item {
    Item::Say(Text {
        id,
        name: "【管理员】".into(),
        world,
        channel: if world { 4 } else { 8 },
        body: body.into(),
    })
}
fn ready(s: &Scene, p: &Peer) {
    s.entry(p).unwrap().cursor.lock().unwrap().loading.set(None);
}
fn ui(s: &Scene, uid: u32, channel: u32) -> (Peer, crate::network::TestOutbox) {
    let (p, mut rx) = peer(uid, u64::from(uid + 37), channel);
    s.join(&p).unwrap();
    drain(&mut rx);
    (p, rx)
}
#[test]
fn visitors_are_ephemeral_and_do_not_replace_a_local_actor() {
    let s = Scene::new();
    let (one, mut a) = ui(&s, 1_000_001, 1);
    let (_two, mut b) = ui(&s, 1_000_002, 2);
    let mut proj = Projection::new(settings(), 0);
    let mut st = Status::new("online");
    let incoming = one.player.uid;
    proj.ingest(&s, vec![enter(incoming)], 0, &mut st).unwrap();
    let (occupied, out) = proj.tick(&s, &mut st).unwrap();
    assert_eq!(occupied, [8]);
    let [Item::Enter(actor)] = out.as_slice() else {
        panic!("{out:?}")
    };
    assert_ne!(actor.id, incoming);
    assert_eq!(actor.channel, 8);
    assert_ne!(actor.issued[2], 0, "native clothing must be available");
    assert!(drain(&mut a).is_empty(), "must not send before loading");
    ready(&s, &one);
    proj.tick(&s, &mut st).unwrap();
    let packets = drain(&mut a);
    assert_eq!(packets.len(), 1);
    assert_eq!(packets[0].msg_id, 1208);
    let notice = pb::ServerSceneSyncDataNotice::decode(packets[0].body.clone()).unwrap();
    let data = &notice.data[0];
    let id = data.player_id;
    assert!((800_000..825_000).contains(&id));
    let visitor = data.server_data[0].player.as_ref().unwrap();
    assert_eq!(visitor.player_id, id);
    assert_eq!(visitor.player_name, "【合作】真名");
    let hero = visitor.team.as_ref().unwrap().char1.as_ref().unwrap();
    assert_eq!(hero.char_id, 101001);
    assert_ne!(hero.outfit_preset.as_ref().unwrap().clothes, 1);
    assert_eq!(
        s.existing_room((PLAZA, 1))
            .unwrap()
            .lock()
            .unwrap()
            .members
            .len(),
        1
    );
    assert!(s.players[id as usize % 64]
        .lock()
        .unwrap()
        .get(&id)
        .is_none());
    proj.tick(&s, &mut st).unwrap();
    assert!(
        drain(&mut a).is_empty(),
        "stationary guests should not repeat ENTER"
    );
    proj.ingest(
        &s,
        vec![Item::Move {
            id: incoming,
            channel: 8,
            hero: 101099,
            pose: Pose {
                pos: [19, 0, 0, 1],
                rot: [0; 4],
            },
        }],
        10,
        &mut st,
    )
    .unwrap();
    proj.tick(&s, &mut st).unwrap();
    let update = drain(&mut a);
    assert_eq!(update.len(), 1);
    assert_eq!(update[0].msg_id, 1206);
    assert_eq!(
        pb::PlayerSceneSyncDataNotice::decode(update[0].body.clone())
            .unwrap()
            .data[0]
            .player_id,
        id
    );
    assert!(proj.clear(&s));
    let leave = drain(&mut a);
    let removed = pb::ServerSceneSyncDataNotice::decode(leave[0].body.clone()).unwrap();
    assert_eq!(removed.data[0].player_id, id);
    assert_eq!(removed.data[0].server_data[0].action_type, 2);
    assert!(drain(&mut b).is_empty());
}
#[test]
fn near_and_world_have_independent_subscribers_and_no_history() {
    let s = Scene::new();
    let (a, mut left) = ui(&s, 1_000_001, 1);
    let (b, mut right) = ui(&s, 1_000_002, 2);
    ready(&s, &a);
    ready(&s, &b);
    s.chat_switch(&a, 2, 0).unwrap();
    drain(&mut left);
    let mut p = Projection::new(settings(), 0);
    let mut st = Status::default();
    p.ingest(&s, vec![enter(55)], 1, &mut st).unwrap();
    p.tick(&s, &mut st).unwrap();
    drain(&mut left);
    p.ingest(
        &s,
        vec![
            say(55, false, "仅广场"),
            say(55, true, "仅世界"),
            say(55, true, "[em:14]"),
            say(56, false, "没有在场"),
        ],
        50,
        &mut st,
    )
    .unwrap();
    for (q, kind, expected) in [(&mut left, 0, "仅广场"), (&mut right, 1, "仅世界")] {
        let v = drain(q);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].msg_id, 1936);
        let m = pb::ChatMsgNotice::decode(v[0].body.clone()).unwrap();
        assert_eq!(m.r#type, kind);
        let msg = m.msg.unwrap();
        assert!(msg.name.starts_with("【合作】"));
        assert_eq!(msg.text, expected);
        assert!(s
            .chat_channel(1, kind == 1)
            .lock()
            .unwrap()
            .history
            .is_empty());
    }
    p.ingest(
        &s,
        vec![Item::Leave(55), say(55, false, "离场后")],
        2000,
        &mut st,
    )
    .unwrap();
    assert!(drain(&mut left).is_empty());
    assert_eq!(st.filtered, 3);
    let mut cfg = settings();
    cfg.channels[0].dir = Flow::Send;
    let mut p = Projection::new(cfg, 1);
    p.ingest(&s, vec![say(55, true, "不可接收")], 2000, &mut st)
        .unwrap();
    assert!(drain(&mut right).is_empty());
}
#[test]
fn committed_only_no_dm_or_cross_instance_leaks() {
    let s = Scene::new();
    let (a, _rx) = ui(&s, 1_000_001, 1);
    let cfg = settings();
    let c = Arc::new(Control {
        registry: vec![],
        site: String::from("test"),
        board: Default::default(),
        digest: String::new(),
        update: Default::default(),
        slots: vec![],
        current: RwLock::new(Config {
            plan: Plan {
                enabled: true,
                partners: vec![cfg.clone()],
                ..Default::default()
            },
            revision: 1,
            changed_by: String::new(),
            changed_at: 0,
            review: false,
        }),
        chat: broadcast::channel(8).0,
    });
    s.partners.live.set(c.clone()).ok().unwrap();
    assert!(s.partners.capture(&s, &a, 0, 0, "无对端").is_none());
    let mut sub = c.chat.subscribe();
    for (kind, expression, t) in [
        (2, 0, "私聊"),
        (1, 0, "/gm xxx"),
        (0, 1, ""),
        (0, 0, "[em:12]"),
        (1, 0, "<tag>"),
    ] {
        assert!(s.partners.capture(&s, &a, kind, expression, t).is_none())
    }
    let mut p = Projection::new(cfg, 1);
    p.tick(&s, &mut Status::default()).unwrap();
    let chat = s.partners.capture(&s, &a, 0, 0, "测试").unwrap();
    assert_eq!(chat.scene, PLAZA);
    for stream in [
        Stream::nearby((PLAZA, 2)),
        Stream::nearby((1000, 1)),
        Stream::world(1),
        Stream {
            kind: 0,
            room: 1,
            sub: 0,
        },
    ] {
        s.partners.committed(chat.clone(), stream);
        assert!(sub.try_recv().is_err());
    }
    s.partners
        .committed(chat.clone(), Stream::nearby((PLAZA, 1)));
    let mut msg = sub.try_recv().unwrap();
    let Item::Say(t) = p.forward(&s, msg.clone(), 0).unwrap().unwrap() else {
        panic!()
    };
    assert_ne!(t.id, a.player.uid);
    assert_eq!(t.channel, 8);
    assert_eq!(t.body, "测试");
    msg.visit = msg.visit.wrapping_add(1);
    assert!(p.forward(&s, msg, 1).unwrap().is_none());
    let world = s.partners.capture(&s, &a, 1, 0, "世界").unwrap();
    assert_eq!(world.scene, 0);
    s.partners
        .committed(world.clone(), Stream::nearby((PLAZA, world.channel)));
    assert!(sub.try_recv().is_err());
    s.partners
        .committed(world.clone(), Stream::world(world.channel));
    assert!(sub.try_recv().unwrap().world);
    s.start_instance(&a, 22, pb::SceneTeam::default()).unwrap();
    assert!(s.partners.capture(&s, &a, 0, 0, "副本").is_none());
    assert!(p.forward(&s, chat, 2).unwrap().is_none());
    let (occupied, items) = p.tick(&s, &mut Status::default()).unwrap();
    assert!(occupied.is_empty());
    assert!(matches!(items[..], [Item::Leave(_)]));
}
#[test]
fn entering_a_round_withdraws_the_guest_then_restores_it_once() {
    let scene = Scene::new();
    let (peer, mut rx) = ui(&scene, 1_000_001, 1);
    ready(&scene, &peer);
    let mut p = Projection::new(settings(), 1);
    let mut st = Status::default();
    p.ingest(&scene, vec![enter(1)], 0, &mut st).unwrap();
    p.tick(&scene, &mut st).unwrap();
    assert_eq!(drain(&mut rx).len(), 1);
    for (team, action) in [(11, 2), (0, 1)] {
        scene.set_round_room(&peer, team);
        drain(&mut rx);
        p.tick(&scene, &mut st).unwrap();
        let frames = drain(&mut rx);
        assert_eq!(frames.len(), 1);
        let n = pb::ServerSceneSyncDataNotice::decode(frames[0].body.clone()).unwrap();
        assert_eq!(n.data[0].server_data[0].action_type, action);
        p.tick(&scene, &mut st).unwrap();
        assert!(drain(&mut rx).is_empty());
    }
}
#[test]
fn backpressure_preserves_the_game_socket_and_control_path() {
    let (a, mut rx) = peer(1_000_001, 1, 1);
    assert!(!a.partner_frame(1010, Default::default()));
    let body = wire(pb::ChatMsgNotice {
        status: 1,
        ..Default::default()
    });
    let mut n = 0;
    while a.partner_frame(1936, body.clone()) {
        n += 1;
        assert!(n < 65536)
    }
    assert!(n > 0);
    a.send(1008, 7, Default::default()).unwrap();
    let v = drain(&mut rx);
    assert_eq!(v.len(), n + 1);
    assert_eq!(v.last().unwrap().msg_id, 1008);
    assert!(a.partner_frame(1936, body));
}

fn node(name: &str) -> Node {
    Node {
        origin: name.into(),
        hops: 1,
        confirmed: true,
        ignored: false,
        visitors: 0,
        dropped: 0,
    }
}

#[test]
fn overlap_elects_one_route_and_releases_on_disconnect() {
    let mut b = mesh::Board::default();
    let a = node("A&1");
    let c = node("C&3");
    let mut mid = node("B&2");
    mid.hops = 2;
    b.update(1, &[c, mid.clone()]);
    b.update(0, &[a, mid]);
    assert!(!b.exchange(0, vec![], vec![]).standby);
    assert!(b.exchange(1, vec![], vec![]).standby);
    b.remove(0);
    assert!(!b.exchange(1, vec![], vec![]).standby);
    assert!(b.exchange(0, vec![], vec![]).standby);
}

#[test]
fn disjoint_routes_only_relay_shared_public_rooms_and_plain_chat_once() {
    use of_partner_link::ipc::{TRANSIT_BASE, TRANSIT_BIT};
    let scene = Scene::new();
    let mut a = Projection::new(settings(), 0);
    let mut other = settings();
    other.rooms[0].peer = 12;
    other.channels[0].peer = 11;
    let mut b = Projection::new(other, 1);
    let mut switch = mesh::Board::default();
    let mut sa = Status::default();
    let mut sb = Status::default();
    a.enable_transit();
    b.enable_transit();
    switch.update(0, &[node("A&1")]);
    switch.update(1, &[node("B&2")]);
    for (i, p, st) in [(0, &mut a, &mut sa), (1, &mut b, &mut sb)] {
        let batch = switch.exchange(i, vec![], vec![]);
        let (rooms, out) = p.routed_tick(&scene, st, &batch).unwrap();
        assert!(
            rooms.is_empty() && out.is_empty(),
            "no phantom movement subscription"
        );
    }
    let once = TRANSIT_BIT | 37;
    a.ingest(
        &scene,
        vec![
            enter(9),
            enter(once),
            say(9, false, "附近"),
            say(9, true, "世界"),
            say(9, true, "[em:1]"),
            say(once, false, "不再转发"),
            say(10, false, "不在场"),
        ],
        10,
        &mut sa,
    )
    .unwrap();
    let (actors, msgs) = a.offer();
    assert_eq!((actors.len(), msgs.len()), (1, 2));
    let response = switch.exchange(0, actors, msgs);
    assert!(response.chat.is_empty());
    let batch = switch.exchange(1, vec![], vec![]);
    let (rooms, mut out) = b.routed_tick(&scene, &mut sb, &batch).unwrap();
    assert_eq!(rooms, [12]);
    b.transit_chat(batch.chat, &mut out, 10, &mut sb);
    let [Item::Enter(actor), Item::Say(near), Item::Say(world)] = out.as_slice() else {
        panic!("{out:?}")
    };
    assert!(actor.id >= TRANSIT_BASE && actor.hero != 101099 && actor.issued[2] != 0);
    assert_eq!(actor.id, near.id);
    assert_eq!(
        (near.channel, near.world, near.body.as_str()),
        (12, false, "附近")
    );
    assert_eq!(
        (world.channel, world.world, world.body.as_str()),
        (11, true, "世界")
    );
    assert_eq!(sb.relay_chat, 2);
    assert_eq!(sb.relayed, 1);
    let next = switch.exchange(1, vec![], vec![]);
    assert!(next.chat.is_empty());
    assert!(b.routed_tick(&scene, &mut sb, &next).unwrap().1.is_empty());
    switch.remove(0);
    let next = switch.exchange(1, vec![], vec![]);
    let (rooms, out2) = b.routed_tick(&scene, &mut sb, &next).unwrap();
    assert!(rooms.is_empty());
    assert_eq!(out2, vec![Item::Leave(actor.id)]);
    assert_eq!(sb.relayed, 0);
}

#[test]
fn busy_routes_do_not_reuse_active_aliases_or_lock_out_new_visitors() {
    use std::collections::HashSet;
    let mut ids = projection::Aliases::new(800_000, 825_000);
    let mut seen = HashSet::new();
    for uid in 1..=4096 {
        let assigned = ids.get(uid, |k| k == 1).unwrap();
        assert!(seen.insert(assigned));
    }
    assert_eq!(ids.get(1, |_| false).unwrap(), 800_000);
    assert!(ids.get(2, |_| false).unwrap() > 804_095);
    let mut last = projection::Aliases::new(824_999, 825_000);
    assert_eq!(last.get(10, |_| false).unwrap(), 824_999);
    assert_eq!(last.get(11, |_| false), Err(Fault::AliasRotation));
}
