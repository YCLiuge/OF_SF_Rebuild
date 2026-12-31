//! Pure, monotonic match simulation. No inventory, quest, scene or socket calls.
use super::map::{self, map, V};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

pub(super) const FIRING: u8 = 1;
pub(super) const AIM: u8 = 2;
pub(super) const RUN: u8 = 4;
pub(super) const RELOAD: u8 = 8;
pub(super) const PAUSED: u8 = 16;
const DEADMAN: u64 = 220;
const ASSIST: u64 = 6000;
pub(super) const MAX: usize = 4;

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Input {
    pub round: u32,
    pub life: u32,
    pub seq: u32,
    pub echo: u64,
    pub x: f32,
    pub z: f32,
    pub yaw: f32,
    pub pitch: f32,
    pub keys: u8,
    pub weapon: u8,
}
impl Input {
    pub fn valid(self) -> bool {
        self.seq > 0
            && self.keys < 32
            && self.weapon < 2
            && self.x.abs() <= 1.001
            && self.z.abs() <= 1.001
            && self.yaw.abs() <= 360.01
            && self.pitch.abs() <= 75.01
    }
}
#[derive(Clone, Copy, Serialize, Debug, Default)]
pub(super) struct Shot {
    pub n: u32,
    pub at: u64,
    pub to: [f32; 3],
    pub damage: u32,
    pub head: bool,
    pub down: bool,
    pub stop: bool,
}
#[derive(Serialize)]
pub(super) struct State {
    pub slot: usize,
    pub side: usize,
    pub hp: u32,
    pub life: u32,
    pub ack: u32,
    pub x: f32,
    pub z: f32,
    pub yaw: f32,
    pub pitch: f32,
    pub shield: u64,
    pub revive: u64,
    pub ammo: u32,
    pub gun: usize,
    pub reload: u64,
    pub lift: u64,
    pub kills: u32,
    pub assists: u32,
    pub deaths: u32,
    pub moving: bool,
    pub sprint: bool,
    pub aim: bool,
    pub linked: bool,
    pub shot: Shot,
}

