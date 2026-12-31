use super::*;
use crate::{auth::Player, network::TestOutbox};
use combat::{AIM, FIRING, PAUSED, RELOAD, RUN};
use map::{shoot, V};
use prost::Message;

fn pair() -> Battle {
    let mut b = Battle::start(&[0, 1], 1, 0);
    b.fighters[0].pos = V(3.6, 0., -4.);
    b.fighters[1].pos = V(4.38, 0., 4.);
    b
}
fn cmd(seq: u32, keys: u8) -> Input {
    Input {
        round: 1,
        life: 1,
        seq,
        keys,
        pitch: -2.,
        ..Default::default()
    }
}
#[test]
fn trace_does_not_magnetise_or_tunnel() {
    for ads in [true, false] {
        let at = V(3.6, 0., -4.);
        // The view ray is 0.78 m to the right of the pivot on open ground.
        for x in [3.6, 4.04, 4.72, 5., 6.] {
            assert!(shoot(at, 0., -2., ads, &[(1, V(x, 0., 4.))]).hit.is_none());
        }
        assert_eq!(
            shoot(at, 0., -2., ads, &[(2, V(4.38, 0., 4.))]).hit,
            Some((2, false))
        );
        assert_eq!(
            shoot(at, 0., 0., ads, &[(1, V(4.38, 0., 4.))]).hit,
            Some((1, true))
        );
        // A player across the barrel but outside the reticle blocks the
        // selected player. Neither should take damage from this shot.
        let across = shoot(
            at,
            0.,
            -2.,
            ads,
            &[(1, V(3.89, 0., -3.4)), (2, V(4.38, 0., 4.))],
        );
        assert!(across.hit.is_none());
        // Eye can see over the short wall. Muzzle cannot.
        let blocked = shoot(V(0., 0., -7.6), 0., 0., ads, &[(1, V(0.78, 0., -4.))]);
        assert!(blocked.hit.is_none() && blocked.blocked);
        assert!(blocked.point.2 < -7.);
        // Backing up against a second crate shortens the shoulder offset.
        // The crate starts at z = -8.80. Allow .12 for the camera body.
        // The visual ray therefore crosses x=3.97 (hip) or 4.15 (ADS).
        let edge = V(3.7, 0., -7.6);
        let x = if ads { 4.15 } else { 3.97 };
        assert_eq!(
            shoot(edge, 0., 0., ads, &[(1, V(x, 0., -4.))]).hit,
            Some((1, true))
        );
        let outside = 4.48;
        assert!(shoot(edge, 0., 0., ads, &[(1, V(outside, 0., -4.))])
            .hit
            .is_none());
        assert_eq!(
            shoot(V(-4.6, 0., -7.6), 0., 0., ads, &[(1, V(-3.82, 0., -4.))]).hit,
            Some((1, true))
        );
        assert_eq!(
            shoot(
                at,
                0.,
                0.,
                ads,
                &[(1, V(4.38, 0., 3.)), (2, V(4.38, 0., 1.))]
            )
            .hit,
            Some((2, true))
        );
    }
}
#[test]
fn symmetric_map_and_no_wall_crossing() {
    let m = map::map();
    assert_eq!(
        map::fingerprint(),
        "a319063f8e47f71ace28287374a1df3e4851c785383721da3d57e01ca9c964c2"
    );
    for &[x, z, rx, rz, h] in &m.cover {
        assert!(m.cover.contains(&[-x, -z, rx, rz, h]));
        for dir in [-1., 1.] {
            let at = V(x, 0., z + dir * (rz + 0.51));
            let stop = map::walk(at, 0., 0., -dir, 0.5);
            assert!((stop.2 - z).abs() > rz + 0.31);
        }
    }
    for &[x, z] in &m.spawn {
        assert!(map::clear(V(x, 0.3, z), V(x, 1.9, z)));
    }
}
#[test]
fn held_fire_expires_and_pause_requires_a_new_down() {
    let mut b = pair();
    b.input(0, cmd(1, 0), 2100);
    b.input(0, cmd(2, FIRING | AIM), 2101);
    b.step(2102);
    b.step(2210);
    assert_eq!(b.fighters[1].hp, 80);
    b.step(2263);
    b.step(2500);
    assert_eq!(b.fighters[0].shot.n, 2);
    b.input(0, cmd(3, FIRING), 2501);
    b.step(2502);
    b.input(0, cmd(4, PAUSED), 2503);
    b.input(0, cmd(5, FIRING), 2504);
    b.step(2505);
    assert_eq!(b.fighters[0].shot.n, 2);
    b.input(0, cmd(6, 0), 2506);
    b.input(0, cmd(7, FIRING), 2507);
    b.step(2510);
    assert_eq!(b.fighters[1].hp, 40);
    b.input(0, cmd(8, RELOAD), 2511);
    b.input(0, cmd(9, FIRING), 2670);
    b.step(4108);
    b.step(4112);
    assert_eq!(b.fighters[0].view(0, 4112).ammo, 30);
    assert_eq!(b.fighters[0].shot.n, 3);
}
#[test]
fn pistol_does_not_burst_replay_or_charge_an_old_life() {
    let mut b = pair();
    for i in 0..10 {
        let now = 2100 + i * 100;
        b.input(
            0,
            Input {
                weapon: 1,
                ..cmd(i as u32 + 1, if i >= 4 { FIRING } else { 0 })
            },
            now,
        );
        b.step(now);
    }
    assert_eq!(b.fighters[1].hp, 66);
    for (j, t) in [3150, 3510].into_iter().enumerate() {
        let n = 20 + j as u32 * 2;
        b.input(
            0,
            Input {
                weapon: 1,
                ..cmd(n, 0)
            },
            t - 1,
        );
        b.input(
            0,
            Input {
                weapon: 1,
                ..cmd(n + 1, FIRING)
            },
            t,
        );
        b.step(t);
    }
    assert_eq!(b.fighters[0].view(0, 3511).ammo, 6);
    assert_eq!(b.scores, [1, 0]);
    b.step(6511);
    assert_eq!(b.fighters[1].life, 2);
    b.input(1, cmd(8, 0), 6515);
    b.input(1, cmd(9, FIRING), 6517);
    assert_eq!(b.fighters[1].view(1, 6519).ack, 0);
    assert_eq!(b.fighters[1].hp, 100);
}
#[test]
fn tied_trade_then_overtime_expires_once() {
    let mut b = pair();
    b.scores = [6, 6];
    for i in 0..2 {
        b.fighters[i].hp = 20;
        b.input(i, cmd(1, 0), 3000);
        b.input(
            i,
            Input {
                yaw: 180. * i as f32,
                ..cmd(2, FIRING)
            },
            3001,
        );
    }
    assert!(!b.step(3005));
    assert_eq!(b.scores, [7, 7]);
    assert!(b.overtime);
    assert!(!b.step(33004));
    assert!(b.step(33005));
}
#[test]
fn ally_blocks_and_sprint_does_not_cache_a_released_shot() {
    let mut b = pair();
    b.fighters[1].side = 0;
    b.input(0, cmd(1, 0), 3000);
    b.input(0, cmd(2, FIRING), 3001);
    b.step(3005);
    assert_eq!(b.fighters[1].hp, 100);
    assert_eq!(b.fighters[0].shot.damage, 0);
    b.input(
        0,
        Input {
            z: 1.,
            ..cmd(3, RUN)
        },
        3200,
    );
    b.step(3201);
    b.input(0, cmd(4, FIRING), 3204);
    b.input(0, cmd(5, 0), 3210);
    b.step(3211);
    b.step(3390);
    assert_eq!(b.fighters[0].shot.n, 1);
}
#[test]
fn four_players_award_one_frag_and_only_recent_assists() {
    for (gap, assist) in [(35, 1), (6000, 1), (6001, 0)] {
        let mut b = Battle::start(&[0, 1, 0, 1], 1, 0);
        b.fighters[0].pos = V(3.6, 0., -4.);
        b.fighters[1].pos = V(4.38, 0., 4.);
        b.fighters[1].hp = 40;
        b.input(0, cmd(1, 0), 3000);
        b.input(0, cmd(2, FIRING), 3001);
        b.step(3002);
        assert_eq!(b.fighters[1].hp, 20);
        b.fighters[0].pos = V(-5., 0., -17.2);
        b.fighters[2].pos = V(3.6, 0., -4.);
        let now = 3002 + gap;
        b.input(2, cmd(1, 0), now - 1);
        b.input(2, cmd(2, FIRING), now);
        assert!(!b.step(now));
        assert_eq!((b.goal, b.scores), (15, [1, 0]));
        assert_eq!(b.fighters[0].score, [0, assist, 0]);
        assert_eq!(b.fighters[1].score, [0, 0, 1]);
        assert_eq!(b.fighters[2].score, [1, 0, 0]);
        assert!(b.fighters[2].shot.down);
        b.fighters[1].link(false);
        b.step(now + 3100);
        assert_eq!(b.fighters[1].hp, 0);
        b.fighters[1].link(true);
        b.step(now + 3134);
        let target = &mut b.fighters[1];
        assert_eq!(
            (target.life, target.hp, target.protect),
            (2, 100, now + 5134)
        );
        target.pos = V(4.38, 0., 4.);
        b.input(2, cmd(3, 0), now + 3160);
        b.input(2, cmd(4, FIRING), now + 3161);
        b.step(now + 3168);
        assert_eq!(b.fighters[2].shot.damage, 0);
        assert_eq!(b.fighters[1].hp, 100);
        b.input(
            1,
            Input {
                life: 2,
                ..cmd(1, 0)
            },
            now + 3180,
        );
        b.input(
            1,
            Input {
                life: 2,
                ..cmd(2, FIRING)
            },
            now + 3181,
        );
        b.step(now + 3202);
        assert_eq!(b.fighters[1].protect, 0);
        assert_eq!(b.scores, [1, 0]);
    }
}

