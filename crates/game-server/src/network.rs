//! Native game connections. TLS front ends forward the same TCP frames over
//! loopback; the authority consumes the game ticket in either deployment.
use crate::auth::{self, Player};
use crate::proto::{PlayerLoginReq, VerifyLoginTokenReq};
use crate::wire::{self, Packet};
mod budget;
use budget::{ByteBudget, Charge, OutputBudget, Reservation};
use prost::{bytes::Bytes, Message};
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io::{self, IoSlice};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex, Weak,
};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
#[cfg(test)]
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch, Semaphore};
use tokio::task::JoinSet;
use tokio::time::{timeout, timeout_at, Instant};

mod ingress;
mod outbox;
mod session;
mod writer;
#[cfg(test)]
pub use ingress::serve;
pub(crate) use ingress::{serve_tcp, serve_tls};
pub(crate) use outbox::Broadcast;
use session::connection;
use writer::writer;
#[cfg(test)]
use writer::{next_sequence, write_batch};
mod delay;
mod delivery;
pub(crate) use delivery::ready as movement_ready;
use delivery::Observation;
pub(crate) mod perf;
pub(crate) use delay::{
    scene_snapshot, slow_stages, FurnitureStep, Heartbeat, HeartbeatStep, Transfer, TransferStep,
};

pub trait GameRuntime: Send + Sync + 'static {
    /// Return None for an invalid/expired/replayed credential. The authority
    /// consumes the ticket and resolves its owner atomically.
    fn consume_ticket(
        &self,
        token: &str,
        claimed_slot: Option<&str>,
    ) -> impl Future<Output = io::Result<Option<Player>>> + Send;
    /// Verify local credentials and issue a game ticket. Only this preparation
    /// may be cancelled by the login timer, before consume_ticket reserves SQL.
    fn local_launcher(
        &self,
        _socket: crate::accounts::seats::Endpoints,
        _req: &VerifyLoginTokenReq,
    ) -> impl Future<Output = io::Result<Option<crate::accounts::seats::LauncherTicket>>> + Send
    {
        std::future::ready(Ok(None))
    }
    /// Promote the reserved SQL epoch only after the prior owner has finished
    /// all dispatch and cleanup. A timed-out takeover never becomes active.
    fn activate(&self, _player: &Player) -> impl Future<Output = io::Result<bool>> + Send {
        std::future::ready(Ok(true))
    }
    /// Release only the rejected candidate's ticket epoch. The current owner
    /// may still be playing while this runs, even inside a dispatch transaction.
    fn release_reservation(&self, _player: &Player) -> impl Future<Output = ()> + Send {
        std::future::ready(())
    }
    fn dispatch(&self, peer: &Peer, packet: Packet) -> impl Future<Output = io::Result<()>> + Send;
    fn flush_committed(&self, _peer: &Peer) -> impl Future<Output = io::Result<()>> + Send {
        std::future::ready(Ok(()))
    }
    fn login_location(
        &self,
        peer: &Peer,
        _reconnect: bool,
    ) -> impl Future<Output = io::Result<(u32, u32)>> + Send {
        std::future::ready(Ok((peer.player.scene, peer.player.channel)))
    }
    fn disconnected(&self, peer: &Peer) -> impl Future<Output = ()> + Send;
}

const HELLO: Duration = Duration::from_secs(8);
const IDLE: Duration = Duration::from_secs(150);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const HANDOFF: Duration = Duration::from_secs(2);
const PEER_BYTES: usize = 4 * 1024 * 1024;
const INPUT_BYTES: usize = 128 * 1024 * 1024;
const OUTPUT_BYTES: usize = 256 * 1024 * 1024;
const CONTROL_BYTES: usize = 2048;
const CONTROL_FRAME: u32 = 512;
const VERSION_LABEL_BYTES: usize = 512;
const PEER_FRAMES: usize = 512;
const WRITE_BATCH: usize = 32;
static PRESSURE_CLOSES: AtomicU64 = AtomicU64::new(0);
static FULL_ADMISSIONS: AtomicU64 = AtomicU64::new(0);
static METERS: Mutex<Option<(Weak<Server>, Weak<rebuild_gateway::Admission>)>> = Mutex::new(None);

