//! Session-local load protection and a bounded path to the operators' inbox.
//! A traffic observation is never a permanent account penalty.
pub(crate) mod config;
mod meter;
mod reports;

use crate::network::Peer;
pub(crate) use meter::{admission, Ingress, SessionGuard};
pub(crate) use reports::{dropped, start};
use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

static MUTES: LazyLock<RwLock<HashMap<u32, i64>>> = LazyLock::new(Default::default);

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

// The authoritative chat transaction checks PostgreSQL. This projection also
// covers ephemeral gestures and the bound relay, which do not write a transcript.
pub(crate) fn muted(uid: u32) -> bool {
    let until = MUTES.read().expect("mute index").get(&uid).copied();
    until.is_some_and(|deadline| deadline > now_ms())
}

pub(crate) fn set_mute(uid: u32, deadline_ms: Option<i64>) {
    let mut index = MUTES.write().expect("mute index");
    if let Some(deadline) = deadline_ms {
        index.insert(uid, deadline);
    } else {
        index.remove(&uid);
    }
}

pub(crate) fn relay_allowed(peer: &Peer, fingerprint: Option<[u8; 32]>, private: bool) -> bool {
    !peer.is_disconnected() && peer.moderation.relay(peer, fingerprint, private)
}