#[test]
fn regulation_tie_runs_one_overtime_and_first_advantage_wins() {
    let mut b = pair();
    assert!(!b.step(299999));
    assert!(!b.overtime);
    assert!(!b.step(300000));
    assert!(b.overtime);
    assert_eq!(b.end, 330000);
    b.fighters[1].hp = 20;
    b.input(0, cmd(1, 0), 300010);
    b.input(0, cmd(2, FIRING), 300011);
    assert!(b.step(300034));
    assert_eq!(b.scores, [1, 0]);
    let mut b = pair();
    b.scores = [1, 0];
    b.input(1, cmd(1, 0), 299998);
    b.input(
        1,
        Input {
            yaw: 180.,
            ..cmd(2, FIRING)
        },
        300000,
    );
    assert!(b.step(300000));
    assert_eq!(b.fighters[1].shot.n, 0);
}

#[test]
fn stale_commands_never_move_or_fire_after_relink_or_between_rounds() {
    let mut b = pair();
    b.input(0, cmd(1, 0), 3000);
    b.input(
        0,
        Input {
            z: 1.,
            ..cmd(2, FIRING)
        },
        3001,
    );
    b.fighters[0].link(false);
    b.step(3010);
    b.fighters[0].link(true);
    b.input(
        0,
        Input {
            z: 1.,
            ..cmd(2, FIRING)
        },
        3011,
    );
    b.input(
        0,
        Input {
            z: 1.,
            round: 2,
            ..cmd(3, FIRING)
        },
        3012,
    );
    b.input(
        0,
        Input {
            z: 1.,
            life: 2,
            ..cmd(4, FIRING)
        },
        3013,
    );
    b.step(3044);
    let p = b.fighters[0].view(0, 3044);
    assert_eq!((p.z, p.ack, p.shot.n, p.ammo), (-4., 2, 0, 30));
    b.input(0, cmd(3, 0), 3049);
    b.input(0, cmd(4, FIRING), 3050);
    b.step(3077);
    assert_eq!(b.fighters[1].hp, 80);
}
#[test]
fn public_input_has_no_effect_fields() {
    for bad in [
        r#"{"op":"join","room":2,"uid":17}"#,
        r#"{"op":"ready","room":2,"on":true,"hero":101001}"#,
        r#"{"op":"input","room":1,"damage":999}"#,
        r#"{"op":"create","size":2,"x":2,"z":3,"channel":1}"#,
    ] {
        assert!(serde_json::from_str::<Command>(bad).is_err());
    }
    assert!(!Input {
        yaw: f32::NAN,
        ..cmd(1, 0)
    }
    .valid());
    assert!(!Input {
        keys: 64,
        ..cmd(1, 0)
    }
    .valid());
}
struct Fixture {
    service: Service,
    peers: Vec<Peer>,
    _rx: Vec<TestOutbox>,
    sub: Vec<watch::Receiver<Arc<Delivery>>>,
}
impl Fixture {
    fn new(count: u32) -> Self {
        Self::channels(count, |uid| if uid == count { 2 } else { 1 })
    }
    fn channels(count: u32, channel: impl Fn(u32) -> u32) -> Self {
        Self::with_versions(count, channel, |_| "")
    }
    fn with_versions(
        count: u32,
        channel: impl Fn(u32) -> u32,
        version: impl Fn(u32) -> &'static str,
    ) -> Self {
        let scene = Arc::new(Scene::new());
        scene.enable_mod_view();
        let service = Service::new(scene.clone());
        let mut peers = Vec::new();
        let mut reads = Vec::new();
        let mut sub = Vec::new();
        for uid in 1..=count {
            let (mut p, rx) = Peer::for_test(
                Player {
                    uid,
                    slot: uid.to_string(),
                    name: format!("deck{uid}"),
                    registered_at: 1,
                    epoch: 1,
                    explorer: false,
                    timezone: 0,
                    scene: 9999,
                    channel: channel(uid),
                },
                uid.into(),
            );
            p.resource_version = Arc::from(version(uid));
            let actor = Scene::appearance(&crate::proto::PlayerMainDataRsp::default(), &[]);
            scene
                .join_actor_with_device(&p, actor, None, 0, 1, None)
                .unwrap();
            let consent = scene
                .mod_consent(&p, 1 << Capability::RoleBind as u8)
                .unwrap();
            let (tx, rx2) = watch::channel(Arc::default());
            let mut h = service.inner.lock().unwrap();
            h.attach(p.clone(), consent, tx, 0).unwrap();
            h.dispatch(
                uid,
                Command::Hello {
                    v: 1,
                    hash: map::fingerprint().into(),
                },
                0,
            )
            .unwrap();
            peers.push(p);
            reads.push(rx);
            sub.push(rx2);
        }
        Fixture {
            service,
            peers,
            _rx: reads,
            sub,
        }
    }
    fn playing(&self) -> Id {
        let mut h = self.service.inner.lock().unwrap();
        let room = create(&mut h, 1, 2, 25., 10);
        h.dispatch(2, Command::Join { room }, 11).unwrap();
        load(&mut h, room, &[1, 2], 20);
        room
    }
    fn snapshot(&self, uid: Id) -> Value {
        serde_json::from_slice(&self.sub[(uid - 1) as usize].borrow().bytes).unwrap()
    }
    fn returned(&self) {
        let h = self.service.inner.lock().unwrap();
        assert!(h.rooms.is_empty() && h.roster.is_empty());
        assert!(self
            .peers
            .iter()
            .all(|p| p.room_team() == 0 && !p.deck_active.load(Ordering::Acquire)));
    }
    fn replace(&mut self, index: usize, channel: Id, now: Ms) -> Peer {
        let mut h = self.service.inner.lock().unwrap();
        let old = &self.peers[index];
        old.disconnect();
        h.scene.leave(old);
        let mut player = (*old.player).clone();
        player.channel = channel;
        player.epoch += 1;
        let uid = player.uid;
        let (p, rx) = Peer::for_test(player, old.generation + 100);
        let actor = Scene::appearance(&crate::proto::PlayerMainDataRsp::default(), &[]);
        h.scene
            .join_actor_with_device(&p, actor, None, 0, 1, None)
            .unwrap();
        let consent = h
            .scene
            .mod_consent(&p, 1 << Capability::RoleBind as u8)
            .unwrap();
        let (tx, sub) = watch::channel(Arc::default());
        h.attach(p.clone(), consent, tx, now).unwrap();
        h.dispatch(
            uid,
            Command::Hello {
                v: 1,
                hash: map::fingerprint().into(),
            },
            now + 1,
        )
        .unwrap();
        self._rx[index] = rx;
        self.sub[index] = sub;
        std::mem::replace(&mut self.peers[index], p)
    }
}
fn create(h: &mut Hub, owner: Id, size: u8, x: f32, now: Ms) -> Id {
    h.dispatch(owner, Command::Create { size, x, z: 10.4 }, now)
        .unwrap();
    h.roster[&owner]
}
fn load(h: &mut Hub, room: Id, uids: &[Id], at: Ms) {
    for &uid in uids {
        h.dispatch(uid, Command::Ready { room, on: true }, at)
            .unwrap()
    }
    assert_eq!(h.rooms[&room].phase, Phase::Loading);
    for &uid in uids {
        h.dispatch(uid, Command::Loaded { room, round: 1 }, at + 20)
            .unwrap()
    }
    assert_eq!(h.rooms[&room].phase, Phase::Countdown);
    h.tick(at + 3020);
    assert_eq!(h.rooms[&room].phase, Phase::Playing);
}
#[test]
fn three_guests_cannot_take_one_seat_or_view_another_channel() {
    let f = Fixture::new(5);
    let mut h = f.service.inner.lock().unwrap();
    let room = create(&mut h, 1, 2, 25., 10);
    assert!(h.dispatch(5, Command::Join { room }, 21).is_err());
    h.dispatch(2, Command::Join { room }, 22).unwrap();
    for i in 3..5 {
        assert!(h.dispatch(i, Command::Join { room }, 23).is_err())
    }
    let pose = h.scene.pose(&f.peers[0]);
    load(&mut h, room, &[1, 2], 30);
    assert!(f.peers[0].room_team() > 0);
    for i in 2..5 {
        let v: Value = serde_json::from_slice(&f.sub[i].borrow().bytes).unwrap();
        assert_eq!(v["room"], 0);
        assert!(v.get("actors").is_none());
        assert_eq!(v["beacons"], json!([]));
    }
    h.dispatch(1, Command::Leave { room }, 5000).unwrap();
    assert!(h.rooms.is_empty() && h.roster.is_empty());
    assert_eq!(pose, h.scene.pose(&f.peers[0]));
    assert!(f.peers.iter().all(|p| p.room_team() == 0));
    assert!(h
        .dispatch(
            1,
            Command::Create {
                size: 2,
                x: 25.,
                z: 10.4
            },
            5001
        )
        .is_err());
}
#[test]
fn host_change_resets_ready_and_hard_stop_returns_all_players() {
    let f = Fixture::new(6);
    let mut h = f.service.inner.lock().unwrap();
    let room = create(&mut h, 1, 4, 25., 10);
    h.dispatch(2, Command::Join { room }, 11).unwrap();
    h.dispatch(2, Command::Ready { room, on: true }, 12)
        .unwrap();
    h.dispatch(1, Command::Leave { room }, 13).unwrap();
    assert_eq!(h.rooms[&room].seats[0].uid, 2);
    assert!(!h.rooms[&room].seats[0].ready);
    for uid in 3..6 {
        h.dispatch(uid, Command::Join { room }, 14).unwrap()
    }
    load(&mut h, room, &[2, 3, 4, 5], 20);
    drop(h);
    let opt = Options {
        mode: 0,
        ..Default::default()
    };
    assert!(!f.service.configure(99, opt));
    assert!(f.service.configure(1, opt));
    assert_eq!(f.service.report()["members"], 0);
    assert!(f.peers.iter().all(|p| p.room_team() == 0));
}
#[test]
fn playing_repeats_switch_sides_and_restore_on_timeout() {
    let f = Fixture::new(3);
    let mut h = f.service.inner.lock().unwrap();
    let room = create(&mut h, 1, 2, 25., 10);
    h.dispatch(2, Command::Join { room }, 11).unwrap();
    load(&mut h, room, &[1, 2], 20);
    let mut now = 3050;
    for round in 1..=10 {
        let r = h.rooms.get_mut(&room).unwrap();
        let g = r.game.as_mut().unwrap();
        assert_eq!(g.round, round);
        assert_eq!(g.fighters[0].pos.2 < 0., round % 2 == 1);
        g.scores = [7, 2];
        h.tick(now);
        h.tick(now + 10);
        assert_eq!(h.rooms[&room].phase, Phase::Result);
        if round == 10 {
            break;
        }
        for uid in [1, 2] {
            h.dispatch(uid, Command::Again { room, round }, now + 15)
                .unwrap()
        }
        now += 3100;
        h.tick(now);
        now += 33;
    }
    assert_eq!(h.stats.completed, 10);
    h.tick(now + RESULTS);
    assert!(h.rooms.is_empty());
}
#[test]
fn a_lost_link_does_not_heal_the_player_or_keep_an_orphan_round() {
    let f = Fixture::new(3);
    let mut h = f.service.inner.lock().unwrap();
    let room = create(&mut h, 1, 2, 25., 10);
    h.dispatch(2, Command::Join { room }, 11).unwrap();
    load(&mut h, room, &[1, 2], 20);
    h.rooms
        .get_mut(&room)
        .unwrap()
        .game
        .as_mut()
        .unwrap()
        .fighters[0]
        .hp = 9;
    let old = h.clients[&1].id;
    let consent = h.clients[&1].consent;
    h.detach(1, old, 4000);
    let (tx, _rx) = watch::channel(Arc::default());
    let new = h.attach(f.peers[0].clone(), consent, tx, 8000).unwrap();
    h.detach(1, old, 8001);
    h.dispatch(
        1,
        Command::Hello {
            hash: map::fingerprint().into(),
            v: 1,
        },
        8002,
    )
    .unwrap();
    h.dispatch(1, Command::Loaded { room, round: 1 }, 8005)
        .unwrap();
    assert_eq!(h.rooms[&room].game.as_ref().unwrap().fighters[0].hp, 9);
    h.detach(1, new, 9000);
    h.tick(29000);
    assert!(h.rooms.is_empty() && h.roster.is_empty());
    assert!(f.peers.iter().all(|p| p.room_team() == 0));
}