#[derive(Default)]
pub struct NetworkMetrics {
    pub used: usize,
    pub tls_connections: usize,
    pub tls_admission_rejections: u64,
    pub queued_output_bytes: usize,
    pub charged_input_bytes: usize,
    pub pressure_closes: u64,
    pub admission_rejections: u64,
}

/// Management reads are off-path. Packet delivery never takes the meters mutex.
pub fn metrics() -> NetworkMetrics {
    let meters = METERS.lock().expect("network meters");
    let Some((server, permits)) = meters.as_ref() else {
        return NetworkMetrics::default();
    };
    let (Some(server), Some(permits)) = (server.upgrade(), permits.upgrade()) else {
        return NetworkMetrics::default();
    };
    let (tls_connections, tls_admission_rejections) = permits.transport_usage();
    NetworkMetrics {
        used: permits.usage().1,
        tls_connections,
        tls_admission_rejections,
        queued_output_bytes: OUTPUT_BYTES - server.output.available_permits(),
        charged_input_bytes: INPUT_BYTES - server.input.available_permits(),
        pressure_closes: PRESSURE_CLOSES.load(Ordering::Relaxed),
        admission_rejections: FULL_ADMISSIONS.load(Ordering::Relaxed),
    }
}

pub(crate) fn current_peer(uid: u32) -> Option<Peer> {
    let server = METERS
        .lock()
        .expect("network meters")
        .as_ref()
        .and_then(|m| m.0.upgrade());
    let server = server?;
    let active = server
        .active
        .lock()
        .expect("owner registry")
        .by_uid
        .get(&uid)
        .and_then(|s| s.active.clone());
    active
}
pub fn online(uid: u32) -> bool {
    current_peer(uid).is_some_and(|p| !p.is_disconnected())
}
pub(crate) async fn acquire_owner(
    uid: u32,
) -> Result<Option<tokio::sync::OwnedMutexGuard<()>>, tokio::time::error::Elapsed> {
    let server = METERS
        .lock()
        .expect("network meters")
        .as_ref()
        .and_then(|m| m.0.upgrade());
    let gate = server.and_then(|s| {
        s.active
            .lock()
            .expect("owner registry")
            .by_uid
            .get(&uid)
            .map(|o| o.gate.clone())
    });
    match gate {
        Some(g) => timeout(HANDOFF, g.lock_owned()).await.map(Some),
        None => Ok(None),
    }
}
pub fn kick_through(uid: u32, epoch: i64) -> bool {
    current_peer(uid).is_some_and(|p| p.player.epoch <= epoch && p.mark_closed())
}

struct Outbound {
    packet: Packet,
    observation: Observation,
    // Capacity is charged until the entire frame is written.
    _peer_bytes: Reservation,
    _capacity: Charge,
}

/// Closure is a one-way event. Keep the original watch version untouched
/// so publishers can test it without taking a watch read lock per recipient.
/// The session reader and writer each use their own subscriber.
struct OutputState {
    initial: watch::Receiver<bool>,
    draining: AtomicBool,
}

