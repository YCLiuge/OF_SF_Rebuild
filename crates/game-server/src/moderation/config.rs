//! Editing is rare. The packet path reads exactly one atomic word for its
//! class. The word includes a policy epoch to discard pre-edit counters.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    LazyLock, RwLock,
};

pub(crate) const CONSECUTIVE: u32 = 3;

#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Class {
    Actions,
    Movement,
    Requests,
    Skills,
    Fireworks,
    Chat,
    Mod,
    Login,
    Logout,
    Repeat,
}
use Class::*;
const CLASSES: [Class; 10] = [
    Actions, Movement, Requests, Skills, Fireworks, Chat, Mod, Login, Logout, Repeat,
];
#[derive(Clone, Copy)]
pub(super) struct Limits {
    pub name: &'static str,
    pub window_ms: u32,
    warn: u32,
    kick: u32,
    min_kick: u32,
}

impl Class {
    pub(super) fn limits(self) -> Limits {
        let (name, warn, kick, min_kick) = match self {
            Actions => ("actions", 40, 240, 120),
            Movement => ("movement", 180, 900, 480),
            Requests => ("requests", 100, 500, 300),
            Skills => ("skills", 35, 220, 100),
            Fireworks => ("fireworks", 60, 240, 100),
            Chat => ("chat_speed", 15, 100, 60),
            Mod => ("mod", 16, 120, 80),
            Repeat => ("chat_repeat", 5, 0, 0),
            Login => ("login", 8, 0, 60),
            Logout => ("logout", 8, 0, 0),
        };
        Limits {
            name,
            warn,
            kick,
            min_kick,
            window_ms: if matches!(self, Login | Logout | Repeat) {
                15_000
            } else {
                1000
            },
        }
    }
    pub(super) fn rule(self) -> Rule {
        let word = LIVE[self as usize].load(Ordering::Acquire);
        Rule {
            word,
            warn: (word & 0x1ffff) as u32,
            kick: ((word >> 17) & 0x1ffff) as u32,
        }
    }
}
#[derive(Clone, Copy)]
pub(super) struct Rule {
    pub word: u64,
    pub warn: u32,
    pub kick: u32,
}
fn packed(revision: i64, warn: u32, kick: u32) -> u64 {
    (revision as u64) << 34 | (u64::from(kick) << 17) | u64::from(warn)
}
static LIVE: LazyLock<[AtomicU64; CLASSES.len()]> = LazyLock::new(|| {
    CLASSES.map(|c| {
        let l = c.limits();
        AtomicU64::new(packed(0, l.warn, l.kick))
    })
});
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Chat {
    pub nearby_ms: u32,
    pub world_ms: u32,
    pub private_ms: u32,
    pub repeat_max: u32,
    pub repeat_seconds: u32,
}
impl Default for Chat {
    fn default() -> Self {
        Self {
            nearby_ms: 1000,
            world_ms: 3000,
            private_ms: 1000,
            repeat_max: 2,
            repeat_seconds: 90,
        }
    }
}
static CHAT: LazyLock<RwLock<Chat>> = LazyLock::new(Default::default);
pub(crate) fn chat() -> Chat {
    *CHAT.read().expect("chat settings")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    category: String,
    warn: u32,
    kick: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    rules: Vec<Entry>,
    chat: Chat,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            rules: CLASSES
                .map(|c| {
                    let l = c.limits();
                    Entry {
                        category: l.name.into(),
                        warn: l.warn,
                        kick: l.kick,
                    }
                })
                .into(),
            chat: Chat::default(),
        }
    }
}
impl Settings {
    pub(crate) fn valid(&self) -> bool {
        let c = self.chat;
        [c.world_ms, c.private_ms, c.nearby_ms]
            .iter()
            .all(|ms| (100..=60000).contains(ms))
            && (1..=10).contains(&c.repeat_max)
            && (5..=600).contains(&c.repeat_seconds)
            && self.rules.len() == CLASSES.len()
            && CLASSES.iter().all(|class| {
                let l = class.limits();
                self.rules
                    .iter()
                    .find(|r| r.category == l.name)
                    .is_some_and(|r| {
                        r.warn <= 100000
                            && (r.kick == 0
                                || (r.warn > 0
                                    && r.kick > r.warn
                                    && l.min_kick > 0
                                    && (l.min_kick..=100000).contains(&r.kick)))
                    })
            })
    }
    fn for_class(&self, c: Class) -> &Entry {
        self.rules
            .iter()
            .find(|r| r.category == c.limits().name)
            .expect("validated rule set")
    }
    pub(crate) fn publish(&self, revision: i64) {
        *CHAT.write().expect("chat settings") = self.chat;
        for class in CLASSES {
            let r = self.for_class(class);
            LIVE[class as usize].store(packed(revision, r.warn, r.kick), Ordering::Release);
        }
    }
    pub(crate) fn view(&self, revision: i64) -> Value {
        let rows = CLASSES.map(|class| {
            let l = class.limits();
            let e = self.for_class(class);
            json!({"category":l.name,"window_ms":l.window_ms,"warn":e.warn,"kick":e.kick,
                "default_warn":l.warn,"default_kick":l.kick,"min_warn":1,"min_kick":l.min_kick,
                "max":100000,"can_kick":l.min_kick!=0})
        });
        json!({"revision":revision,"rules":rows,"consecutive":CONSECUTIVE,"chat":self.chat})
    }
    pub(crate) async fn read(db: &PgPool) -> anyhow::Result<(i64, Self)> {
        let row: Option<(i64, String)> =
            sqlx::query_as("SELECT revision,settings::text FROM of_native_safety WHERE singleton")
                .fetch_optional(db)
                .await?;
        let Some((revision, raw)) = row else {
            return Ok((0, Self::default()));
        };
        let settings: Self = serde_json::from_str(&raw)?;
        anyhow::ensure!(settings.valid(), "invalid stored moderation settings");
        Ok((revision, settings))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn safe_defaults_explicit_opt_out_and_no_ambiguous_rules() {
        let s = Settings::default();
        assert!(s.valid());
        assert_eq!(s.view(9)["rules"].as_array().unwrap().len(), CLASSES.len());
        for class in CLASSES {
            let mut v = s.clone();
            let i = class as usize;
            v.rules[i].warn = 0;
            v.rules[i].kick = 0;
            assert!(v.valid());
            v.rules[i].kick = 1;
            assert!(!v.valid());
            v.rules[i].warn = 1;
            v.rules[i].kick = class.limits().min_kick.saturating_sub(1).max(2);
            assert!(!v.valid());
        }
        let mut v = s.clone();
        v.rules[2] = v.rules[0].clone();
        assert!(!v.valid());
        v = s.clone();
        v.chat.repeat_max = 0;
        assert!(!v.valid());
        v = s;
        v.chat.world_ms = 0;
        assert!(!v.valid());
    }
}