#[derive(Clone, Copy, Default)]
struct Past {
    at: u64,
    pos: V,
    life: u32,
}
#[derive(Clone, Copy)]
struct Press {
    yaw: f32,
    pitch: f32,
    ads: bool,
    at: u64,
    rewind: u64,
}
pub(super) struct Fighter {
    pub side: usize,
    pub pos: V,
    pub hp: u32,
    pub life: u32,
    pub linked: bool,
    pub respawn: u64,
    pub protect: u64,
    pub score: [u32; 3],
    pub shot: Shot,
    history: VecDeque<Past>,
    tagged: [Option<u64>; MAX],
    last: u64,
    ack: u32,
    command: Input,
    lag: u64,
    rewind: u64,
    mag: [u32; 2],
    gun: usize,
    reload: u64,
    delay: u64,
    lift: u64,
    sprint: bool,
    moving: bool,
    press: Option<Press>,
    released: bool,
}
impl Fighter {
    fn new(side: usize) -> Self {
        Self {
            side,
            pos: V::default(),
            hp: 0,
            life: 0,
            linked: true,
            respawn: 0,
            protect: 0,
            score: [0; 3],
            shot: Shot::default(),
            history: VecDeque::with_capacity(10),
            tagged: [None; MAX],
            last: 0,
            ack: 0,
            command: Input::default(),
            lag: 120,
            rewind: 0,
            mag: [30, 9],
            gun: 0,
            reload: 0,
            delay: 0,
            lift: 0,
            sprint: false,
            moving: false,
            press: None,
            released: false,
        }
    }
    fn deploy(&mut self, pos: V, angle: f32, now: u64) {
        self.pos = pos;
        self.hp = 100;
        self.life += 1;
        self.tagged = [None; MAX];
        self.protect = now + 2000;
        self.respawn = 0;
        self.mag = map().weapons.map(|w| w[0]);
        self.delay = 0;
        self.lift = 0;
        self.reload = 0;
        self.history.clear();
        self.neutral();
        self.command.yaw = angle;
        self.command.pitch = 0.;
    }
    fn neutral(&mut self) {
        self.command.keys = 0;
        self.command.x = 0.;
        self.command.z = 0.;
        self.moving = false;
        self.sprint = false;
        self.released = false;
        self.press = None;
    }
    pub fn link(&mut self, up: bool) {
        self.neutral();
        self.linked = up;
        self.last = 0;
    }
    fn feed(&mut self, c: Input, now: u64) {
        if !self.linked || self.hp == 0 || c.life != self.life || c.seq <= self.ack || !c.valid() {
            return;
        }
        self.ack = c.seq;
        if self.last != 0 && now.saturating_sub(self.last) > DEADMAN {
            self.neutral()
        }
        self.last = now;
        let age = now.saturating_sub(c.echo);
        if c.echo > 0 && c.echo <= now && age <= 2000 {
            self.lag = (self.lag + 1).min(age.clamp(2, 240));
            self.rewind = (self.lag / 2 + 33).min(age).min(120);
        } else {
            self.rewind = 0
        }
        if c.keys & PAUSED != 0 {
            self.neutral();
            return;
        }
        let was = self.command.keys;
        self.command = c;
        if self.gun != c.weapon as usize {
            self.gun = c.weapon as usize;
            self.lift = now + 320;
            self.reload = 0;
            self.press = None;
            self.released = false;
        }
        if c.keys & RELOAD != 0 && was & RELOAD == 0 {
            self.start_reload(now)
        }
        if c.keys & FIRING == 0 {
            self.released = true;
        } else if was & FIRING == 0
            && self.released
            && self.reload == 0
            && now >= self.lift
            && now >= self.delay
        {
            if self.sprint {
                self.lift = now + 145;
                self.sprint = false;
            } else {
                self.press = Some(self.intent(now));
            }
        }
    }
    fn intent(&self, now: u64) -> Press {
        Press {
            yaw: self.command.yaw,
            pitch: self.command.pitch,
            ads: self.command.keys & AIM != 0,
            at: now,
            rewind: self.rewind,
        }
    }
    fn start_reload(&mut self, now: u64) {
        let stats = map().weapons[self.gun];
        if self.reload == 0 && self.mag[self.gun] < stats[0] {
            self.reload = now + u64::from(stats[2]);
            self.press = None;
            self.released = false;
        }
    }
    fn advance(&mut self, now: u64, dt: f32) -> Option<Press> {
        if self.hp == 0 {
            return None;
        }
        if !self.linked || now.saturating_sub(self.last) > DEADMAN {
            self.neutral()
        }
        let c = self.command;
        if self.reload != 0 && self.reload <= now {
            self.mag[self.gun] = map().weapons[self.gun][0];
            self.reload = 0;
            self.released = c.keys & FIRING == 0;
        }
        self.moving = c.x.abs() + c.z.abs() > 0.01;
        let run = self.moving
            && c.keys & (RUN | AIM | FIRING) == RUN
            && self.reload == 0
            && self.press.is_none();
        if self.sprint && !run {
            self.lift = self.lift.max(now + 145)
        }
        self.sprint = run;
        let speed = if run {
            map().sprint
        } else if c.keys & AIM != 0 {
            map().ads
        } else {
            map().walk
        };
        if c.x != 0. || c.z != 0. {
            self.pos = map::walk(self.pos, c.yaw, c.x, c.z, speed * dt);
        }
        self.history.push_back(Past {
            at: now,
            pos: self.pos,
            life: self.life,
        });
        if self.history.len() > 9 {
            self.history.pop_front();
        }
        if self.mag[self.gun] == 0 {
            self.start_reload(now)
        }
        let edge = self.press.take().filter(|s| now.saturating_sub(s.at) < 100);
        if self.reload != 0
            || self.sprint
            || now < self.lift
            || now < self.delay
            || self.mag[self.gun] == 0
        {
            return None;
        }
        let fire = edge.or_else(|| {
            (self.gun == 0 && self.released && c.keys & FIRING != 0).then(|| self.intent(now))
        })?;
        self.mag[self.gun] -= 1;
        self.delay = now + u64::from(map().weapons[self.gun][1]);
        self.protect = 0;
        if self.mag[self.gun] == 0 {
            self.start_reload(now)
        }
        Some(fire)
    }
    fn at(&self, ms: u64) -> V {
        let mut later = Past {
            at: u64::MAX,
            pos: self.pos,
            life: self.life,
        };
        for p in self.history.iter().rev() {
            if p.life != self.life {
                break;
            }
            if p.at <= ms {
                if later.at == u64::MAX {
                    return p.pos;
                }
                let a = (ms - p.at) as f32 / (later.at - p.at).max(1) as f32;
                return p.pos.add(later.pos.sub(p.pos).mul(a));
            }
            later = *p;
        }
        later.pos
    }
    pub fn view(&self, slot: usize, now: u64) -> State {
        State {
            slot,
            side: self.side,
            hp: self.hp,
            life: self.life,
            ack: self.ack,
            x: self.pos.0,
            z: self.pos.2,
            yaw: self.command.yaw,
            pitch: self.command.pitch,
            shield: self.protect.saturating_sub(now),
            revive: self.respawn.saturating_sub(now),
            ammo: self.mag[self.gun],
            gun: self.gun,
            reload: self.reload.saturating_sub(now),
            lift: self.lift.saturating_sub(now),
            kills: self.score[0],
            assists: self.score[1],
            deaths: self.score[2],
            moving: self.moving,
            sprint: self.sprint,
            aim: self.command.keys & AIM != 0,
            linked: self.linked,
            shot: self.shot,
        }
    }
}
pub(super) struct Battle {
    pub fighters: Vec<Fighter>,
    pub round: u32,
    pub scores: [u32; 2],
    pub goal: u32,
    pub overtime: bool,
    pub end: u64,
    last: u64,
}
impl Battle {
    pub fn start(sides: &[usize], round: u32, now: u64) -> Self {
        let mut fighters = Vec::new();
        let mut bases = [0; 2];
        for &side in sides {
            let mut f = Fighter::new(side);
            let sign = if side == (round as usize - 1) % 2 {
                1.
            } else {
                -1.
            };
            let [x, z] = map().spawn[bases[side]];
            bases[side] += 1;
            f.deploy(
                V(x * sign, 0., z * sign),
                if sign > 0. { 0. } else { 180. },
                now,
            );
            fighters.push(f);
        }
        Self {
            fighters,
            round,
            scores: [0, 0],
            goal: if sides.len() == 2 { 7 } else { 15 },
            overtime: false,
            end: now + 300000,
            last: now,
        }
    }
    pub fn input(&mut self, i: usize, data: Input, now: u64) {
        if self.round == data.round && now < self.end {
            self.fighters[i].feed(data, now)
        }
    }
    fn spawn(&mut self, i: usize, now: u64) {
        let side = self.fighters[i].side;
        let sign = if side == (self.round as usize - 1) % 2 {
            1.
        } else {
            -1.
        };
        let mut best = (f32::NEG_INFINITY, V::default());
        for &[x, z] in &map().spawn {
            let loc = V(x * sign, 0., z * sign);
            let mut margin = 100.;
            for other in self.fighters.iter().filter(|f| f.hp > 0) {
                let dist = loc.sub(other.pos).len();
                let exposed =
                    other.side != side && map::clear(loc.high(1.55), other.pos.high(1.55));
                margin = f32::min(
                    margin,
                    if dist < 1. {
                        -200.
                    } else if other.side == side {
                        90.
                    } else {
                        dist - if exposed { 75. } else { 0. }
                    },
                );
            }
            if margin > best.0 {
                best = (margin, loc)
            }
        }
        self.fighters[i].deploy(best.1, if sign > 0. { 0. } else { 180. }, now);
    }
    pub fn step(&mut self, now: u64) -> bool {
        if now >= self.end {
            return self.finish(now);
        }
        let dt = (now.saturating_sub(self.last).min(68) as f32) * 0.001;
        self.last = now;
        let mut fire = [None; MAX];
        for (i, shot) in fire.iter_mut().enumerate().take(self.fighters.len()) {
            let f = &self.fighters[i];
            if f.hp == 0 && f.linked && f.respawn <= now {
                self.spawn(i, now)
            }
            *shot = self.fighters[i].advance(now, dt);
        }
        // Capture every ray before assigning damage, including simultaneous
        // return fire. A teammate or invulnerable player can still block it.
        let mut impacts = [None; MAX];
        for (i, request) in fire.into_iter().enumerate() {
            let Some(press) = request else { continue };
            let mut bodies = [(0, V::default()); MAX];
            let mut len = 0;
            for (j, b) in self.fighters.iter().enumerate() {
                if i != j && b.hp > 0 {
                    bodies[len] = (j, b.at(now.saturating_sub(press.rewind)));
                    len += 1;
                }
            }
            let f = &mut self.fighters[i];
            let ray = map::shoot(f.pos, press.yaw, press.pitch, press.ads, &bodies[..len]);
            f.shot = Shot {
                n: f.shot.n + 1,
                at: now,
                to: ray.point.packed(),
                stop: ray.blocked,
                ..Default::default()
            };
            impacts[i] = ray.hit;
        }
        for (i, hit) in impacts.into_iter().enumerate() {
            let Some((j, head)) = hit else { continue };
            let (side, weapon) = (self.fighters[i].side, self.fighters[i].gun);
            let b = &mut self.fighters[j];
            if b.side == side || b.hp == 0 || b.protect > now {
                continue;
            }
            let damage = b.hp.min(map().weapons[weapon][3 + usize::from(head)]);
            b.hp -= damage;
            b.tagged[i] = Some(now);
            let down = b.hp == 0;
            if down {
                b.respawn = now + 3000;
                b.score[2] += 1;
                b.neutral();
                b.reload = 0;
                let tags = b.tagged;
                for (k, t) in tags.iter().enumerate() {
                    if k != i && t.is_some_and(|at| now - at <= ASSIST) {
                        self.fighters[k].score[1] += 1
                    }
                }
                self.fighters[i].score[0] += 1;
                self.scores[side] += 1;
            }
            let shot = &mut self.fighters[i].shot;
            shot.head = head;
            shot.damage = damage;
            shot.down = down;
        }
        self.finish(now)
    }
    fn finish(&mut self, now: u64) -> bool {
        if self.scores[0] != self.scores[1] {
            self.overtime
                || self.scores.iter().any(|&points| points >= self.goal)
                || now >= self.end
        } else if self.overtime {
            now >= self.end
        } else {
            if now >= self.end || self.scores[0] >= self.goal {
                self.overtime = true;
                self.end = now + 30000
            }
            false
        }
    }
}