#[derive(Clone)]
pub struct Peer {
    pub player: Arc<Player>,
    pub generation: u64,
    pub client_version: Arc<str>,
    pub resource_version: Arc<str>,
    /// A loading hint only. Never used for admission or resource selection.
    pub(crate) recover_initial_roster: bool,
    pub(crate) last_preference: Arc<Mutex<Option<(String, String)>>>,
    pub(crate) campaign_mail: Arc<crate::management::CampaignMail>,
    pub(crate) part_time_at: Arc<std::sync::atomic::AtomicI64>,
    pub(crate) boss_mail_at: Arc<std::sync::atomic::AtomicI64>,
    pub(crate) action_code: Arc<std::sync::atomic::AtomicU32>,
    pub(crate) secondary_receipts: Arc<crate::accounts::secondary::Receipts>,
    pub(crate) moderation: Arc<crate::moderation::SessionGuard>,
    pub(crate) gesture_receipts: Arc<crate::scene::actions::Memory>,
    pub(crate) update_warning: Arc<std::sync::atomic::AtomicI64>,
    pub(crate) field_challenge: Arc<Mutex<Option<(u32, u32, u32)>>>,
    pub(crate) active_flag: Arc<Mutex<Option<(u32, u32, u32)>>>,
    pub(crate) story_battle: Arc<crate::story::directory::prologue::Battle>,
    pub(crate) field_data: Arc<Mutex<crate::economy::life::field::Field>>,
    pub(crate) field_view: Arc<Mutex<crate::dungeon::field::Views>>,
    pub(crate) field_bests: Arc<
        Mutex<
            std::collections::HashMap<
                u32,
                std::collections::BTreeMap<u32, crate::proto::ChallengeData>,
            >,
        >,
    >,
    pub(crate) plaza_on_login: Arc<AtomicBool>,
    pub(crate) badge_effects_checked: Arc<AtomicBool>,
    pub(crate) deck_active: Arc<AtomicBool>,
    pub(crate) mp_room: Arc<std::sync::atomic::AtomicU32>,
    pub(crate) fireworks_show: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) energy_check_after: Arc<std::sync::atomic::AtomicI64>,
    pub(crate) coin_check_after: Arc<std::sync::atomic::AtomicI64>,
    pub(crate) prayer_check_after: Arc<std::sync::atomic::AtomicI64>,
    pub(crate) life_study_due: Arc<std::sync::atomic::AtomicI64>,
    pub(crate) fishing_cast: Arc<Mutex<Option<crate::economy::life::fishing::Cast>>>,
    pub(crate) consumable_deadline: Arc<std::sync::atomic::AtomicI64>,
    profile_token: Option<(usize, [u8; 32])>,
    pub(crate) prayer_active: Arc<AtomicBool>,
    pub(crate) prayer_notices: Arc<AtomicBool>,
    pub(crate) skipped_stories: Arc<Mutex<std::collections::BTreeSet<u32>>>,
    pub(crate) region_devices:
        Arc<Mutex<std::collections::BTreeMap<(u32, u32), crate::proto::AreaData>>>,
    pub(crate) activity_refresh_at: Arc<std::sync::atomic::AtomicI64>,
    pub(crate) activity_policy_version: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) sign_activity_ids: Arc<Mutex<Vec<u32>>>,
    pub(crate) newcomer_counts: Arc<Mutex<Vec<u64>>>,
    pub(crate) newcomer_next: Arc<std::sync::atomic::AtomicI64>,
    pub(crate) sandbag: Arc<Mutex<crate::economy::SandbagView>>,
    pub(crate) referrals: Arc<Mutex<crate::economy::ReferralView>>,
    pub(crate) referral_dirty: Arc<std::sync::atomic::AtomicBool>,
    queue: mpsc::Sender<Outbound>,
    closed: watch::Sender<bool>,
    mod_authority: Arc<std::sync::OnceLock<Arc<crate::scene::ModAuthority>>>,
    output: Arc<OutputState>,
    bytes: ByteBudget,
    total: Arc<OutputBudget>,
    control: ByteBudget,
}