#[test]
fn revoke_wins_even_after_the_deck_socket_drops() {
    for closed in [false, true] {
        let f = Fixture::new(3);
        f.playing();
        {
            let mut h = f.service.inner.lock().unwrap();
            if closed {
                let id = h.clients[&1].id;
                h.detach(1, id, 4000)
            }
            h.scene.mod_consent(&f.peers[0], 0).unwrap();
            if closed {
                h.tick(4450)
            }
        }
        if !closed {
            f.service.check_consent(&f.peers[0])
        }
        f.returned();
        let mut h = f.service.inner.lock().unwrap();
        assert!(!h.clients.contains_key(&1));
        h.tick(4500);
        assert_eq!(f.snapshot(2)["room"], 0);
    }
}

#[test]
fn changing_grants_cannot_inherit_the_previous_room() {
    let f = Fixture::new(3);
    f.playing();
    let mut h = f.service.inner.lock().unwrap();
    let prior = h.clients[&1].consent;
    let new = h
        .scene
        .mod_consent(
            &f.peers[0],
            (1 << Capability::RoleBind as u8) | (1 << Capability::ChatPublicSend as u8),
        )
        .unwrap();
    let (tx, _rx) = watch::channel(Arc::default());
    assert!(h
        .attach(f.peers[0].clone(), prior, tx.clone(), 4000)
        .is_none());
    assert!(h.attach(f.peers[0].clone(), new, tx, 4001).is_some());
    drop(h);
    f.returned();
}

