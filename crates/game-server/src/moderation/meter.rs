use super::{
    config::{chat, Class, CONSECUTIVE},
    muted,
    reports::{self, Evidence},
};
use crate::network::Peer;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};
use tokio::time::{Duration, Instant};
use Class::*;

const REPORT_INTERVAL: Duration = Duration::from_secs(30);
const MIN_INPUTS_FOR_DISCONNECT: u32 = 10;

#[cfg(test)]
mod tests;

#[derive(Default)]
struct Rate {
    policy: u64,
    start: Option<Instant>,
    count: u32,
    consecutive: u32,
    samples: u32,
    extreme: bool,
    reported: Option<Instant>,
    peak: u32,
}

impl Rate {
    fn observe(
        &mut self,
        now: Instant,
        rule: super::config::Rule,
        width: u32,
        n: u32,
    ) -> (bool, bool) {
        if self.policy != rule.word {
            *self = Self {
                policy: rule.word,
                ..Default::default()
            };
        }
        if rule.warn == 0 || n == 0 {
            return (false, false);
        }
        let start = *self.start.get_or_insert(now);
        let step = now.saturating_duration_since(start).as_millis() / u128::from(width);
        if step > 0 {
            if step > 1 || !self.extreme {
                self.consecutive = 0;
            }
            self.start = Some(start + Duration::from_millis(step as u64 * u64::from(width)));
            self.count = 0;
            self.samples = 0;
            self.extreme = false;
        }
        self.samples = self.samples.saturating_add(1);
        self.count = self.count.saturating_add(n);
        // A single recorder may contain a batch of many commands. At least
        // ten distinct inputs are needed for an extreme window.
        let crossed = !self.extreme
            && rule.kick > 0
            && self.count >= rule.kick
            && self.samples >= MIN_INPUTS_FOR_DISCONNECT;
        if crossed {
            self.extreme = true;
            self.consecutive = self.consecutive.saturating_add(1);
        }
        // Admission meters survive a reconnect. Do not carry a denial into a
        // new, quiet window, even after several consecutive extreme ones.
        let kick = self.extreme && self.consecutive >= CONSECUTIVE;
        // A rising peak can update the inbox before the next sample. A stable
        // high rate never enqueues an event per request.
        let report = (crossed && self.consecutive <= CONSECUTIVE)
            || self.count >= rule.warn
                && (self.count >= self.peak.saturating_mul(2)
                    || self
                        .reported
                        .is_none_or(|last| now.duration_since(last) >= REPORT_INTERVAL));
        if report {
            self.reported = Some(now);
            self.peak = self.count;
        }
        (report, kick)
    }

    fn sample(&mut self, uid: u32, packet: u32, now: Instant, class: Class, n: u32) -> bool {
        let limits = class.limits();
        let (report, kick) = self.observe(now, class.rule(), limits.window_ms, n);
        if report {
            reports::offer(Evidence::new(
                uid,
                limits.name,
                packet,
                self.count,
                limits.window_ms as i32,
                kick,
            ));
        }
        kick
    }
}

// Successful account login and authenticated game entry use independent counters.
// Only an explicit logout counts. A lost heartbeat is not player activity.
#[derive(Default)]
struct Connections {
    api: Rate,
    game: Rate,
    exit: Rate,
    touched: Option<Instant>,
}
type Accounts = Mutex<HashMap<u32, Connections>>;
static SESSIONS: LazyLock<[Accounts; 64]> =
    LazyLock::new(|| std::array::from_fn(|_| Mutex::default()));
pub(crate) fn admission(uid: u32, packet: u32) -> bool {
    let mut state = SESSIONS[uid as usize % SESSIONS.len()]
        .lock()
        .expect("login counters");
    if state.len() >= 2048 && !state.contains_key(&uid) {
        // The observation budget never denies admission to an unrelated user.
        return true;
    }
    let now = Instant::now();
    let record = state.entry(uid).or_default();
    record.touched = Some(now);
    let (meter, class) = match packet {
        1009 => (&mut record.exit, Logout),
        1001 => (&mut record.game, Login),
        _ => (&mut record.api, Login),
    };
    !meter.sample(uid, packet, now, class, 1)
}
pub(super) fn expire_logins() {
    let now = Instant::now();
    for group in SESSIONS.iter() {
        group.lock().expect("login counters").retain(|_, v| {
            v.touched
                .is_some_and(|at| now.saturating_duration_since(at) < Duration::from_secs(90))
        });
    }
}

