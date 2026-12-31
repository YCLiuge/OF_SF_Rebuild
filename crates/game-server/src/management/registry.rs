//! The embedded registry is the single registration point for native administration commands.
//! Each command selects a typed handler, permission policy, request schema and revision semantics.
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeMap, sync::LazyLock};

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Access {
    Owner,
    Operator,
    OwnerImages,
}
impl Access {
    pub fn grantable(self) -> bool {
        self != Self::Owner
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Read {
    Banners,
    Snapshot,
    Actions,
    Configuration,
    Mail,
    Codes,
    Reports,
    Photos,
    Rewards,
    Deck,
    Sakura,
    Partners,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Write {
    Banner,
    Actions,
    Configuration,
    Account,
    Items,
    LifeLevels,
    Reset,
    Mail,
    Codes,
    Release,
    ModPublish,
    Delivery,
    Deck,
    Sakura,
    Partners,
    Notice,
    ResolveReport,
    WithdrawPhoto,
    Resize,
    Warn,
    Rules,
    Lifecycle,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Offline {
    Rules,
    Backup,
    Restore,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Handler {
    Read(Read),
    Write(Write),
    Offline(Offline),
}
impl Handler {
    pub fn method(self) -> &'static str {
        match self {
            Self::Read(_) => "GET",
            Self::Write(_) | Self::Offline(_) => "POST",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Operation {
    pub handler: Handler,
    pub access: Access,
    pub availability: String,
    pub description: String,
    #[serde(rename = "inputSchema")]
    pub input: Value,
    #[serde(default)]
    pub versioned: bool,
}
static OPERATIONS: LazyLock<BTreeMap<String, Operation>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../content/manager-schemas.json"))
        .expect("invalid embedded administration registry")
});
pub(super) fn all() -> impl Iterator<Item = (&'static str, &'static Operation)> {
    OPERATIONS.iter().map(|(name, item)| (name.as_str(), item))
}
pub(super) fn get(name: &str) -> Option<&'static Operation> {
    OPERATIONS.get(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offline_and_conditional_commands_have_consistent_metadata() {
        for (name, op) in all() {
            assert_eq!(
                matches!(op.handler, Handler::Offline(_)),
                op.availability == "stopped",
                "{name}"
            );
            assert!(
                !matches!(op.handler, Handler::Offline(_)) || !op.access.grantable(),
                "{name}"
            );
            assert!(op.input["properties"].is_object(), "{name}");
            if op.versioned {
                assert!(
                    matches!(
                        op.handler,
                        Handler::Read(_) | Handler::Write(Write::Configuration | Write::Rules)
                    ),
                    "{name}"
                );
            }
        }
    }
}