fn fingerprint(text: &str) -> Option<(usize, [u8; 32])> {
    use sha2::{Digest, Sha256};
    (!text.is_empty() && text.chars().count() <= 180)
        .then(|| (text.len(), Sha256::digest(text.as_bytes()).into()))
}
impl Peer {
    pub(crate) fn mod_session_active(&self) -> bool {
        !self.is_disconnected() && !self.output.draining.load(Ordering::Acquire)
    }
    pub(crate) fn attach_mod_authority(&self, authority: &Arc<crate::scene::ModAuthority>) {
        self.mod_authority.get_or_init(|| authority.clone());
    }
    fn invalidate_mod_authority(&self) {
        if let Some(authority) = self.mod_authority.get() {
            authority.invalidate();
        }
    }
    fn mark_closed(&self) -> bool {
        if self.closed.send_replace(true) {
            return false;
        }
        self.invalidate_mod_authority();
        true
    }
    pub(crate) fn permits_profile_text(&self, value: &str) -> bool {
        use sha2::{Digest, Sha256};
        if !self.player.slot.is_empty() && value.contains(&self.player.slot) {
            return false;
        }
        self.profile_token.is_none_or(|(length, digest)| {
            !value
                .as_bytes()
                .windows(length)
                .any(|part| Sha256::digest(part)[..] == digest)
        })
    }
    pub fn room_team(&self) -> u32 {
        self.mp_room.load(std::sync::atomic::Ordering::Acquire)
    }
    fn new(
        player: Player,
        generation: u64,
        total: Arc<OutputBudget>,
    ) -> (Self, mpsc::Receiver<Outbound>) {
        let (queue, rx) = mpsc::channel(PEER_FRAMES);
        let (closed, initial) = watch::channel(false);
        (
            Self {
                player: Arc::new(player),
                generation,
                client_version: Arc::from(""),
                resource_version: Arc::from(""),
                recover_initial_roster: false,
                last_preference: Arc::default(),
                campaign_mail: Arc::default(),
                part_time_at: Arc::default(),
                boss_mail_at: Arc::default(),
                action_code: Arc::default(),
                secondary_receipts: Arc::default(),
                moderation: Arc::default(),
                gesture_receipts: Arc::default(),
                update_warning: Arc::default(),
                field_challenge: Arc::default(),
                field_view: Arc::default(),
                field_bests: Arc::default(),
                active_flag: Arc::default(),
                story_battle: Arc::default(),
                field_data: Arc::default(),
                plaza_on_login: Arc::default(),
                badge_effects_checked: Arc::default(),
                deck_active: Arc::default(),
                mp_room: Arc::default(),
                fireworks_show: Arc::default(),
                energy_check_after: Arc::default(),
                coin_check_after: Arc::default(),
                prayer_check_after: Arc::default(),
                life_study_due: Arc::new(std::sync::atomic::AtomicI64::new(-1)),
                fishing_cast: Arc::default(),
                consumable_deadline: Arc::default(),
                profile_token: None,
                prayer_active: Arc::default(),
                skipped_stories: Arc::default(),
                region_devices: Arc::default(),
                prayer_notices: Arc::default(),
                activity_refresh_at: Arc::default(),
                activity_policy_version: Arc::default(),
                sign_activity_ids: Arc::default(),
                newcomer_counts: Arc::default(),
                newcomer_next: Arc::default(),
                sandbag: Arc::default(),
                referrals: Arc::default(),
                referral_dirty: Arc::default(),
                queue,
                closed,
                mod_authority: Arc::default(),
                output: Arc::new(OutputState {
                    initial,
                    draining: AtomicBool::new(false),
                }),
                bytes: ByteBudget::new(PEER_BYTES),
                total,
                control: ByteBudget::new(CONTROL_BYTES),
            },
            rx,
        )
    }

    pub fn disconnect(&self) {
        self.mark_closed();
    }

    #[inline]
    pub(crate) fn is_disconnected(&self) -> bool {
        self.output.initial.has_changed().unwrap_or(true)
    }

    #[cfg(test)]
    pub fn for_test(player: Player, generation: u64) -> (Self, TestOutbox) {
        let (peer, out) = Self::new(
            player,
            generation,
            Arc::new(OutputBudget::new(OUTPUT_BYTES)),
        );
        (peer, TestOutbox(out))
    }
}

// Full login messages may carry sizable unofficial metadata. Only a short
// display/build label is retained for gameplay selection for the session's lifetime.
fn version_label(mut label: String) -> Arc<str> {
    if label.len() > VERSION_LABEL_BYTES {
        let mut end = VERSION_LABEL_BYTES;
        while !label.is_char_boundary(end) {
            end -= 1;
        }
        label.truncate(end);
    }
    Arc::from(label.as_str())
}

fn resource_label(label: String, opted_in: bool) -> Arc<str> {
    if !opted_in && crate::profile::roster::explorer_enabled(&label) {
        // Restored PC, but without the optional explorer.
        return Arc::from("5072-07-23-21-41-38");
    }
    version_label(label)
}

