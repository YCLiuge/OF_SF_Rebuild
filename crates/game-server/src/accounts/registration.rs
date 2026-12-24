//! One in-memory authority per realm. Only authenticated gateway buckets can
//! subdivide a quota. A shared relay and a local request still cost global slots.
use super::{Failure, Result};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

type Key = [u8; 32];

#[derive(Clone, Copy)]
pub(super) enum Work {
    Existing,
    Register(Option<Key>),
}

const SETTING: &str = "OFSF_REGISTRATION_LIMITS";
const BAD: &str =
    "OFSF_REGISTRATION_LIMITS must be off or realm_minute,realm_hour,source_minute,source_hour";
const MAX: usize = 65_536;

#[derive(Default)]
struct Window {
    events: VecDeque<(Instant, Option<Key>)>,
    sources: HashMap<Key, usize>,
}

impl Window {
    fn expire(&mut self, now: Instant, seconds: u64) {
        while self
            .events
            .front()
            .is_some_and(|(t, _)| now.duration_since(*t) >= Duration::from_secs(seconds))
        {
            if let Some((_, Some(key))) = self.events.pop_front() {
                let n = self.sources.get_mut(&key).expect("registration window");
                *n -= 1;
                if *n == 0 {
                    self.sources.remove(&key);
                }
            }
        }
    }

    fn record(&mut self, now: Instant, source: Option<Key>) {
        self.events.push_back((now, source));
        if let Some(key) = source {
            *self.sources.entry(key).or_default() += 1;
        }
    }

    fn full(&self, source: Option<Key>, realm: usize, per_source: usize) -> bool {
        self.events.len() >= realm
            || source.is_some_and(|k| self.sources.get(&k).copied().unwrap_or(0) >= per_source)
    }
}

#[derive(Default)]
struct Counts {
    minute: Window,
    hour: Window,
    refused: u64,
}

impl Counts {
    fn expire(&mut self, now: Instant) {
        self.minute.expire(now, 60);
        self.hour.expire(now, 3600);
    }

    // Reject both windows atomically. Flooding an exhausted source cannot
    // consume the remaining quota of unrelated sources.
    fn record(&mut self, now: Instant, key: Option<Key>, limits: [usize; 4]) -> bool {
        self.expire(now);
        let [minute, hour, local_minute, local_hour] = limits;
        let source = key.filter(|_| local_minute != 0);
        if self.minute.full(source, minute, local_minute)
            || self.hour.full(source, hour, local_hour)
        {
            return false;
        }
        self.minute.record(now, source);
        self.hour.record(now, source);
        true
    }
}

struct Gate {
    limits: [usize; 4],
    active: Arc<Semaphore>,
    counts: Mutex<Counts>,
}

pub(super) struct Limit(Option<Gate>);

impl Limit {
    pub(super) fn configured(workers: usize) -> anyhow::Result<Self> {
        match std::env::var(SETTING) {
            Ok(raw) => Self::parse(&raw, workers),
            Err(std::env::VarError::NotPresent) => Ok(Self(None)),
            Err(_) => anyhow::bail!(BAD),
        }
    }

    fn parse(raw: &str, workers: usize) -> anyhow::Result<Self> {
        if raw == "off" {
            return Ok(Self(None));
        }
        let mut fields = raw.split(',');
        let mut limits = [0; 4];
        for n in &mut limits {
            *n = fields
                .next()
                .filter(|v| v.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|v| v.parse::<usize>().ok())
                .ok_or_else(|| anyhow::anyhow!(BAD))?;
        }
        let [m, h, sm, sh] = limits;
        anyhow::ensure!(
            fields.next().is_none()
                && m > 0
                && m <= h
                && h <= MAX
                && sm <= m
                && sh <= h
                && sm <= sh
                && (sm == 0) == (sh == 0),
            BAD
        );
        Ok(Self(Some(Gate {
            limits,
            active: Arc::new(Semaphore::new((workers / 2).max(1))),
            counts: Mutex::default(),
        })))
    }

    pub(super) fn admit(&self, work: Work) -> Result<Option<OwnedSemaphorePermit>> {
        let (Some(gate), Work::Register(source)) = (&self.0, work) else {
            return Ok(None);
        };
        let mut counts = gate.counts.lock().expect("registration counters");
        // Time is read inside the lock so expiry follows insertion order.
        if let Ok(permit) = gate.active.clone().try_acquire_owned() {
            if counts.record(Instant::now(), source, gate.limits) {
                return Ok(Some(permit));
            }
        }
        counts.refused = counts.refused.saturating_add(1);
        Err(Failure(429, "rate_limited"))
    }