#[test]
fn a_fresh_native_login_can_reclaim_a_distant_seat_only_in_the_original_match() {
    let mut f = Fixture::new(3);
    let scene = f.service.inner.lock().unwrap().scene.clone();
    let place = |p: &Peer, x, z| {
        scene
            .update_actor(p, SceneActionType::UpdateTeam as i32, |v| {
                let pos = v
                    .team
                    .as_mut()
                    .unwrap()
                    .char1
                    .as_mut()
                    .unwrap()
                    .pos
                    .as_mut()
                    .unwrap();
                (pos.x, pos.z) = (x, z);
            })
            .unwrap();
    };
    let room = {
        let mut h = f.service.inner.lock().unwrap();
        h.opts.area = 2;
        place(&f.peers[0], 1800, -600);
        h.dispatch(
            1,
            Command::Create {
                size: 2,
                x: 18.,
                z: -6.,
            },
            10,
        )
        .unwrap();
        let room = h.roster[&1];
        assert!(h.dispatch(2, Command::Join { room }, 11).is_err());
        place(&f.peers[1], 1800, -600);
        h.dispatch(2, Command::Join { room }, 12).unwrap();
        for uid in [1, 2] {
            h.dispatch(uid, Command::Ready { room, on: true }, 20)
                .unwrap();
        }
        // Walking away while loading cannot use the rejoin exception.
        place(&f.peers[0], 2415, 959);
        assert!(h
            .dispatch(1, Command::Loaded { room, round: 1 }, 21)
            .is_err());
        place(&f.peers[0], 1800, -600);
        for uid in [1, 2] {
            h.dispatch(uid, Command::Loaded { room, round: 1 }, 22)
                .unwrap();
        }
        h.tick(3022);
        assert_eq!(h.rooms[&room].phase, Phase::Playing);
        room
    };
    f.replace(0, 1, 4000);
    let p = &f.peers[0];
    let loaded = || Command::Loaded { room, round: 1 };
    {
        let mut h = f.service.inner.lock().unwrap();
        let spawn = scene.pose(p);
        assert!(h.clients[&1]
            .check(&scene, h.rooms[&room].xyz, JOIN_DISTANCE)
            .is_err());
        assert!(h
            .dispatch(
                1,
                Command::Loaded {
                    room: room + 1,
                    round: 1
                },
                4005
            )
            .is_err());
        assert!(h
            .dispatch(1, Command::Loaded { room, round: 2 }, 4006)
            .is_err());
        let team = scene.actor_snapshot(p).unwrap().team.unwrap();
        scene.start_instance(p, 77, team).unwrap();
        assert!(h.dispatch(1, loaded(), 4010).is_err());
        scene.end_instance(p).unwrap();
        scene.transfer_selected(p, 27, (1, 1), 1, 0).unwrap();
        assert!(h.dispatch(1, loaded(), 4020).is_err());
        scene.transfer_selected(p, 28, (9999, 1), 1, 0).unwrap();
        assert_eq!(p.room_team(), 0);
        h.dispatch(1, loaded(), 4000 + REJOIN - 1).unwrap();
        assert_eq!(p.room_team(), BOOT | room);
        assert_eq!(scene.pose(p), spawn);
        assert!(h.rooms[&room].seats[0].lost.is_none());
    }
    let at = 4000 + REJOIN;
    f.replace(0, 1, at);
    let mut h = f.service.inner.lock().unwrap();
    assert!(h.dispatch(1, loaded(), at + REJOIN).is_err());
    h.tick(at + REJOIN);
    drop(h);
    f.returned();
}

#[test]
fn a_reused_uid_or_recreated_public_channel_cannot_reclaim_a_seat() {
    for recreated in [false, true] {
        let mut f = Fixture::new(3);
        f.playing();
        if recreated {
            // Both native users leave. Reopening channel 1 creates a different room.
            let mut h = f.service.inner.lock().unwrap();
            for p in &f.peers[..2] {
                p.disconnect();
                h.scene.leave(p);
            }
            h.tick(4000);
            assert_eq!(h.rooms.len(), 1);
        } else {
            // Change only the profile copied to the replacement, not the held role.
            Arc::make_mut(&mut f.peers[0].player).slot = "other".into();
        }
        f.replace(0, 1, 4010);
        f.returned();
        f.service.inner.lock().unwrap().tick(4020);
        assert_eq!(f.snapshot(1)["room"], 0);
    }
}

