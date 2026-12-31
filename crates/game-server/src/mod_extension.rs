//! The optional player-authorized game domain for a local Mod service.
#[cfg(windows)]
mod session;
#[cfg(windows)]
mod windows;

use crate::{
    accounts::{digest, Failure as AccountFailure},
    network::{current_peer, Peer},
    scene::Scene,
    wire::Packet,
};
use of_mod_protocol::extension as p;
use p::{Capability, ErrorCode, Failure};
use prost::Message;
use rand::{rngs::OsRng, RngCore};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::{
    collections::HashMap,
    env, io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};

pub const REQUEST_TICKET: u32 = 61510;
pub const REPLY_TICKET: u32 = 61511;
pub const REVOKE_CONSENT: u32 = 61512;
pub const REPLY_REVOKE: u32 = 61513;
pub const CONTROL_IDS: [u32; 4] = [REQUEST_TICKET, REPLY_TICKET, REVOKE_CONSENT, REPLY_REVOKE];

const TICKET_MS: u32 = 30_000;
const MAX_PENDING_TICKETS: usize = 16_384;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LauncherControl {
    slot: String,
    resume: String,
    module_id: String,
}

fn account_failure(failure: Failure) -> AccountFailure {
    match ErrorCode::try_from(failure.code) {
        Ok(ErrorCode::InvalidArgument) => AccountFailure(400, "invalid_request"),
        Ok(ErrorCode::PermissionDenied) => AccountFailure(403, "mod_permission_denied"),
        Ok(ErrorCode::BindRequired) => AccountFailure(409, "game_session_inactive"),
        Ok(ErrorCode::Overloaded) => AccountFailure(429, "mod_overloaded"),
        _ => AccountFailure(503, "mod_unavailable"),
    }
}

pub(crate) fn failure(code: ErrorCode) -> Failure {
    Failure {
        code: code as i32,
        ..Default::default()
    }
}

pub(crate) fn allows(bits: u8, capability: Capability) -> bool {
    bits & (1 << capability as u8) != 0
}

fn capabilities(bits: u8) -> Vec<i32> {
    (Capability::RoleBind as i32..=Capability::ChatPublicSend as i32)
        .filter(|&cap| bits & (1 << cap) != 0)
        .collect()
}

struct Config {
    realm: String,
    module: String,
    allowed: u8,
    pipe: String,
    service_sid: String,
}