    pub(super) fn telemetry(&self) -> Value {
        let Some(gate) = &self.0 else {
            return json!({"enabled":false});
        };
        let mut c = gate.counts.lock().expect("registration counters");
        c.expire(Instant::now());
        json!({"enabled":true, "limits":gate.limits, "admitted_minute":c.minute.events.len(),
            "admitted_hour":c.hour.events.len(), "rejected_total":c.refused})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_explicit_bounded_and_do_not_echo_values() {
        for bad in [
            "",
            "0,1,0,0",
            "1,2,1,0",
            "1,2,0,1",
            "1,2,2,2",
            "2,1,1,1",
            "2,3,2,1",
            "1,65537,0,0",
            "2,3,1,2,3",
            "1,2,1",
            "malformed-private-value",
        ] {
            assert_eq!(Limit::parse(bad, 8).err().unwrap().to_string(), BAD);
        }
        let off = Limit::parse("off", 8).unwrap();
        assert!(matches!(off.admit(Work::Register(None)), Ok(None)));
        assert_eq!(off.telemetry(), json!({"enabled":false}));
    }

    #[test]
    fn sliding_windows_expire_and_declined_sources_do_not_spend_realm_slots() {
        let mut c = Counts::default();
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let limits = [2, 4, 1, 2];
        let a = Some([1; 32]);
        let b = Some([2; 32]);
        assert!(c.record(at(0), a, limits));
        assert!(!c.record(at(59), a, limits));
        assert!(c.record(at(59), b, limits));
        assert!(!c.record(at(59), None, limits));
        assert!(c.record(at(60), a, limits));
        assert!(!c.record(at(120), a, limits));
        assert!(c.record(at(120), None, limits));
        assert!(!c.record(at(3599), Some([9; 32]), limits));
        assert!(c.record(at(3600), a, limits));
        c.expire(at(7200));
        assert!(c.minute.sources.is_empty() && c.hour.sources.is_empty());
        assert!(c.minute.events.is_empty() && c.hour.events.is_empty());
    }

    #[test]
    fn shared_relay_uses_the_realm_budget_only() {
        for (policy, source) in [("3,6,1,2", None), ("3,6,0,0", Some([9; 32]))] {
            let limit = Limit::parse(policy, 8).unwrap();
            for _ in 0..3 {
                assert!(limit.admit(Work::Register(source)).is_ok());
            }
            assert!(matches!(
                limit.admit(Work::Register(source)),
                Err(Failure(429, "rate_limited"))
            ));
            assert!(matches!(limit.admit(Work::Existing), Ok(None)));
            assert!(limit
                .0
                .as_ref()
                .unwrap()
                .counts
                .lock()
                .unwrap()
                .hour
                .sources
                .is_empty());
        }
    }

    #[test]
    fn registration_busy_does_not_queue_login_or_disclose_source() {
        let gate = Limit::parse("20,80,2,5", 4).unwrap();
        let new = Work::Register(Some([0xab; 32]));
        let first = gate.admit(new).ok().unwrap().unwrap();
        let second = gate.admit(new).ok().unwrap().unwrap();
        assert!(matches!(
            gate.admit(Work::Register(None)),
            Err(Failure(429, "rate_limited"))
        ));
        assert!(matches!(gate.admit(Work::Existing), Ok(None)));
        drop((first, second));
        assert!(matches!(gate.admit(new), Err(Failure(429, "rate_limited"))));
        assert!(gate.admit(Work::Register(None)).is_ok());
        assert_eq!(
            gate.telemetry(),
            json!({"enabled":true,"limits":[20,80,2,5],
            "admitted_minute":3,"admitted_hour":3,"rejected_total":2})
        );
    }

    #[test]
    fn many_sources_cannot_overspend_the_same_realm() {
        let gate = Limit::parse("7,50,2,12", 32).unwrap();
        let n = std::thread::scope(|scope| {
            let gate = &gate;
            let jobs: Vec<_> = (0u8..32)
                .map(|v| scope.spawn(move || gate.admit(Work::Register(Some([v; 32]))).is_ok()))
                .collect();
            jobs.into_iter()
                .map(|j| usize::from(j.join().unwrap()))
                .sum::<usize>()
        });
        assert_eq!(n, 7);
        assert_eq!(gate.telemetry()["rejected_total"], 25);
    }
}