#[test]
fn native_reconnect_binds_the_same_seat_once_and_different_channels_cancel() {
    let mut f = Fixture::new(3);
    let room = f.playing();
    let old_id = {
        let mut h = f.service.inner.lock().unwrap();
        let g = h.rooms.get_mut(&room).unwrap().game.as_mut().unwrap();
        g.fighters[0].hp = 13;
        g.fighters[0].score = [2, 1, 1];
        h.clients[&1].id
    };
    let old = f.replace(0, 1, 4000);
    assert_eq!(old.room_team(), 0);
    assert!(!old.deck_active.load(Ordering::Acquire));
    {
        let mut h = f.service.inner.lock().unwrap();
        h.detach(1, old_id, 4002);
        h.tick(4003);
        assert_eq!(f.snapshot(1)["team"][0]["away"], REJOIN - 3);
        h.dispatch(1, Command::Loaded { room, round: 1 }, 4100)
            .unwrap();
        h.tick(4101);
        let a = f.snapshot(1)["actors"][0].clone();
        assert_eq!((a["hp"].as_u64(), a["kills"].as_u64()), (Some(13), Some(2)));
        assert_eq!(a["linked"], true);
        assert_eq!(f.peers[0].room_team(), BOOT | room);
    }
    f.service.logout(&old);
    assert_eq!(f.service.report()["members"], 2);
    let old = f.replace(0, 2, 4700);
    assert_eq!(old.room_team(), 0);
    f.returned();
    f.service.inner.lock().unwrap().tick(4800);
    assert_eq!(f.snapshot(1)["room"], 0);
    assert_eq!(f.snapshot(2)["room"], 0);
}

use crate::proto::{SceneActionType, ServerSceneSyncDataNotice};
fn events(out: &mut TestOutbox) -> Vec<(Id, i32)> {
    let mut all = vec![];
    while let Ok(p) = out.try_recv() {
        if p.msg_id == 1208 {
            let frame = ServerSceneSyncDataNotice::decode(p.body).unwrap();
            for data in frame.data {
                for d in data.server_data {
                    all.push((data.player_id, d.action_type))
                }
            }
        }
    }
    all
}

#[test]
fn a_reconnect_on_the_results_screen_can_vote_with_the_same_seat() {
    let mut f = Fixture::new(3);
    let room = f.playing();
    {
        let mut h = f.service.inner.lock().unwrap();
        let id = h.clients[&1].id;
        h.detach(1, id, 4000);
        h.rooms
            .get_mut(&room)
            .unwrap()
            .game
            .as_mut()
            .unwrap()
            .scores = [1, 7];
        h.tick(4010);
        assert_eq!(h.rooms[&room].phase, Phase::Result);
        h.dispatch(2, Command::Again { room, round: 1 }, 4020)
            .unwrap();
    }
    f.replace(0, 1, 4050);
    let mut h = f.service.inner.lock().unwrap();
    h.dispatch(1, Command::Again { room, round: 1 }, 4100)
        .unwrap();
    assert_eq!(h.rooms[&room].phase, Phase::Countdown);
    assert_eq!(f.peers[0].room_team(), BOOT | room);
    assert!(h.rooms[&room]
        .seats
        .iter()
        .all(|s| s.loaded && s.lost.is_none() && !s.again));
    h.tick(7100);
    let v = f.snapshot(1);
    assert_eq!(v["round"], 2);
    assert_eq!(v["score"], json!([0, 0]));
    assert_eq!(v["actors"][0]["linked"], true);
    h.dispatch(2, Command::Leave { room }, 7200).unwrap();
    drop(h);
    f.returned();
}

#[test]
fn ordinary_leader_changes_replay_only_for_returning_fighters() {
    let mut f = Fixture::new(6);
    let room = f.playing();
    let mut h = f.service.inner.lock().unwrap();
    for rx in &mut f._rx {
        events(rx);
    }
    for id in [101002, 101003] {
        h.scene
            .update_actor(&f.peers[2], SceneActionType::UpdateTeam as i32, |v| {
                v.team.as_mut().unwrap().char1.as_mut().unwrap().char_id = id;
            })
            .unwrap();
        for rx in &mut f._rx[..2] {
            assert!(events(rx).is_empty());
        }
        for rx in &mut f._rx[3..5] {
            assert_eq!(events(rx), vec![(3, SceneActionType::UpdateTeam as i32)]);
        }
    }
    h.dispatch(1, Command::Leave { room }, 5000).unwrap();
    for rx in &mut f._rx[..2] {
        let mut changes = Vec::new();
        while let Ok(packet) = rx.try_recv() {
            if packet.msg_id != 1208 {
                continue;
            }
            let frame = ServerSceneSyncDataNotice::decode(packet.body).unwrap();
            for row in frame.data.into_iter().filter(|r| r.player_id >= 3) {
                assert_eq!(row.player_id, 3);
                changes.extend(row.server_data);
            }
        }
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].action_type, SceneActionType::Leave as i32);
        assert_eq!(changes[1].action_type, SceneActionType::Enter as i32);
        let team = changes[1].player.as_ref().unwrap().team.as_ref().unwrap();
        assert_eq!(team.char1.as_ref().unwrap().char_id, 101003);
    }
    assert_eq!(
        events(&mut f._rx[3]),
        vec![
            (1, SceneActionType::Enter as i32),
            (2, SceneActionType::Enter as i32)
        ]
    );
}

