//! Loopback administration with independent SQL capacity, operation-level access and audit.
mod actions;
pub(crate) mod banners;
pub(crate) mod calendar;
#[cfg(test)]
mod code_tests;
mod codes;
mod configuration;
pub(crate) mod fireworks;
pub(crate) mod resources;
pub(crate) use codes::redeem;
mod mail;
pub(crate) use mail::{load_mail_batches, poll_mail, CampaignMail, MailPoll};
mod directory;
mod deck;
mod delivery;
mod sakura;
mod partners;
mod endpoint;
mod game;
mod identity;
mod listener;
pub(crate) mod lifecycle;
pub(crate) use listener::{Bindings, prepare, serve};
pub(crate) mod import;
mod notices;
mod mod_publish;
mod offline;
pub(crate) mod profile_issue;
pub(crate) use offline::offline_command;
mod panel;
pub(crate) mod photos;
mod protocol;
mod releases;
mod reports;
mod restrictions;
mod safety;
pub(crate) mod rules;
pub(crate) use releases::download;
pub(crate) use reports::game_operation;
mod status;
mod overview;
mod shutdown;
pub(crate) use shutdown::{announce_shutdown,update_notice};
pub(crate) mod moonspots;
use anyhow::Result;
pub use game::gm_command;
pub(crate) use notices::{public_feed, public_http};

const VERSION: &str = "overfield.admin/v1";
mod registry;
pub(crate) fn operation_names() -> Vec<&'static str> {
    registry::all().map(|(name, _)| name).collect()
}
struct Page {
    query: String,
    offset: i64,
    limit: i64,
}
#[derive(Debug)]
struct Fault(u16, &'static str);
impl Fault {
    fn bad() -> Self {
        Self(400, "invalid_request")
    }
    fn unknown() -> Self {
        Self(404, "unknown_operation")
    }
}
impl From<sqlx::Error> for Fault {
    fn from(_: sqlx::Error) -> Self {
        Self(503, "storage_error")
    }
}

pub async fn migrate(db: &sqlx::PgPool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(concat!(include_str!("management/policy.sql"), "\n", include_str!("moderation/schema.sql")))
        .execute(db)
        .await?;
    Ok(())
}