impl Config {
    fn load() -> anyhow::Result<Option<Self>> {
        let Some(pipe) = env::var_os("OFSF_MOD_PIPE") else {
            return Ok(None);
        };
        let pipe = pipe
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid OFSF_MOD_PIPE"))?;
        anyhow::ensure!(cfg!(windows), "Mod extension named pipe requires Windows");
        anyhow::ensure!(
            pipe.strip_prefix(r"\\.\pipe\")
                .is_some_and(|name| !name.is_empty()
                    && name.len() <= 128
                    && !name.contains(['\\', '/'])),
            "expected a local OFSF_MOD_PIPE"
        );
        let realm = env::var("OFSF_MOD_REALM")?;
        let module = env::var("OFSF_MOD_MODULE")?;
        anyhow::ensure!(
            valid_id(&realm) && valid_id(&module),
            "invalid realm or module id"
        );
        let service_sid = env::var("OFSF_MOD_SERVICE_SID")?;
        let service_account = service_sid
            .strip_prefix("S-1-5-80-")
            .filter(|value| value.split('-').count() == 5)
            .or_else(|| {
                service_sid
                    .strip_prefix("S-1-5-21-")
                    .filter(|value| value.split('-').count() == 4)
            });
        anyhow::ensure!(
            service_account.is_some_and(|value| value
                .split('-')
                .all(|part| !part.is_empty() && part.parse::<u32>().is_ok())),
            "expected a dedicated Windows service SID or account SID in OFSF_MOD_SERVICE_SID"
        );
        let mut allowed = 1 << Capability::RoleBind as u8;
        for name in env::var("OFSF_MOD_CAPABILITIES")
            .as_deref()
            .unwrap_or("chat.public.send")
            .split(',')
        {
            let capability = match name.trim() {
                "" => continue,
                "scene.members.watch" => Capability::SceneMembersWatch,
                "chat.public.watch" => Capability::ChatPublicWatch,
                "chat.public.send" => Capability::ChatPublicSend,
                _ => anyhow::bail!("unknown OFSF_MOD_CAPABILITIES entry"),
            };
            allowed |= 1 << capability as u8;
        }
        Ok(Some(Self {
            realm,
            module,
            allowed,
            pipe,
            service_sid,
        }))
    }
}

fn valid_id(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

#[derive(Default)]
struct Pending {
    tokens: HashMap<[u8; 32], Ticket>,
    roles: HashMap<(u32, u64), [u8; 32]>,
}

struct Ticket {
    peer: Peer,
    capabilities: u8,
    consent: u64,
    deadline: Instant,
}

impl Ticket {
    fn role(&self) -> (u32, u64) {
        (self.peer.player.uid, self.peer.generation)
    }
}

impl Pending {
    fn remove(&mut self, bytes: &[u8; 32]) -> Option<Ticket> {
        let ticket = self.tokens.remove(bytes)?;
        self.roles.remove(&ticket.role());
        Some(ticket)
    }

    fn discard_role(&mut self, peer: &Peer) {
        if let Some(old) = self.roles.remove(&(peer.player.uid, peer.generation)) {
            self.tokens.remove(&old);
        }
    }

    fn purge(&mut self, now: Instant) {
        let Self { tokens, roles } = self;
        tokens.retain(|_, t| {
            if t.deadline <= now || !t.peer.mod_session_active() {
                roles.remove(&t.role());
                return false;
            }
            true
        });
    }
}

pub(crate) struct Extension {
    config: Config,
    pending: Mutex<Pending>,
    listening: AtomicBool,
    resume_key: [u8; 32],
}

impl Extension {
    pub(crate) async fn launcher_control(
        &self,
        pool: &PgPool,
        scene: &Scene,
        revoke: bool,
        value: Value,
    ) -> Result<(u16, Value), AccountFailure> {
        let LauncherControl {
            slot,
            resume,
            module_id,
        } = serde_json::from_value(value).map_err(|_| AccountFailure(400, "invalid_request"))?;
        if slot.is_empty() || slot.len() > 128 || !valid_id(&module_id) {
            return Err(AccountFailure(400, "invalid_request"));
        }
        let invalid = || AccountFailure(401, "invalid_credentials");
        if !resume.strip_prefix("ofr_").is_some_and(|suffix| {
            suffix.len() == 43
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        }) {
            return Err(invalid());
        }
        let (uid, epoch, ticket_epoch, denied) =
            sqlx::query_as::<_, (i64, i64, Option<i64>, bool)>(
                "SELECT p.uid,p.epoch,t.epoch,of_native_admission(p.uid) IS NOT NULL
                 FROM of_native_tickets t JOIN of_native_players p ON p.uid=t.uid
                 WHERE t.digest=$1 AND t.kind='resume' AND t.expires>now() AND p.slot=$2",
            )
            .bind(digest(&resume))
            .bind(&slot)
            .fetch_optional(pool)
            .await?
            .ok_or_else(invalid)?;
        if denied {
            return Err(AccountFailure(403, "mod_permission_denied"));
        }
        if epoch <= 0 || ticket_epoch != Some(epoch) {
            return Err(AccountFailure(409, "game_session_inactive"));
        }
        // The database owns the launch epoch, while the native connection and
        // Scene own the live role and consent. A replaced peer cannot bind.
        let peer = u32::try_from(uid)
            .ok()
            .and_then(current_peer)
            .filter(|peer| {
                peer.player.epoch == epoch && peer.player.slot == slot && peer.mod_session_active()
            })
            .ok_or(AccountFailure(409, "game_session_inactive"))?;
        if revoke {
            self.revoke(scene, &peer, &module_id).map_err(account_failure)?;
            return Ok((200, json!({"revoked": true})));
        }
        let ticket = self
            .issue(
                scene,
                &peer,
                p::RequestRoleBindTicket {
                    module_id,
                    requested: vec![Capability::ChatPublicSend as i32],
                },
            )
            .map_err(account_failure)?;
        Ok((
            200,
            json!({
                "ticket": hex::encode(ticket.ticket),
                "expires_in_ms": ticket.expires_in_ms,
                "session_generation": epoch.to_string(),
            }),
        ))
    }

    pub(crate) fn open(mods: &crate::mods::Mods) -> anyhow::Result<Option<Self>> {
        let Some(config) = Config::load()? else {
            return Ok(None);
        };
        anyhow::ensure!(
            !mods.conflicts(&CONTROL_IDS),
            "a configured OFSF_MODS route already uses a Mod extension control number"
        );
        anyhow::ensure!(
            CONTROL_IDS
                .iter()
                .all(|&id| !crate::message_ids::is_builtin(id)),
            "Mod extension control numbers overlap the original game protocol"
        );
        let mut resume_key = [0; 32];
        OsRng.fill_bytes(&mut resume_key);
        Ok(Some(Self {
            config,
            pending: Mutex::default(),
            listening: AtomicBool::new(false),
            resume_key,
        }))
    }

    fn issue(
        &self,
        scene: &Scene,
        peer: &Peer,
        req: p::RequestRoleBindTicket,
    ) -> Result<p::RoleBindTicket, Failure> {
        if !valid_id(&req.module_id) || req.requested.is_empty() || req.requested.len() > 4 {
            return Err(failure(ErrorCode::InvalidArgument));
        }
        if req.module_id != self.config.module {
            return Err(failure(ErrorCode::PermissionDenied));
        }
        if !self.listening.load(Ordering::Acquire) {
            return Err(failure(ErrorCode::Unavailable));
        }
        let mut bits = 1 << Capability::RoleBind as u8;
        for raw in req.requested {
            let cap = Capability::try_from(raw)
                .ok()
                .filter(|cap| *cap != Capability::Unspecified)
                .ok_or_else(|| failure(ErrorCode::InvalidArgument))?;
            if !allows(self.config.allowed, cap) {
                return Err(failure(ErrorCode::PermissionDenied));
            }
            bits |= 1 << cap as u8;
        }
        let mut pending = self.pending.lock().unwrap();
        pending.discard_role(peer);
        let now = Instant::now();
        if pending.tokens.len() >= MAX_PENDING_TICKETS {
            pending.purge(now);
        }
        if pending.tokens.len() >= MAX_PENDING_TICKETS {
            return Err(failure(ErrorCode::Overloaded));
        }
        let consent = scene.mod_consent(peer, bits)?;
        let mut bytes = [0; 32];
        loop {
            OsRng.fill_bytes(&mut bytes);
            if !pending.tokens.contains_key(&bytes) {
                break;
            }
        }
        let ticket = Ticket {
            peer: peer.clone(),
            capabilities: bits,
            consent,
            deadline: now + Duration::from_millis(TICKET_MS.into()),
        };
        pending.roles.insert(ticket.role(), bytes);
        pending.tokens.insert(bytes, ticket);
        Ok(p::RoleBindTicket {
            ticket: bytes.to_vec(),
            expires_in_ms: TICKET_MS,
        })
    }

    fn revoke(&self, scene: &Scene, peer: &Peer, module: &str) -> Result<p::Cancelled, Failure> {
        if !valid_id(module) {
            return Err(failure(ErrorCode::InvalidArgument));
        }
        if module != self.config.module {
            return Err(failure(ErrorCode::PermissionDenied));
        }
        let mut pending = self.pending.lock().unwrap();
        scene.mod_consent(peer, 0)?;
        pending.discard_role(peer);
        Ok(p::Cancelled {})
    }

    fn bind(
        &self,
        scene: &Scene,
        ticket: &[u8],
    ) -> Result<(Ticket, Vec<p::PublicChatSendScope>), Failure> {
        let bytes: &[u8; 32] = ticket
            .try_into()
            .map_err(|_| failure(ErrorCode::InvalidArgument))?;
        let ticket = self
            .pending
            .lock()
            .unwrap()
            .remove(bytes)
            .filter(|t| t.deadline > Instant::now())
            .ok_or_else(|| failure(ErrorCode::BindRequired))?;
        let scopes =
            scene.with_mod_role(&ticket.peer, ticket.consent, Capability::RoleBind, |role| {
                Ok(role.scopes())
            })?;
        Ok((ticket, scopes))
    }

    /// Consume one normal, single-use role binding. Only the authenticated
    /// peer and revocable consent survive, never the raw credential.
    pub(crate) fn deck_role(&self,scene:&Scene,bytes:&[u8])->Option<(Peer,u64)> {
        let (bound,_) = self.bind(scene,bytes).ok()?;
        Some((bound.peer,bound.consent))
    }

    pub(crate) fn game_control(
        &self,
        scene: &Scene,
        peer: &Peer,
        req: &Packet,
    ) -> io::Result<bool> {
        match req.msg_id {
            REQUEST_TICKET => {
                use p::role_bind_ticket_reply::Result as R;
                let outcome = p::RequestRoleBindTicket::decode(req.body.clone())
                    .map_err(|_| failure(ErrorCode::InvalidArgument))
                    .and_then(|r| self.issue(scene, peer, r))
                    .map_or_else(R::Failure, R::Ticket);
                peer.send(
                    REPLY_TICKET,
                    req.packet_id,
                    p::RoleBindTicketReply {
                        result: Some(outcome),
                    }
                    .encode_to_vec()
                    .into(),
                )?;
            }
            REVOKE_CONSENT => {
                use p::role_bind_consent_revoked::Result as R;
                let outcome = p::RevokeRoleBindConsent::decode(req.body.clone())
                    .map_err(|_| failure(ErrorCode::InvalidArgument))
                    .and_then(|r| self.revoke(scene, peer, &r.module_id))
                    .map_or_else(R::Failure, R::Revoked);
                peer.send(
                    REPLY_REVOKE,
                    req.packet_id,
                    p::RoleBindConsentRevoked {
                        result: Some(outcome),
                    }
                    .encode_to_vec()
                    .into(),
                )?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub(crate) async fn run(
        runtime: std::sync::Arc<crate::runtime::Runtime>,
        stop: tokio::sync::watch::Receiver<bool>,
    ) {
        #[cfg(windows)]
        {
            let service = runtime
                .mod_extension
                .as_ref()
                .expect("extension configured");
            let mut expiry_stop = stop.clone();
            tokio::join!(windows::run(runtime.clone(), stop), async {
                loop {
                    tokio::select! {
                        _ = expiry_stop.changed() => break,
                        _ = tokio::time::sleep(Duration::from_secs(2)) => {
                            service.pending.lock().unwrap().purge(Instant::now());
                        }
                    }
                }
            });
        }
        #[cfg(not(windows))]
        let _ = (runtime, stop);
    }
}