// The ordinary packet path is local to the authenticated socket. No database,
// allocation or shared mutex on heartbeat, movement or ordinary RPCs.
#[derive(Default)]
pub(crate) struct Ingress {
    movement: Rate,
    chat: Rate,
    requests: Rate,
}
impl Ingress {
    pub(crate) fn disconnect(&mut self, uid: u32, packet: u32, now: Instant) -> bool {
        match packet {
            1009 => false,
            1933 => self.chat.sample(uid, packet, now, Chat, 1),
            1007 | 1203 | 2501 | 2673 => self.movement.sample(uid, packet, now, Movement, 1),
            // Gesture receipt replays must not count as fresh fireworks.
            1911 | 1919 | 1967 | 1977 | 1999 => false,
            _ => self.requests.sample(uid, packet, now, Requests, 1),
        }
    }
}

#[derive(Default)]
struct Burst {
    start: Option<Instant>,
    count: u32,
}
impl Burst {
    fn allow(&mut self, now: Instant, capacity: u32) -> bool {
        if self
            .start
            .is_none_or(|start| now.duration_since(start) >= Duration::from_secs(1))
        {
            self.start = Some(now);
            self.count = 0;
        }
        self.count = self.count.saturating_add(1);
        self.count <= capacity
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    Speed,
    Repeat,
}
#[derive(Default)]
struct Relay {
    rate: Rate,
    public: Option<(Instant, Option<[u8; 32]>, u8)>,
    private: Option<Instant>,
}
impl Relay {
    fn allow(
        &mut self,
        now: Instant,
        hash: Option<[u8; 32]>,
        private: bool,
    ) -> Result<(), Refusal> {
        let cfg = chat();
        if private {
            if self.private.is_some_and(|t| {
                now.duration_since(t) < Duration::from_millis(cfg.private_ms.into())
            }) {
                return Err(Refusal::Speed);
            }
            self.private = Some(now);
            return Ok(());
        }
        let mut run = 1;
        if let Some((sent, prev, count)) = self.public {
            let elapsed = now.duration_since(sent);
            if elapsed < Duration::from_millis(cfg.nearby_ms.into()) {
                return Err(Refusal::Speed);
            }
            if hash.is_some()
                && hash == prev
                && elapsed < Duration::from_secs(cfg.repeat_seconds.into())
            {
                if u32::from(count) >= cfg.repeat_max {
                    return Err(Refusal::Repeat);
                }
                run = count + 1;
            }
        }
        self.public = Some((now, hash, run));
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct SessionGuard {
    repeat: Mutex<Rate>,
    relay: Mutex<Relay>,
    sdk: Mutex<Rate>,
    burst: Mutex<Burst>,
    skills: Mutex<Rate>,
    actions: Mutex<Rate>,
    fireworks: Mutex<Rate>,
}
impl SessionGuard {
    pub(crate) fn action(&self, peer: &Peer, packet: u32, firework: bool) -> bool {
        let (gate, class) = if firework {
            (&self.fireworks, Fireworks)
        } else {
            (&self.actions, Actions)
        };
        let kick = gate.lock().expect("action meter").sample(
            peer.player.uid,
            packet,
            Instant::now(),
            class,
            1,
        );
        if kick {
            peer.disconnect();
        }
        !kick
    }
    pub(crate) fn cast(&self, peer: &Peer, casts: u32) -> bool {
        if casts == 0 {
            return true;
        }
        let kick = self.skills.lock().expect("skill meter").sample(
            peer.player.uid,
            1203,
            Instant::now(),
            Skills,
            casts,
        );
        if kick {
            peer.disconnect();
        }
        !kick
    }
    pub(crate) fn repeat(&self, uid: u32, packet: u32) {
        self.repeat
            .lock()
            .expect("repeat meter")
            .sample(uid, packet, Instant::now(), Repeat, 1);
    }
    pub(super) fn relay(&self, peer: &Peer, fingerprint: Option<[u8; 32]>, private: bool) -> bool {
        let now = Instant::now();
        let mut gate = self.relay.lock().expect("relay window");
        let uid = peer.player.uid;
        let kick = gate.rate.sample(uid, 0, now, Mod, 1);
        if kick {
            drop(gate);
            peer.disconnect();
            return false;
        }
        if muted(uid) {
            return false;
        }
        let result = gate.allow(now, fingerprint, private);
        drop(gate);
        if result == Err(Refusal::Repeat) {
            self.repeat(uid, 0);
        }
        result.is_ok()
    }

    // Admission is separate from the durable command receipt. An overloaded
    // extension may retry the same command without consuming its chat quota.
    pub(crate) fn sdk_admitted(&self, peer: &Peer) -> bool {
        let mut gate = self.sdk.lock().expect("extension window");
        if gate.sample(peer.player.uid, 0, Instant::now(), Mod, 1) {
            drop(gate);
            peer.disconnect();
            return false;
        }
        gate.count <= 32
    }

    pub(crate) fn native_admitted(&self) -> bool {
        let mut gate = self.burst.lock().expect("native chat window");
        gate.allow(Instant::now(), 32)
    }
}
