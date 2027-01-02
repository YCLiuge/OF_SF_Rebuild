//! Connect a private Windows launcher login to its own Unity child. Raw game tickets use the ordinary path.
use super::*;
use crate::proto::VerifyLoginTokenReq;
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::PathBuf,
    sync::OnceLock,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
#[cfg(windows)]
mod windows;

pub(crate) type Endpoints = (SocketAddr, SocketAddr);
/// The account authority has checked this login and issued a one-use ticket.
/// No player epoch has been reserved yet.
pub(crate) struct LauncherTicket {
    pub ticket: String,
    pub slot: String,
    // Keep the existing per-seat concurrency limit through ticket consumption.
    _check: Option<tokio::sync::SemaphorePermit<'static>>,
}
impl LauncherTicket {
    pub(crate) fn new(ticket: String, slot: String) -> Self {
        Self {
            ticket,
            slot,
            _check: None,
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Owner {
    pid: u32,
    born: u64,
}
struct Seat {
    owner: Owner,
    slot: String,
    pending: String,
    until: Instant,
}
struct Seats {
    path: PathBuf,
    verify: bool,
    entries: Mutex<HashMap<u32, Seat>>,
    checks: Semaphore,
}
static SEATS: OnceLock<Seats> = OnceLock::new();
static ISSUER_REQUESTS: Semaphore = Semaphore::const_new(8);
pub(crate) fn enabled() -> bool {
    SEATS.get().is_some()
}
pub(crate) async fn verify_issuer(uid: &str, token: &str) -> bool {
    if uid.is_empty()
        || uid.len() > 128
        || !uid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._@:+-".contains(&b))
        || token.is_empty()
        || token.len() > 4096
        || token.starts_with("ofk_")
        || token.starts_with("oft_")
        || !token.bytes().all(|b| (32..127).contains(&b))
    {
        return false;
    }
    let Ok(permit)=ISSUER_REQUESTS.try_acquire()else{return false};
    let (uid, token) = (uid.to_owned(), token.to_owned());
    tokio::task::spawn_blocking(move || {let _active=permit;windows::channel(&uid,&token)})
        .await
        .unwrap_or(false)
}
pub(crate) fn configure(game: SocketAddr, http: SocketAddr) -> anyhow::Result<()> {
    if std::env::var("OF_ACCOUNT_NATIVE").as_deref() != Ok("1") {
        return Ok(());
    }
    anyhow::ensure!(
        cfg!(windows) && game.ip().is_loopback() && http.ip().is_loopback(),
        "native launcher handoff requires local Windows listeners"
    );
    let path = PathBuf::from(
        std::env::var_os("OF_PRIVATE_CLIENT_EXE")
            .ok_or_else(|| anyhow::anyhow!("missing private client executable"))?,
    );
    anyhow::ensure!(path.is_absolute(), "private client path must be absolute");
    let path = path.canonicalize()?;
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("missing private client directory"))?;
    anyhow::ensure!(
        path.file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("launcher.exe"))
            && path.is_file()
            && parent.join(".of-private-client.json").is_file(),
        "prepared private launcher.exe required"
    );
    let build = std::fs::read_to_string(parent.join("version")).unwrap_or_default();
    let verify = !matches!(build.trim(), "2026-10-21-14-06-13" | "2026-10-24-12-00-58");
    if verify {
        anyhow::ensure!(
            std::env::var("OF_QUICKSDK_VERIFY_URL").as_deref()
                == Ok("https://sdkapi-of.inutan.com/webapi/checkUserInfo"),
            "TapTap channel requires the configured official issuer"
        );
    }
    SEATS
        .set(Seats {
            path,
            verify,
            entries: Mutex::new(HashMap::new()),
            checks: Semaphore::new(4),
        })
        .map_err(|_| anyhow::anyhow!("duplicate native handoff configuration"))
}
fn denied() -> Failure {
    Failure(403, "invalid_native_handoff")
}
#[cfg(not(windows))]
mod windows {
    use super::*;
    pub(super) fn child(_: Endpoints, _: u32, _: &std::path::Path) -> Option<Owner> {
        None
    }
    pub(super) fn owner(_: Endpoints, _: &std::path::Path) -> Option<Owner> {
        None
    }
    pub(super) fn channel(_: &str, _: &str) -> bool {
        false
    }
}
pub(crate) async fn request(
    a: &Accounts,
    action: &str,
    v: Value,
    socket: Endpoints,
) -> Result<(u16, Value)> {
    if !v.is_object() || (action == "prepare" && (v.get("ticket").is_none() || !v["slot"].is_string())) {
        return Err(Failure(400, "invalid_request"));
    }
    let seats = SEATS
        .get()
        .ok_or(Failure(403, "native_account_mode_disabled"))?;
    if !socket.0.ip().is_loopback() || !socket.1.ip().is_loopback() {
        return Err(denied());
    }
    let token = field(&v, "ticket")?;
    if action == "prepare" {
        let mut out = a.launch(&json!({"slot":v["slot"],"prepare":token})).await?;
        out["ok"] = true.into();
        return Ok((200, out));
    }
    let pid = v["pid"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .filter(|p| *p != 0)
        .ok_or(Failure(400, "invalid_request"))?;
    let owner = tokio::task::spawn_blocking(move || windows::child(socket, pid, &seats.path))
        .await
        .ok()
        .flatten()
        .ok_or_else(denied)?;
    let mut entries = seats.entries.lock().await;
    let now = Instant::now();
    entries.retain(|_, s| s.until > now);
    if entries.len() >= 64 || entries.contains_key(&pid) {
        return Err(denied());
    }
    let slot:String=sqlx::query_scalar("SELECT slot FROM of_native_players JOIN of_native_tickets USING(uid) WHERE digest=$1 AND kind='login' AND expires>now()").bind(digest(token)).fetch_optional(&a.pool).await?.ok_or_else(invalid)?;
    let prepared = a.launch(&json!({"slot":slot,"prepare":token})).await?;
    entries.insert(
        pid,
        Seat {
            owner,
            slot,
            pending: field(&prepared, "pending")?.to_owned(),
            until: now + Duration::from_secs(3600),
        },
    );
    Ok((200, json!({"ok":true})))
}
pub(crate) async fn prepare_login(
    a: &Accounts,
    socket: Endpoints,
    req: &VerifyLoginTokenReq,
) -> Result<Option<LauncherTicket>> {
    let Some(seats) = SEATS.get() else {
        return Ok(None);
    };
    if !socket.0.ip().is_loopback() || !socket.1.ip().is_loopback() {
        return Ok(None);
    }
    let Ok(check) = seats.checks.try_acquire() else {
        return Ok(None);
    };
    let Some(owner) = tokio::task::spawn_blocking(move || windows::owner(socket, &seats.path))
        .await
        .ok()
        .flatten()
    else {
        return Ok(None);
    };
    let valid = |s: &Seat| s.owner == owner && s.until > Instant::now();
    if !seats
        .entries
        .lock()
        .await
        .get(&owner.pid)
        .is_some_and(valid)
    {
        return Ok(None);
    }
    if seats.verify && !verify_issuer(&req.sdk_uid, &req.login_token).await {
        return Ok(None);
    }
    let mut entries = seats.entries.lock().await;
    let Some(s) = entries.get(&owner.pid).filter(|s| valid(s)) else {
        return Ok(None);
    };
    let grant = a
        .launch(&json!({"slot":s.slot,"pending":s.pending}))
        .await?;
    let slot = s.slot.clone();
    entries.remove(&owner.pid);
    drop(entries);
    Ok(Some(LauncherTicket {
        ticket: field(&grant, "ticket")?.to_owned(),
        slot,
        _check: Some(check),
    }))
}