#[test]
fn stationary_plaza_poses_refresh_for_new_and_returning_viewers_only() {
    use crate::{proto as pb, wire::Packet};
    let mut f = Fixture::new(6);
    let scene = f.service.inner.lock().unwrap().scene.clone();
    // Players 1 and 2 play. Player 3 stands still, 4 watches, 5 leaves and
    // 6 joins this channel while the fighters cannot see public messages.
    let mut packet = Packet {
        msg_id: 1203,
        packet_id: 0,
        body: pb::PlayerSceneRecordReq {
            data: Some(pb::PlayerRecorderData {
                char_recorder_data_lst: vec![pb::CharacterRecorderData {
                    char_id: scene.deck_spot(&f.peers[2]).unwrap().team[0],
                    data_lst: vec![pb::SyncRecorderProperty {
                        sync_type: 1,
                        is_static: true,
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }),
        }
        .encode_to_vec()
        .into(),
    };
    let mut recipients = |f: &mut Fixture| {
        packet.packet_id += 1;
        assert!(scene.handle(&f.peers[2], &packet).unwrap());
        let mut ids = Vec::new();
        for (peer, out) in f.peers.iter().zip(&mut f._rx) {
            while let Ok(frame) = out.try_recv() {
                if frame.msg_id == 1206 {
                    ids.push(peer.player.uid);
                }
            }
        }
        ids
    };
    let leave = SceneActionType::Leave as i32;
    let enter = SceneActionType::Enter as i32;
    assert_eq!(recipients(&mut f), [1, 2, 3, 4, 5]);
    assert_eq!(recipients(&mut f), [3]);
    let room = f.playing();
    assert_eq!(events(&mut f._rx[3]), [(1, leave), (2, leave)]);
    assert_eq!(recipients(&mut f), [3]);

    scene.leave(&f.peers[4]);
    assert_eq!(events(&mut f._rx[3]), [(5, leave)]);
    assert_eq!(recipients(&mut f), [3]);
    f.replace(5, 1, 3100);
    assert_eq!(events(&mut f._rx[3]), [(6, enter)]);
    assert_eq!(recipients(&mut f), [3, 4, 6]);
    assert_eq!(recipients(&mut f), [3]);

    f.service
        .inner
        .lock()
        .unwrap()
        .dispatch(1, Command::Leave { room }, 4000)
        .unwrap();
    assert_eq!(events(&mut f._rx[3]), [(1, enter), (2, enter)]);
    for out in &mut f._rx[..2] {
        let changes: Vec<_> = events(out)
            .into_iter()
            .filter(|&(uid, _)| uid >= 5)
            .collect();
        assert_eq!(changes, [(5, leave), (6, enter)]);
    }
    assert_eq!(recipients(&mut f), [1, 2, 3, 4, 6]);
    assert_eq!(recipients(&mut f), [3]);
}

#[test]
fn public_observers_see_one_departure_and_one_return_with_original_pose() {
    let mut f = Fixture::new(4);
    let scene = f.service.inner.lock().unwrap().scene.clone();
    let before = scene.actor_snapshot(&f.peers[0]).unwrap();
    events(&mut f._rx[2]);
    let room = f.playing();
    assert_eq!(
        events(&mut f._rx[2]),
        vec![
            (1, SceneActionType::Leave as i32),
            (2, SceneActionType::Leave as i32)
        ]
    );
    let mut h = f.service.inner.lock().unwrap();
    for i in 1..50 {
        let now = 3200 + u64::from(i) * 34;
        h.dispatch(
            1,
            Command::Input {
                room,
                data: Input {
                    z: 1.,
                    ..cmd(i, RUN)
                },
            },
            now,
        )
        .unwrap();
        h.tick(now);
    }
    assert!(events(&mut f._rx[2]).is_empty());
    assert_eq!(h.scene.actor_snapshot(&f.peers[0]), Some(before.clone()));
    h.dispatch(1, Command::Leave { room }, 5200).unwrap();
    assert_eq!(
        events(&mut f._rx[2]),
        vec![
            (1, SceneActionType::Enter as i32),
            (2, SceneActionType::Enter as i32)
        ]
    );
    assert_eq!(h.scene.actor_snapshot(&f.peers[0]), Some(before));
    h.tick(5300);
    assert!(events(&mut f._rx[2]).is_empty());
}

#[test]
fn late_loading_cannot_take_over_an_existing_native_party() {
    let f = Fixture::new(3);
    let mut h = f.service.inner.lock().unwrap();
    let room = create(&mut h, 1, 2, 25., 10);
    h.dispatch(2, Command::Join { room }, 11).unwrap();
    for uid in [1, 2] {
        h.dispatch(uid, Command::Ready { room, on: true }, 20)
            .unwrap()
    }
    h.dispatch(1, Command::Loaded { room, round: 1 }, 21)
        .unwrap();
    let other = &f.peers[1];
    h.scene.set_round_room(other, 74);
    assert!(h
        .dispatch(2, Command::Loaded { room, round: 1 }, 22)
        .is_err());
    assert!(!h.scene.enter_deck(
        other,
        BOOT | room,
        1,
        h.clients[&2].consent,
        &h.rooms[&room].plaza
    ));
    assert_eq!(other.room_team(), 74);
    assert!(!other.deck_active.load(Ordering::Acquire));
    h.scene.set_round_room(other, 0);
    assert!(h
        .dispatch(2, Command::Loaded { room, round: 1 }, 20 + LOADING)
        .is_err());
    h.tick(20 + LOADING);
    drop(h);
    f.returned();
}

#[test]
fn alias_labels_never_fall_back_to_login_snapshots() {
    let f = Fixture::new(4);
    let mut hidden = f.peers[0].clone();
    Arc::make_mut(&mut hidden.player).slot = "ofp_0123456789abcdef0123456789abcdef".into();
    for text in [
        "",
        " ",
        "<color>",
        "ofp_test",
        "队长456789abcdef",
        "bad\n",
        "ofr_name",
    ] {
        assert!(
            transport::display_name(&hidden, Some(text.into())).is_none(),
            "{text:?}"
        );
    }
    assert!(transport::display_name(&hidden, None).is_none());
    let mut h = f.service.inner.lock().unwrap();
    h.clients.get_mut(&2).unwrap().name = transport::display_name(&f.peers[1], Some("青柠".into()));
    let room = create(&mut h, 1, 2, 25., 10);
    h.dispatch(2, Command::Join { room }, 11).unwrap();
    h.tick(50);
    let mine = f.snapshot(2);
    assert_eq!(mine["team"][0]["name"], "队员一");
    assert_eq!(mine["team"][1]["name"], "青柠");
    assert_eq!(f.snapshot(3)["beacons"][0]["host"], "队员一");
    for uid in 1..=4 {
        let mut v = f.snapshot(uid);
        if uid <= 2 {
            for (index, seat) in v["team"].as_array_mut().unwrap().iter_mut().enumerate() {
                let seat = seat.as_object_mut().unwrap();
                assert_eq!(seat.remove("uid"), Some(json!(index + 1)));
                assert_eq!(seat.remove("hero"), Some(json!(101001)));
            }
        }
        let json = v.to_string();
        assert!(!json.contains("deck1") && !json.contains("deck2"));
        assert!(!json.contains("uid") && !json.contains("hero"));
    }
    drop(h);
    let report = f.service.report().to_string();
    assert!(!report.contains("uid") && !report.contains("hero") && !report.contains("青柠"));
}

#[test]
fn remapped_player_matches_native_scene_ids_without_translating_the_hero() {
    const WIRE: Id = 3_800_000_012;
    const LABEL: Id = 3_900_000_014;
    const HERO: Id = 101001;
    crate::identities::with_test_aliases(
        &[
            (1, WIRE, LABEL),
            (2, 2, LABEL + 1),
            // Character IDs are a separate namespace even if a DB key collides.
            (HERO, WIRE + 1, LABEL + 2),
        ],
        || {
            let mut f = Fixture::new(4);
            let packet = std::iter::from_fn(|| f._rx[1].try_recv().ok())
                .find(|p| p.msg_id == 1016)
                .unwrap();
            let native = crate::proto::SceneDataNotice::decode(packet.body)
                .unwrap()
                .data
                .unwrap();
            let actor = native.players.iter().find(|p| p.player_id == WIRE).unwrap();
            let leader = actor.team.as_ref().unwrap().char1.as_ref().unwrap().char_id;
            assert_eq!(leader, HERO);
            let mut h = f.service.inner.lock().unwrap();
            let room = create(&mut h, 1, 2, 25., 10);
            h.dispatch(2, Command::Join { room }, 11).unwrap();
            h.tick(12);
            let compare = || {
                for viewer in [1, 2] {
                    let data = f.snapshot(viewer);
                    assert_eq!(data["team"][0]["uid"], actor.player_id);
                    assert_eq!(data["team"][0]["hero"], leader);
                    assert_eq!(data["team"][1]["uid"], 2);
                    assert!(!data.to_string().contains(&LABEL.to_string()));
                }
                assert!(!f.snapshot(3).to_string().contains(&WIRE.to_string()));
            };
            compare();
            load(&mut h, room, &[1, 2], 20);
            compare();
            assert_eq!(h.rooms[&room].seats[0].uid, 1);
            h.dispatch(1, Command::Leave { room }, 3100).unwrap();
        },
    );
    assert_eq!(crate::identities::wire_id(1), 1);
}

#[test]
fn room_leaders_follow_native_catalogues_and_recruitment_changes() {
    use crate::profile::roster::{EXPLORER, EXPLORER_FALLBACK};
    let f = Fixture::with_versions(
        5,
        |_| 1,
        |uid| match uid {
            1 => "5099-03-01-06-20-13",
            2 => "5000-01-01-00-00-00",
            _ => "",
        },
    );
    let mut h = f.service.inner.lock().unwrap();
    let scene = h.scene.clone();
    let change = |index: usize, first: u32, second: u32| {
        scene
            .update_actor(&f.peers[index], SceneActionType::UpdateTeam as i32, |v| {
                let team = v.team.as_mut().unwrap();
                team.char1.as_mut().unwrap().char_id = first;
                team.char2 = (second != 0).then(|| crate::proto::SceneCharacter {
                    char_id: second,
                    ..Default::default()
                });
            })
            .unwrap();
    };
    change(0, EXPLORER, EXPLORER_FALLBACK);
    change(1, 102004, 102002);
    let room = create(&mut h, 1, 4, 25., 10);
    for uid in 2..=4 {
        h.dispatch(uid, Command::Join { room }, 11).unwrap();
    }
    let compare = || {
        for uid in 1..=4 {
            let frame = f.snapshot(uid);
            let members = &frame["team"];
            assert_eq!(
                members[0]["hero"],
                if uid == 1 {
                    EXPLORER
                } else {
                    EXPLORER_FALLBACK
                }
            );
            // The first retail donor is already used by slot 2, so the
            // original public actor projection picks the second donor.
            assert_eq!(members[1]["hero"], if uid <= 2 { 102004 } else { 102001 });
            assert_eq!(members[frame["me"].as_u64().unwrap() as usize]["uid"], uid);
        }
        let observer = f.snapshot(5).to_string();
        assert!(
            !observer.contains("hero") && !observer.contains("uid") && !observer.contains("team")
        );
    };
    h.tick(50);
    compare();
    assert_eq!(f.snapshot(5)["beacons"].as_array().unwrap().len(), 1);
    change(2, 202001, 0);
    h.tick(500);
    assert_eq!(f.snapshot(2)["team"][2]["hero"], 202001);
    change(2, 202002, 0);
    load(&mut h, room, &[1, 2, 3, 4], 510);
    compare();
    assert_eq!(f.snapshot(2)["team"][2]["hero"], 202002);
    assert!(f.snapshot(5)["beacons"].as_array().unwrap().is_empty());
    let id = h.clients[&3].id;
    h.detach(3, id, 3600);
    h.tick(3640);
    assert_eq!(f.snapshot(2)["team"][2]["hero"], 202002);
    h.dispatch(1, Command::Leave { room }, 3650).unwrap();
    h.tick(3680);
    for uid in [1, 2, 4, 5] {
        assert!(f.snapshot(uid).get("team").is_none());
    }
}

#[test]
fn full_service_keeps_rooms_separate_and_releases_every_seat() {
    for together in [false, true] {
        let mut f = Fixture::channels(CONNECTION_CAP as u32, |uid| {
            if together {
                1
            } else {
                (uid - 1) / 6 + 1
            }
        });
        for out in &mut f._rx {
            events(out);
        }
        let opts = Options {
            limit: ROOM_CAP,
            ..Default::default()
        };
        assert!(f.service.configure(1, opts));
        let mut h = f.service.inner.lock().unwrap();
        for n in 0..ROOM_CAP as u32 {
            let leader = n * 6 + 1;
            let room = create(&mut h, leader, 4, 25., 10);
            for uid in leader + 1..leader + 4 {
                h.dispatch(uid, Command::Join { room }, 11).unwrap();
            }
            for uid in leader..leader + 4 {
                h.dispatch(uid, Command::Ready { room, on: true }, 20)
                    .unwrap();
            }
            for uid in leader..leader + 4 {
                h.dispatch(uid, Command::Loaded { room, round: 1 }, 40)
                    .unwrap();
            }
        }
        h.tick(3040);
        assert_eq!(
            (h.clients.len(), h.rooms.len(), h.roster.len()),
            (192, 32, 128)
        );
        let mut ticks = vec![];
        for i in 1..=90 {
            let now = 3040 + u64::from(i) * 1000 / 30;
            for n in 0..ROOM_CAP as u32 {
                let leader = n * 6 + 1;
                let room = h.roster[&leader];
                for uid in leader..leader + 4 {
                    let data = Input {
                        x: if uid % 2 == 0 { -1. } else { 1. },
                        ..cmd(i, if i == 1 { 0 } else { FIRING })
                    };
                    h.dispatch(uid, Command::Input { room, data }, now).unwrap();
                }
            }
            let start = Instant::now();
            h.tick(now);
            ticks.push(start.elapsed().as_micros());
        }
        ticks.sort_unstable();
        eprintln!(
        "32x4 combat, 64 in plaza, same channel {together}, tick median {} us p95 {} us max {} us",
        ticks[45], ticks[85], ticks[89]
    );
        for uid in 1..=CONNECTION_CAP as u32 {
            let v = f.snapshot(uid);
            assert!(f.sub[(uid - 1) as usize].borrow().bytes.len() < 32768);
            let seat = (uid - 1) % 6;
            if seat < 4 {
                assert_eq!(v["room"], h.roster[&uid]);
                assert_eq!(v["me"], seat);
                assert_eq!(v["actors"].as_array().unwrap().len(), 4);
                assert!(v["actors"][seat as usize]["ack"].as_u64().unwrap() >= 89);
            } else {
                assert_eq!(v["room"], 0);
                assert_eq!(v["beacons"], json!([]));
            }
        }
        drop(h);
        assert!(f.service.configure(2, Options { mode: 0, ..opts }));
        f.returned();
        f.service.inner.lock().unwrap().tick(6100);
        for uid in 1..=CONNECTION_CAP as u32 {
            let v = f.snapshot(uid);
            assert_eq!(v["mode"], 0);
            assert_eq!(v["room"], 0);
            assert!(f.peers[(uid - 1) as usize].mod_session_active());
            if (uid - 1) % 6 >= 4 {
                let mut got = events(&mut f._rx[(uid - 1) as usize]);
                got.sort_unstable();
                let expected = (1..=CONNECTION_CAP as u32)
                    .filter(|&id| (id - 1) % 6 < 4 && (together || (uid - 1) / 6 == (id - 1) / 6))
                    .flat_map(|id| {
                        [
                            (id, SceneActionType::Enter as i32),
                            (id, SceneActionType::Leave as i32),
                        ]
                    })
                    .collect::<Vec<_>>();
                assert_eq!(got, expected);
            }
        }
    }
}

#[test]
fn logout_ack_releases_the_other_player_without_a_public_ghost() {
    let mut f = Fixture::new(4);
    f.playing();
    events(&mut f._rx[2]);
    let p = &f.peers[0];
    p.send(1010, 97, Default::default()).unwrap();
    f.service.logout(p);
    let scene = f.service.inner.lock().unwrap().scene.clone();
    p.disconnect();
    scene.leave(p);
    f.returned();
    assert_eq!(
        events(&mut f._rx[2]),
        vec![(2, SceneActionType::Enter as i32)]
    );
    let mut replies = vec![];
    while let Ok(frame) = f._rx[0].try_recv() {
        if frame.msg_id == 1010 {
            replies.push(frame.packet_id)
        }
    }
    assert_eq!(replies, vec![97]);
}

#[test]
fn channel_change_retires_a_stale_link_before_its_next_poll() {
    let mut f = Fixture::new(3);
    let mut h = f.service.inner.lock().unwrap();
    let room = create(&mut h, 1, 2, 25., 10);
    h.dispatch(2, Command::Join { room }, 11).unwrap();
    let old = h.clients[&1].id;
    let consent = h.clients[&1].consent;
    let peer = &f.peers[0];
    h.scene
        .transfer_selected(peer, 27, (9999, 2), 1, 0)
        .unwrap();
    let (tx, rx) = watch::channel(Arc::default());
    let new = h.attach(peer.clone(), consent, tx, 12).unwrap();
    f.sub[0] = rx;
    h.dispatch(
        1,
        Command::Hello {
            v: 1,
            hash: map::fingerprint().into(),
        },
        13,
    )
    .unwrap();
    h.detach(1, old, 14);
    h.tick(15);
    assert!(h.current(1, new));
    assert_eq!(h.rooms[&room].seats[0].uid, 2);
    assert_eq!(f.snapshot(1)["room"], 0);
    assert_eq!(f.snapshot(1)["beacons"], json!([]));
}

#[test]
fn concurrent_join_fills_one_free_seat_only() {
    let f = Fixture::new(5);
    let service = &f.service;
    let room = create(&mut service.inner.lock().unwrap(), 1, 2, 25., 10);
    let gate = &std::sync::Barrier::new(3);
    let won = std::thread::scope(|scope| {
        let attempts = (2..=4)
            .map(|uid| {
                scope.spawn(move || {
                    gate.wait();
                    service
                        .inner
                        .lock()
                        .unwrap()
                        .dispatch(uid, Command::Join { room }, 20)
                        .is_ok()
                })
            })
            .collect::<Vec<_>>();
        attempts
            .into_iter()
            .map(|j| j.join().unwrap())
            .filter(|v| *v)
            .count()
    });
    let h = service.inner.lock().unwrap();
    assert_eq!((won, h.roster.len(), h.rooms[&room].seats.len()), (1, 2, 2));
}

#[test]
fn revoking_a_vote_before_last_confirmation_stops_both_possible_starts() {
    for next_round in [false, true] {
        let f = Fixture::new(3);
        let mut h = f.service.inner.lock().unwrap();
        let room = create(&mut h, 1, 2, 25., 10);
        h.dispatch(2, Command::Join { room }, 11).unwrap();
        let command = if next_round {
            load(&mut h, room, &[1, 2], 20);
            h.rooms
                .get_mut(&room)
                .unwrap()
                .game
                .as_mut()
                .unwrap()
                .scores = [7, 0];
            h.tick(3100);
            h.dispatch(1, Command::Again { room, round: 1 }, 3110)
                .unwrap();
            Command::Again { room, round: 1 }
        } else {
            for uid in [1, 2] {
                h.dispatch(uid, Command::Ready { room, on: true }, 20)
                    .unwrap()
            }
            h.dispatch(1, Command::Loaded { room, round: 1 }, 30)
                .unwrap();
            Command::Loaded { room, round: 1 }
        };
        h.scene.mod_consent(&f.peers[0], 0).unwrap();
        h.dispatch(2, command, 3120).unwrap();
        drop(h);
        f.returned();
    }
}

#[test]
fn drain_closes_recruitment_allows_finish_and_disables_rematch() {
    let f = Fixture::new(5);
    let room = f.playing();
    create(&mut f.service.inner.lock().unwrap(), 3, 2, 25., 3500);
    assert!(f.service.configure(
        1,
        Options {
            mode: 2,
            ..Default::default()
        }
    ));
    let mut h = f.service.inner.lock().unwrap();
    assert_eq!((h.rooms.len(), h.roster.len()), (1, 2));
    let b = h.rooms.get_mut(&room).unwrap().game.as_mut().unwrap();
    b.scores = [6, 1];
    let end = b.end;
    h.tick(end);
    assert_eq!(h.rooms[&room].phase, Phase::Result);
    assert_eq!(h.stats.completed, 1);
    assert!(h
        .dispatch(1, Command::Again { room, round: 1 }, end + 1)
        .is_err());
    assert!(h
        .dispatch(
            4,
            Command::Create {
                size: 2,
                x: 25.,
                z: 10.4
            },
            end + 2
        )
        .is_err());
    for uid in 1..=4 {
        assert_eq!(f.snapshot(uid)["mode"], 2)
    }
    h.tick(end + RESULTS);
    drop(h);
    f.returned();
}

#[test]
fn snapshot_headers_and_skipped_frame_metrics_are_per_connection() {
    let f = Fixture::new(3);
    let room = f.playing();
    let mut h = f.service.inner.lock().unwrap();
    let held = f.sub[0].borrow().clone();
    held.taken.store(true, Ordering::Release);
    h.reject(1, "带有引号 \" 和斜线 \\ 的提示");
    h.rooms.get_mut(&room).unwrap().seats[0].name = Some("昵称 \"\\ 花".into());
    h.clients.get_mut(&2).unwrap().due = 0;
    h.tick(3050);
    let a = f.snapshot(1);
    let b = f.snapshot(2);
    assert_eq!(a["actors"], b["actors"]);
    assert_eq!(a["team"], b["team"]);
    assert_eq!(a["team"][0]["name"], "昵称 \"\\ 花");
    assert_eq!(a["note"], "带有引号 \" 和斜线 \\ 的提示");
    assert_eq!(b["note"], "");
    assert_eq!(a["event"], 1);
    assert_eq!(b["event"], 0);
    assert_eq!(a["me"], 0);
    assert_eq!(b["me"], 1);
    assert_eq!(h.stats.replaced, 1);
}
