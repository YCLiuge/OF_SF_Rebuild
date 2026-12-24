//! Realm-wide admission of newly registered, unconfigured starter profiles only.
//! No addresses, forwarded headers, credentials or persistent account counters.
use super::{Failure, Result};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use sqlx::{postgres::PgRow, Postgres, Row, Transaction};
use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};

const SETTING: &str = "OFSF_FRESH_LAUNCH_LIMIT";
const BAD: &str = "OFSF_FRESH_LAUNCH_LIMIT must be off, observe,N or enforce,N (1..65536)";
const MINUTE: Duration = Duration::from_secs(60);
type Key = [u8; 32];

#[derive(Default)]
struct Usage {
    slots: usize,
    retried: bool,
}

#[derive(Default)]
struct Window {
    slots: VecDeque<(Instant, Key)>,
    seen: HashMap<Key, Usage>,
    retries: u64,
    excess: u64,
}

impl Window {
    fn expire(&mut self, now: Instant) {
        while self
            .slots
            .front()
            .is_some_and(|(t, _)| now.saturating_duration_since(*t) >= MINUTE)
        {
            let (_, key) = self.slots.pop_front().unwrap();
            let usage = self.seen.get_mut(&key).unwrap();
            usage.slots -= 1;
            if usage.slots == 0 {
                self.seen.remove(&key);
            }
        }
    }

    fn admit(&mut self, now: Instant, key: Key, limit: usize) -> bool {
        self.expire(now);
        // Allow one retry for an already admitted newcomer, even at capacity.
        // Further full launches share the same budget. Resume never reaches here.
        if let Some(usage) = self.seen.get_mut(&key) {
            if !usage.retried {
                usage.retried = true;
                self.retries = self.retries.saturating_add(1);
                return true;
            }
        }
        if self.slots.len() >= limit {
            self.excess = self.excess.saturating_add(1);
            return false;
        }
        self.slots.push_back((now, key));
        self.seen.entry(key).or_default().slots += 1;
        true
    }
}

pub(super) struct Limit(Option<Gate>);
struct Gate {
    enforce: bool,
    limit: usize,
    tag: Hmac<Sha256>,
    window: Mutex<Window>,
}

fn candidate(
    request: &str,
    age: i64,
    incomplete: bool,
    level: i32,
    exp: i64,
    untouched: bool,
) -> bool {
    matches!(request, "ticket" | "pending")
        && (0..86_400).contains(&age)
        && incomplete
        && level == 10
        && exp == 200
        && untouched
}

impl Limit {
    pub(super) fn configured() -> anyhow::Result<Self> {
        match std::env::var(SETTING) {
            Ok(raw) => Self::parse(&raw),
            Err(std::env::VarError::NotPresent) => Ok(Self(None)),
            Err(_) => anyhow::bail!(BAD),
        }
    }

    fn parse(raw: &str) -> anyhow::Result<Self> {
        if raw == "off" {
            return Ok(Self(None));
        }
        let Some((mode @ ("observe" | "enforce"), value)) = raw.split_once(',') else {
            anyhow::bail!(BAD);
        };
        let limit = value
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=65_536).contains(n) && value.bytes().all(|b| b.is_ascii_digit()))
            .ok_or_else(|| anyhow::anyhow!(BAD))?;
        Ok(Self(Some(Gate {
            enforce: mode == "enforce",
            limit,
            tag: Hmac::new_from_slice(&rand::random::<Key>()).expect("fixed length"),
            window: Mutex::default(),
        })))
    }

    pub(super) async fn check(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        request: &str,
        uid: i64,
        owner: &PgRow,
    ) -> Result<()> {
        let Some(gate) = &self.0 else { return Ok(()) };
        let age = owner
            .get::<i64, _>("clock")
            .saturating_sub(owner.get("registered_at"));
        if !candidate(
            request,
            age,
            owner.get("incomplete"),
            owner.get("level"),
            owner.get("exp"),
            owner.get("untouched"),
        ) {
            return Ok(());
        }
        // Indexed existence checks only for a validated candidate. Do not use
        // last_join or profile_played: a single entry sets both automatically.
        let starter: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM of_native_econ_roots WHERE uid=$1 AND version IS NOT NULL)
             AND NOT EXISTS(SELECT FROM of_native_legacy_profiles WHERE uid=$1)
             AND NOT EXISTS(SELECT FROM of_native_personal_receipts WHERE uid=$1)
             AND NOT EXISTS(SELECT FROM of_native_econ_items WHERE uid=$1)
             AND NOT EXISTS(SELECT FROM of_native_econ_removed WHERE uid=$1)
             AND NOT EXISTS(SELECT FROM of_native_econ_characters WHERE uid=$1)",
        )
        .bind(uid)
        .fetch_one(&mut **tx)
        .await?;
        if starter {
            gate.admit(uid)?;
        }
        Ok(())
    }

    pub(super) fn telemetry(&self) -> Value {
        let Some(gate) = &self.0 else {
            return json!({"mode":"off"});
        };
        let mut window = gate.window.lock().expect("fresh launch counters");
        window.expire(Instant::now());
        json!({"mode":if gate.enforce {"enforce"} else {"observe"},
               "limit_minute":gate.limit, "charged_minute":window.slots.len(),
               "distinct_minute":window.seen.len(), "retries_total":window.retries,
               "over_limit_total":window.excess,
               "rejected_total":if gate.enforce {window.excess} else {0}})
    }
}