fn recover_initial_roster(os: &str) -> bool {
    // Some Android builds send no OS label. The game relay can also omit
    // the platform from the initial verification request.
    os.trim().is_empty()
        || os
            .as_bytes()
            .windows(7)
            .any(|s| s.eq_ignore_ascii_case(b"android"))
}

#[cfg(test)]
pub struct TestOutbox(mpsc::Receiver<Outbound>);

#[cfg(test)]
impl TestOutbox {
    pub fn try_recv(&mut self) -> Result<Packet, mpsc::error::TryRecvError> {
        self.0.try_recv().map(|out| out.packet)
    }
}

async fn stopped(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|flag| *flag).await;
}

pub(crate) fn pong(peer: &Peer, packet: &Packet) -> io::Result<()> {
    use crate::proto::{PlayerPingReq, PlayerPingRsp};
    let request = PlayerPingReq::decode(packet.body.clone()).map_err(io::Error::other)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    peer.send(
        1008,
        packet.packet_id,
        PlayerPingRsp {
            status: 1,
            client_time_ms: request.client_time_ms,
            server_time_ms: now.as_millis() as i64,
        }
        .encode_to_vec()
        .into(),
    )
}

type SessionGate = Arc<tokio::sync::Mutex<()>>;
struct Owner {
    highest: i64,
    revision: u64,
    gate: SessionGate,
    active: Option<Peer>,
}

#[derive(Default)]
struct Owners {
    by_uid: HashMap<u32, Owner>,
    retired: VecDeque<(Instant, u32, u64)>,
}

impl Owners {
    fn prune(&mut self) {
        while self
            .retired
            .front()
            .is_some_and(|(at, _, _)| at.elapsed() >= HELLO)
        {
            let (_, uid, revision) = self.retired.pop_front().expect("retired owner");
            if self.by_uid.get(&uid).is_some_and(|o| {
                o.revision == revision && o.active.is_none() && Arc::strong_count(&o.gate) == 1
            }) {
                self.by_uid.remove(&uid);
            }
        }
    }

    fn reserve(&mut self, peer: &Peer) -> Option<SessionGate> {
        self.prune();
        let slot = self.by_uid.entry(peer.player.uid).or_insert_with(|| Owner {
            highest: i64::MIN,
            revision: 0,
            gate: Arc::new(tokio::sync::Mutex::new(())),
            active: None,
        });
        if slot.highest >= peer.player.epoch {
            return None;
        }
        slot.highest = peer.player.epoch;
        slot.revision = peer.generation;
        Some(slot.gate.clone())
    }

    fn forget_idle(&mut self, uid: u32) {
        self.prune();
        if let Some(slot) = self.by_uid.get(&uid).filter(|s| s.active.is_none()) {
            self.retired.push_back((Instant::now(), uid, slot.revision));
        }
    }

    fn refresh(&mut self, peer: &Peer) {
        if let Some(stored) = self
            .by_uid
            .get_mut(&peer.player.uid)
            .and_then(|s| s.active.as_mut())
        {
            if stored.generation == peer.generation {
                *stored = peer.clone();
            }
        }
    }
}

pub(crate) struct Server {
    active: Mutex<Owners>,
    generation: AtomicU64,
    input: Arc<Semaphore>,
    output: Arc<OutputBudget>,
}

impl Server {
    pub(crate) fn shared(admissions: &Arc<rebuild_gateway::Admission>) -> Arc<Self> {
        delay::start();
        let server = Arc::new(Self::new());
        *METERS.lock().expect("network meters") =
            Some((Arc::downgrade(&server), Arc::downgrade(admissions)));
        server
    }
    fn new() -> Self {
        Self {
            active: Mutex::default(),
            generation: AtomicU64::new(1),
            input: Arc::new(Semaphore::new(INPUT_BYTES)),
            output: Arc::new(OutputBudget::new(OUTPUT_BYTES)),
        }
    }
}

#[cfg(test)]
#[path = "network/tests.rs"]
mod tests;
