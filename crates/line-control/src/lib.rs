//! Small, typed mailbox between Manager and the independent line agent.
//! A single active realm publishes commands. The agent alone writes reports.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};

mod mailbox;
pub use mailbox::Mailbox;

pub const MAX_LINES: usize = 10;
pub const FRESH_SECONDS: u64 = 150;
pub const COMMAND_SECONDS: u64 = 60;

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Line {
    pub id: u32,
    pub name: String,
    pub label: String,
    pub node: u32,
    pub port: u16,
    pub online: bool,
    pub restricted: bool,
    pub note: String,
    pub maintenance: bool,
    pub revision: String,
    // Sparse hourly usage, as returned by the provider. No sample is distinct from zero bytes.
    pub traffic_at: u64,
    pub traffic: Vec<(u64, u64)>,
}

impl Line {
    // Changes in counters or connectivity do not invalidate an open note editor.
    pub fn revision(&self, local_port: u16) -> String {
        let bytes = serde_json::to_vec(&(
            self.id,
            &self.name,
            self.node,
            self.port,
            local_port,
            &self.note,
            self.maintenance,
        ))
        .expect("serializable line properties");
        hex::encode(Sha256::digest(bytes))
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub sampled_at: u64,
    pub attempted_at: u64,
    pub provider_error: bool,
    pub excluded: usize,
    pub lines: Vec<Line>,
    pub account: Option<Account>,
    pub receipt: Option<Receipt>,
    #[serde(default)]
    pub recent: Vec<Receipt>,
}

impl Report {
    pub fn fresh(&self, at: u64) -> bool {
        !self.provider_error
            && self.sampled_at != 0
            && self.sampled_at.abs_diff(at) <= FRESH_SECONDS
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Account {
    pub sampled_at: u64,
    pub used_today: u64,
    pub remaining: i64,
    pub history_at: u64,
    pub daily: Vec<(String, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Sending,
    Stored,
    Unchanged,
    Conflict,
    Unavailable,
    Unknown,
    Expired,
    Invalid,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub request: i64,
    pub at: u64,
    pub outcome: Outcome,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "action", rename_all = "snake_case")]
pub enum Edit {
    Note { note: String },
    Maintenance { maintenance: bool },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub id: u32,
    pub expected_revision: String,
    pub edit: Edit,
}

impl Change {
    pub fn valid(&self) -> bool {
        self.id > 0
            && self.expected_revision.len() == 64
            && self
                .expected_revision
                .bytes()
                .all(|b| b.is_ascii_hexdigit())
            && match &self.edit {
                Edit::Note { note } => {
                    note.chars().count() <= 64 && !note.chars().any(char::is_control)
                }
                Edit::Maintenance { .. } => true,
            }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub request: i64,
    pub issued_at: u64,
    pub change: Change,
}

impl Command {
    pub fn expired(&self, at: u64) -> bool {
        self.issued_at > at.saturating_add(3) || self.issued_at.abs_diff(at) > COMMAND_SECONDS
    }
    pub fn pending(&self, report: &Report, at: u64) -> bool {
        !self.expired(at)
            && !report
                .receipt
                .iter()
                .chain(report.recent.iter())
                .any(|r| r.request == self.request && r.outcome != Outcome::Sending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn accepts_only_note_or_maintenance() {
        let mut v = json!({"id":4, "expected_revision":"b".repeat(64), "edit":{"action":"note","note":"宁波 1"}});
        assert!(serde_json::from_value::<Change>(v.clone()).unwrap().valid());
        for bad in [
            json!({"action":"note","note":"x","port":12}),
            json!({"action":"delete"}),
            json!({"action":"maintenance","maintenance":true,"note":"x"}),
        ] {
            v["edit"] = bad;
            assert!(serde_json::from_value::<Change>(v.clone()).is_err());
        }
        for bad in ["\n".to_owned(), "注".repeat(65)] {
            v["edit"] = json!({"action":"note","note":bad});
            assert!(!serde_json::from_value::<Change>(v.clone()).unwrap().valid());
        }
        v["edit"] = json!({"action":"maintenance","maintenance":true});
        v["target"] = json!("other");
        assert!(serde_json::from_value::<Change>(v).is_err());
    }
}