impl Gate {
    fn admit(&self, uid: i64) -> Result<()> {
        let mut tag = self.tag.clone();
        tag.update(&uid.to_le_bytes());
        let key = tag.finalize().into_bytes().into();
        let mut window = self.window.lock().expect("fresh launch counters");
        if !window.admit(Instant::now(), key, self.limit) && self.enforce {
            return Err(Failure(429, "rate_limited"));
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicitly_disabled_and_invalid_settings_never_echo_values() {
        assert_eq!(
            Limit::parse("off").unwrap().telemetry(),
            json!({"mode":"off"})
        );
        for value in [
            "",
            "observe",
            "enforce",
            "off,3",
            "ENFORCE,40",
            "observe,0",
            "observe,+4",
            "enforce,-5",
            "enforce,65537",
            "enforce,1,2",
            "sensitive-value",
        ] {
            assert_eq!(Limit::parse(value).err().unwrap().to_string(), BAD);
        }
        assert!(Limit::parse("enforce,65536").is_ok());
    }

    #[test]
    fn both_launch_flows_only_and_never_profiled_or_old_players() {
        for key in ["ticket", "pending"] {
            assert!(candidate(key, 0, true, 10, 200, true));
            assert!(candidate(key, 86_399, true, 10, 200, true));
            for age in [-1, 86_400, i64::MAX] {
                assert!(!candidate(key, age, true, 10, 200, true));
            }
            assert!(!candidate(key, 1, false, 10, 200, true));
            assert!(!candidate(key, 1, true, 10, 200, false));
            assert!(!candidate(key, 1, true, 11, 200, true));
            assert!(!candidate(key, 1, true, 10, 201, true));
        }
        for bypass in ["prepare", "resume", "login", "register", "unknown"] {
            assert!(!candidate(bypass, 1, true, 10, 200, true));
        }
    }

    #[test]
    fn exact_expiry_refused_attempts_cannot_extend_the_window() {
        let mut w = Window::default();
        let t = Instant::now();
        assert!(w.admit(t, [1; 32], 1));
        assert!(w.admit(t + Duration::from_secs(1), [1; 32], 1));
        assert!(!w.admit(t + Duration::from_secs(2), [1; 32], 1));
        assert!(!w.admit(t + Duration::from_millis(59_999), [2; 32], 1));
        assert_eq!(
            (w.slots.len(), w.seen.len(), w.retries, w.excess),
            (1, 1, 1, 2)
        );
        assert!(w.admit(t + MINUTE, [2; 32], 1));
        assert!(!w.seen.contains_key(&[1; 32]));
        w.expire(t + MINUTE * 2);
        assert!(w.seen.is_empty() && w.slots.is_empty());
    }

    #[test]
    fn a_retry_is_not_an_unlimited_repeated_entry_pass() {
        let mut w = Window::default();
        let t = Instant::now();
        assert!(w.admit(t, [1; 32], 2));
        assert!(w.admit(t, [1; 32], 2));
        assert!(w.admit(t + Duration::from_secs(5), [1; 32], 2));
        assert!(!w.admit(t + Duration::from_secs(6), [1; 32], 2));
        assert!(w.admit(t + MINUTE, [2; 32], 2));
        assert!(!w.admit(t + MINUTE, [1; 32], 2));
        assert!(w.admit(t + MINUTE, [2; 32], 2));
        assert!(w.admit(t + MINUTE + Duration::from_secs(5), [1; 32], 2));
        assert_eq!((w.slots.len(), w.seen.len(), w.retries), (2, 2, 2));
    }

    #[test]
    fn observed_overflow_remains_open_and_exposes_aggregate_counters_only() {
        let policy = Limit::parse("observe,1").unwrap();
        let gate = policy.0.as_ref().unwrap();
        assert!(gate.admit(101).is_ok());
        assert!(gate.admit(101).is_ok());
        for id in 102..202 {
            assert!(gate.admit(id).is_ok());
        }
        assert_eq!(
            policy.telemetry(),
            json!({"mode":"observe","limit_minute":1,
           "charged_minute":1,"distinct_minute":1,"retries_total":1,
           "over_limit_total":100,"rejected_total":0})
        );
    }

    #[test]
    fn concurrent_fresh_requests_share_one_realm_budget() {
        let policy = Limit::parse("enforce,17").unwrap();
        let gate = policy.0.as_ref().unwrap();
        let total = std::thread::scope(|s| {
            let workers: Vec<_> = (0..8)
                .map(|thread| {
                    s.spawn(move || {
                        (0..10)
                            .filter(|i| match gate.admit(thread * 10 + i) {
                                Ok(()) => true,
                                Err(Failure(429, "rate_limited")) => false,
                                _ => panic!("wrong denial"),
                            })
                            .count()
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|w| w.join().unwrap())
                .sum::<usize>()
        });
        assert_eq!(total, 17);
        assert_eq!(
            policy.telemetry(),
            json!({"mode":"enforce","limit_minute":17,
           "charged_minute":17,"distinct_minute":17,"retries_total":0,
           "over_limit_total":63,"rejected_total":63})
        );
    }
}
