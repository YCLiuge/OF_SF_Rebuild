//! Only transient counters, no chat log or native sanctions. A remote UID
//! must not be allowed to consume the moderation budget of a local player.
use of_partner_link::{
    ipc::Text,
    policy::{Limits, MAX_IDS},
};
use std::collections::{HashMap, VecDeque};
use unicode_normalization::UnicodeNormalization;

#[derive(Default)]
struct Pace {
    next: u64,
    last: u64,
    text: String,
    run: u32,
}
#[derive(Default)]
pub(super) struct Throttle {
    actors: HashMap<u32, Pace>,
    channels: HashMap<(bool, u32), VecDeque<u64>>,
    total: VecDeque<u64>,
}

fn full(q: &mut VecDeque<u64>, cap: u32, now: u64) -> bool {
    while q.front().is_some_and(|&t| now.saturating_sub(t) >= 1000) {
        q.pop_front();
    }
    q.len() >= cap as usize
}
impl Throttle {
    pub(super) fn admit(&mut self, limits: &Limits, t: &Text, now: u64) -> bool {
        if full(&mut self.total, limits.peer_rate, now) {
            return false;
        }
        let q = self.channels.entry((t.world, t.channel)).or_default();
        if full(q, limits.channel_rate, now) {
            return false;
        }
        if self.actors.len() >= MAX_IDS && !self.actors.contains_key(&t.id) {
            return false;
        }
        let a = self.actors.entry(t.id).or_default();
        let step = u64::from(limits.interval_ms);
        if a.next > now + u64::from(limits.burst - 1) * step {
            return false;
        }
        let text = t
            .body
            .nfkc()
            .filter(|c| !c.is_whitespace())
            .flat_map(char::to_lowercase)
            .collect::<String>();
        let repeated = now.saturating_sub(a.last) < 20_000 && text == a.text;
        if repeated && a.run >= limits.repeat {
            return false;
        }
        a.run = if repeated { a.run + 1 } else { 1 };
        a.last = now;
        a.text = text;
        a.next = now.max(a.next) + step;
        q.push_back(now);
        self.total.push_back(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scoped_rolling_windows() {
        let mut p = Throttle::default();
        let limits = Limits {
            channel_rate: 3,
            peer_rate: 4,
            ..Default::default()
        };
        let mut msg = Text {
            id: 1,
            name: "a".into(),
            world: false,
            channel: 1,
            body: "Hello".into(),
        };
        assert!(p.admit(&limits, &msg, 500));
        msg.body = "Ｈ Ｅｌｌｏ".into();
        assert!(p.admit(&limits, &msg, 501));
        assert!(!p.admit(&limits, &msg, 510));
        msg.id = 2;
        assert!(p.admit(&limits, &msg, 600));
        msg.id = 3;
        assert!(!p.admit(&limits, &msg, 610));
        msg.world = true;
        assert!(p.admit(&limits, &msg, 611));
        msg.channel = 2;
        assert!(!p.admit(&limits, &msg, 620));
        assert!(p.admit(&limits, &msg, 1500));
        msg.id = 1;
        assert!(p.admit(&limits, &msg, 20501));
    }
}
