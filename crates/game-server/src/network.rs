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

mod delay;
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
    fn local_launcher(
        &self,
        _socket: crate::accounts::seats::Endpoints,
        _req: &VerifyLoginTokenReq,
    ) -> impl Future<Output = io::Result<Option<Player>>> + Send {
        std::future::ready(Ok(None))
    }
    /// Promote the reserved SQL epoch only after the prior owner has finished
    /// all dispatch and cleanup. A timed-out takeover never becomes active.
    fn activate(&self, _player: &Player) -> impl Future<Output = io::Result<bool>> + Send {
        std::future::ready(Ok(true))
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

/// A room publishes identical network bytes to each recipient. Translate identities
/// once for the room and still charge each recipient's own queue independently.
pub(crate) struct Broadcast {
    msg_id: u32,
    body: Bytes,
}
impl Broadcast {
    /// The producer has already resolved the IDs in this message to native IDs.
    pub(crate) fn from_wire_ids(msg_id: u32, body: Bytes) -> Self {
        Self { msg_id, body }
    }
    pub(crate) fn new(msg_id: u32, body: Bytes) -> io::Result<Self> {
        let body = crate::identities::packet(msg_id, body, crate::identities::Direction::Output)?;
        Ok(Self { msg_id, body })
    }
    pub(crate) fn offer(&self, peer: &Peer) {
        // enqueue closes a pressured stream itself. A publisher-side encoding
        // error is independent of the health of this recipient's socket.
        let _ = self.try_offer(peer);
    }
    pub(crate) fn try_offer(&self, peer: &Peer) -> io::Result<bool> {
        peer.enqueue(self.msg_id, 0, self.body.clone())
    }
    pub(crate) fn fits_wire(&self) -> bool {
        self.body.len() <= wire::MAX_BODY
    }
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

/// Off-path management sample. Normal packet processing only uses the existing
/// semaphores; no stats mutex or shared counter is added to ordinary delivery.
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
    current_peer(uid).is_some_and(|p| !*p.closed.borrow())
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
    pong_queued_at: Option<Instant>,
    // Capacity is charged until the entire frame is written.
    _peer_bytes: Reservation,
    _capacity: Charge,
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
    draining: Arc<AtomicBool>,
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
        !*self.closed.borrow() && !self.draining.load(Ordering::Acquire)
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
        let (closed, _) = watch::channel(false);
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
                draining: Arc::new(AtomicBool::new(false)),
                bytes: ByteBudget::new(PEER_BYTES),
                total,
                control: ByteBudget::new(CONTROL_BYTES),
            },
            rx,
        )
    }

    /// Never wait on a recipient's socket from a scene or another player's task.
    /// Overflow disconnects the lagging stream, preserving order until close.
    pub fn send(&self, msg_id: u32, packet_id: u32, body: Bytes) -> io::Result<()> {
        let body = crate::identities::packet(msg_id, body, crate::identities::Direction::Output)?;
        self.enqueue(msg_id, packet_id, body).map(|_| ())
    }
    /// Foreign visitors never receive a control reserve and cannot close the
    /// native socket. Skip congested viewers before doing any translation.
    pub(crate) fn partner_frame(&self, msg_id: u32, body: Bytes) -> bool {
        self.partner_frames(&[(msg_id, body)])
    }
    /// Both parts of a visitor delta share one screen baseline. Reserve the
    /// whole batch before publishing either part. Every early return releases
    /// the queue slots and any byte charges already acquired.
    pub(crate) fn partner_frames(&self, frames: &[(u32, Bytes)]) -> bool {
        match frames {
            [] => return true,
            [(1206 | 1208 | 1936, _)] | [(1208, _), (1206, _)] => {}
            _ => return false,
        }
        let floor = self.queue.max_capacity() / 2;
        if self.queue.capacity() < floor + frames.len() {
            return false;
        }
        let Ok(slots) = self.queue.try_reserve_many(frames.len()) else {
            return false;
        };
        if self.queue.capacity() < floor {
            return false;
        }
        let mut pending = [None, None];
        for (&(msg_id, ref body), slot) in frames.iter().zip(&mut pending) {
            // Preserve the single-frame watermarks, including the charge of
            // the first frame when admitting the second.
            if body.len() > 64 * 1024
                || self.bytes.available_permits() < PEER_BYTES * 3 / 4
                || self.total.available_permits() < OUTPUT_BYTES / 2
            {
                return false;
            }
            let Ok(Some(body)) =
                crate::profile::roster::peer_packet(msg_id, &self.resource_version, body.clone())
            else {
                return false;
            };
            let weight = (body.len() + 32) as u32;
            let Some(local) = self.bytes.reserve(weight) else { return false };
            let Some(capacity) = self.total.charge(self.player.uid, weight) else { return false };
            *slot = Some(Outbound {
                packet: Packet { msg_id, packet_id: 0, body },
                pong_queued_at: None,
                _peer_bytes: local,
                _capacity: capacity,
            });
        }
        if *self.closed.borrow() || self.draining.load(Ordering::Acquire) {
            return false;
        }
        for (slot, packet) in slots.zip(pending.into_iter().flatten()) {
            slot.send(packet);
        }
        true
    }
    fn enqueue(&self, msg_id: u32, packet_id: u32, body: Bytes) -> io::Result<bool> {
        if msg_id == 0 || body.len() > wire::MAX_BODY {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if *self.closed.borrow() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        // A player who already requested logout no longer receives room broadcasts.
        // Let publishers finish normally so they cannot cancel the terminal write.
        if self.draining.load(Ordering::Acquire) {
            return Ok(false);
        }
        let Some(body) = crate::profile::roster::peer_packet(msg_id, &self.resource_version, body)? else {
            return Ok(false);
        };
        if msg_id == 1010 {
            if self.draining.swap(true, Ordering::AcqRel) {
                return Ok(false);
            }
            self.invalidate_mod_authority();
        }
        let weight = (body.len() + 32) as u32;
        let queued = (|| {
            let local = self.bytes.reserve(weight)?;
            // Bulk data cannot consume another socket's small control reserve.
            // Both paths still enter the same FIFO and obey the peer byte cap.
            let capacity = self.total.charge(self.player.uid, weight).or_else(|| {
                if weight <= CONTROL_FRAME
                    && matches!(msg_id, 1002 | 1004 | 1008 | 1010 | 1212 | 1214)
                {
                    self.control.reserve(weight).map(Charge::one)
                } else {
                    None
                }
            })?;
            self.queue
                .try_send(Outbound {
                    pong_queued_at: (msg_id == 1008).then(Instant::now),
                    packet: Packet {
                        msg_id,
                        packet_id,
                        body,
                    },
                    _peer_bytes: local,
                    _capacity: capacity,
                })
                .ok()
        })();
        if queued.is_none() {
            if msg_id != 1010 && self.draining.load(Ordering::Acquire) {
                return Ok(false);
            }
            if self.mark_closed() {
                PRESSURE_CLOSES.fetch_add(1, Ordering::Relaxed);
            }
            return Err(io::ErrorKind::WouldBlock.into());
        }
        Ok(true)
    }

    pub fn disconnect(&self) {
        self.mark_closed();
    }

    pub(crate) fn is_disconnected(&self) -> bool {
        *self.closed.borrow()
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
        || os.as_bytes().windows(7).any(|s| s.eq_ignore_ascii_case(b"android"))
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

fn next_sequence(msg_id: u32, seq: &mut u32) -> u32 {
    if matches!(msg_id, 1002 | 1004 | 1006 | 1008) {
        return 0;
    }
    let current = *seq;
    *seq = seq.wrapping_add(1).max(1);
    current
}

async fn write_batch<W: AsyncWrite + Unpin>(
    writer: &mut W,
    frames: &[Outbound],
    seq: &mut u32,
    small: &mut Vec<u8>,
) -> io::Result<()> {
    // A game header contains four u32 varints. Coalesce short updates in a
    // reusable socket-local buffer; inventory snapshots keep their shared bodies.
    let footprint: usize = frames.iter().map(|f| 26 + f.packet.body.len()).sum();
    if footprint <= 2048 {
        small.clear();
        small.reserve(footprint);
        for out in frames {
            wire::append_header(small, &out.packet, next_sequence(out.packet.msg_id, seq));
            small.extend_from_slice(&out.packet.body);
        }
        return writer.write_all(small).await;
    }
    // Retain zero-copy bodies for larger batches. Reuse one header buffer
    // instead of allocating one Vec per frame on every busy socket.
    small.clear();
    small.reserve(frames.len() * 26);
    let mut ends = [0usize; WRITE_BATCH];
    for (i, out) in frames.iter().enumerate() {
        wire::append_header(small, &out.packet, next_sequence(out.packet.msg_id, seq));
        ends[i] = small.len();
    }
    let mut slices = Vec::with_capacity(frames.len() * 2);
    let mut start = 0;
    for (end, out) in ends.into_iter().zip(frames) {
        slices.push(IoSlice::new(&small[start..end]));
        start = end;
        if !out.packet.body.is_empty() {
            slices.push(IoSlice::new(&out.packet.body));
        }
    }
    let mut tail = slices.as_mut_slice();
    while !tail.is_empty() {
        let n = writer.write_vectored(tail).await?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        IoSlice::advance_slices(&mut tail, n);
    }
    Ok(())
}

async fn writer<W: AsyncWrite + Unpin>(
    mut socket: W,
    mut outgoing: mpsc::Receiver<Outbound>,
    mut close: watch::Receiver<bool>,
    write_timeout: Duration,
) -> io::Result<()> {
    let mut sequence = 1;
    let mut batch = Vec::with_capacity(WRITE_BATCH);
    let mut small = Vec::new();
    loop {
        let received = tokio::select! {
            biased;
            _ = stopped(&mut close) => break,
            n = outgoing.recv_many(&mut batch, WRITE_BATCH) => n,
        };
        if received == 0 {
            break;
        }
        // Native logout is the final accepted frame. A concurrent broadcaster
        // may already have passed admission when it was enqueued.
        let final_frame = batch.iter().position(|frame| frame.packet.msg_id == 1010);
        if let Some(i) = final_frame {
            batch.truncate(i + 1);
            outgoing.close();
        }
        // Finish a batch already handed to the transport at a frame boundary.
        // A blocked writer still releases its permits within the write timeout.
        let started = Instant::now();
        let result = timeout(write_timeout, async {
            write_batch(&mut socket, &batch, &mut sequence, &mut small).await?;
            socket.flush().await?;
            if final_frame.is_some() {
                socket.shutdown().await?;
            }
            Ok::<_, io::Error>(())
        })
        .await;
        let finished = Instant::now();
        delay::WRITE.record(batch[0].packet.msg_id, finished.duration_since(started));
        for queued_at in batch.iter().filter_map(|frame| frame.pong_queued_at) {
            delay::PONG_QUEUE.record(1008, started.duration_since(queued_at));
            delay::pong_complete(finished.duration_since(queued_at), matches!(result, Ok(Ok(()))));
        }
        result??;
        batch.clear();
        if final_frame.is_some() {
            break;
        }
    }
    Ok(())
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

async fn gameplay<R: GameRuntime, S: AsyncRead + Unpin>(
    runtime: &R,
    server: &Server,
    lane: &SessionGate,
    peer: &mut Peer,
    reader: &mut S,
    mut shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    let mut close = peer.closed.subscribe();
    let deadline = Instant::now() + HELLO;
    let mut logged_in = false;
    let mut prelogin_reads = 0;
    let mut last_heartbeat = None;
    let mut traffic = crate::moderation::Ingress::default();
    loop {
        let deadline = if logged_in {
            Instant::now() + IDLE
        } else {
            deadline
        };
        let (mut packet, _memory) = tokio::select! {
            biased;
            _ = stopped(&mut close) => return Ok(()),
            _ = stopped(&mut shutdown) => return Ok(()),
            result = timeout_at(deadline, wire::read(reader, &server.input)) => result??,
        };
        let ready = Instant::now();
        if logged_in && traffic.disconnect(peer.player.uid, packet.msg_id, ready) {
            peer.disconnect();
            return Ok(());
        }
        // An idle old socket can still acknowledge its own clock while PG is
        // resolving ownership. Pending HUD publication stays on its next normal
        // tick if it remains the owner. No gameplay state crosses this gate.
        let _dispatch = if logged_in && packet.msg_id == 1007 {
            if let Some(previous) = last_heartbeat.replace(ready) {
                delay::ping_interval(ready.saturating_duration_since(previous));
            }
            match lane.try_lock() {
                Ok(guard) => guard,
                Err(_) => {
                    pong(peer, &packet)?;
                    continue;
                }
            }
        } else {
            tokio::select! {
                biased;
                _=stopped(&mut close)=>return Ok(()),
                _=stopped(&mut shutdown)=>return Ok(()),
                permit=lane.lock()=>permit,
            }
        };
        if *close.borrow() {
            return Ok(());
        }
        delay::SESSION_GATE.record(packet.msg_id, ready.elapsed());
        packet.body = crate::identities::packet(
            packet.msg_id,
            packet.body,
            crate::identities::Direction::Input,
        )?;
        if logged_in {
            // Finish an already running authority transaction before a new
            // session for this UID is allowed to enter the room.
            let logout = packet.msg_id == 1009;
            let message = packet.msg_id;
            let started = Instant::now();
            let result = async {
                runtime.dispatch(peer, packet).await?;
                if peer.prayer_notices.load(Ordering::Acquire) {
                    runtime.flush_committed(peer).await?;
                }
                Ok::<_, io::Error>(())
            }
            .await;
            delay::DISPATCH.record(message, started.elapsed());
            result?;
            if logout {
                crate::moderation::admission(peer.player.uid, 1009);
                // Logout has revoked this epoch's grant. A blocked final write
                // must not hold the dispatch gate against a fresh login.
                drop(_dispatch);
                // Writer closes only after the ordered 1010 was written, or
                // when its bounded I/O deadline or a socket error is reached.
                timeout(WRITE_TIMEOUT, stopped(&mut close)).await?;
                return Ok(());
            }
        } else if packet.msg_id == auth::LOGIN_REQ {
            let request =
                PlayerLoginReq::decode(packet.body).map_err(|_| io::ErrorKind::InvalidData)?;
            peer.client_version = version_label(request.client_version);
            peer.resource_version = resource_label(request.resource_version, peer.player.explorer);
            peer.recover_initial_roster = recover_initial_roster(&request.os_name);
            let (scene, channel) =
                timeout_at(deadline, runtime.login_location(peer, request.is_reconnect)).await??;
            let profile = Arc::make_mut(&mut peer.player);
            profile.scene = scene;
            profile.channel = channel;
            server.active.lock().expect("owner registry").refresh(peer);
            peer.send(
                auth::LOGIN_RSP,
                packet.packet_id,
                auth::logged_in(&peer.player),
            )?;
            logged_in = true;
        } else if packet.msg_id == auth::ARCHIVE_REQ && prelogin_reads < 32 {
            prelogin_reads += 1;
            timeout_at(deadline, runtime.dispatch(peer, packet)).await??;
        } else {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
}

async fn connection<
    R: GameRuntime,
    S: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
>(
    mut reader: S,
    mut w: W,
    public_ticket: Option<(u32, String)>,
    endpoints: Option<crate::accounts::seats::Endpoints>,
    server: Arc<Server>,
    runtime: Arc<R>,
    mut shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    let auth_deadline = Instant::now() + HELLO;
    // Bound the untrusted read, but do not discard a SQL reservation mid-COMMIT.
    // A late reservation still fails the deadline check before promotion below,
    // and now goes through the normal release of its own resume epoch.
    let (packet_id, player, profile_token, channel) = if let Some((id, token)) = public_ticket {
        let player = runtime.consume_ticket(&token, None).await?;
        (id, player, fingerprint(&token), None)
    } else {
        let (packet, _memory) = tokio::select! {
            biased;
            _ = stopped(&mut shutdown) => return Ok(()),
            result = timeout_at(auth_deadline, wire::read(&mut reader, &server.input)) => result??,
        };
        if packet.msg_id != auth::VERIFY_REQ {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let req =
            VerifyLoginTokenReq::decode(packet.body).map_err(|_| io::ErrorKind::InvalidData)?;
        let profile = fingerprint(&req.login_token);
        if let Some(socket) = endpoints.filter(|_| {
            (crate::accounts::seats::enabled() || crate::accounts::sdk::enabled())
                && !req.login_token.starts_with("oft_")
                && !req.login_token.starts_with("ofh_")
        }) {
            let player = timeout_at(auth_deadline, runtime.local_launcher(socket, &req)).await??;
            (
                packet.packet_id,
                player,
                profile,
                Some((req.sdk_uid, req.account_type, req.os)),
            )
        } else {
            let slot = (!req.sdk_uid.is_empty()).then_some(req.sdk_uid.as_str());
            let player = if req.login_token.is_empty()
                || req.login_token.len() > 1024
                || req.sdk_uid.len() > 256
            {
                None
            } else {
                runtime.consume_ticket(&req.login_token, slot).await?
            };
            (
                packet.packet_id,
                player.filter(|p| slot.is_none_or(|s| s == p.slot)),
                profile,
                None,
            )
        }
    };
    async fn reject<W: AsyncWrite + Unpin>(w: &mut W, packet_id: u32) -> io::Result<()> {
        let denied = Packet {
            msg_id: auth::VERIFY_RSP,
            packet_id,
            body: auth::verified(None),
        };
        let mut frame = wire::header(&denied, 0);
        frame.extend_from_slice(&denied.body);
        timeout(HELLO, async {
            w.write_all(&frame).await?;
            w.flush().await
        })
        .await??;
        Ok(())
    }
    let Some(player) = player else {
        return reject(&mut w, packet_id).await;
    };
    let uid = player.uid;
    let generation = server.generation.fetch_add(1, Ordering::Relaxed);
    let (mut peer, outgoing) = Peer::new(player, generation, server.output.clone());
    peer.profile_token = profile_token;
    let lane = server.active.lock().expect("owner registry").reserve(&peer);
    let handoff = if let Some(lane) = &lane {
        tokio::select! {
            _=stopped(&mut shutdown)=>None,
            guard=timeout_at(auth_deadline.min(Instant::now()+HANDOFF),lane.clone().lock_owned())=>guard.ok(),
        }
    } else {
        None
    };
    // Ticket reservation does not disturb a live client. While this guard is
    // held, existing dispatch has finished and the old client's next packet
    // waits. A failed promotion releases it back to the same client.
    let latest = server
        .active
        .lock()
        .expect("owner registry")
        .by_uid
        .get(&uid)
        .is_some_and(|o| o.revision == generation);
    let activated = handoff.is_some()
        && latest
        && !*shutdown.borrow()
        && Instant::now() < auth_deadline
        // Once SQL promotion starts, its transaction result decides ownership.
        // A local timer must not cancel a future whose UPDATE can still commit.
        // The database bounds lock/statement/acquisition time independently.
        && matches!(runtime.activate(&peer.player).await, Ok(true));
    if !activated {
        drop(handoff);
        let (result, ()) = tokio::join!(reject(&mut w, packet_id), runtime.disconnected(&peer));
        server
            .active
            .lock()
            .expect("owner registry")
            .forget_idle(uid);
        return result;
    }
    let lane = lane.expect("activated reservation");
    let previous = server
        .active
        .lock()
        .expect("owner registry")
        .by_uid
        .get_mut(&uid)
        .expect("reserved owner")
        .active
        .replace(peer.clone());
    if let Some(old) = &previous {
        old.disconnect();
    }
    let writer_close = peer.closed.clone();
    let writer_authority = peer.mod_authority.clone();
    let close = writer_close.subscribe();
    let pump = tokio::spawn(async move {
        let result = writer(w, outgoing, close, WRITE_TIMEOUT).await;
        if !writer_close.send_replace(true) {
            if let Some(authority) = writer_authority.get() {
                authority.invalidate();
            }
        }
        result
    });
    let verified = peer.send(
        auth::VERIFY_RSP,
        packet_id,
        auth::verified_channel(&peer.player, channel),
    );
    // The successful replacement owns cleanup of the previous session. The
    // retired reader sees a different owner and cannot clean it a second time.
    if let Some(old) = previous {
        runtime.disconnected(&old).await;
    }
    drop(handoff);
    let result = match verified {
        Ok(()) => {
            gameplay(
                runtime.as_ref(),
                &server,
                &lane,
                &mut peer,
                &mut reader,
                shutdown,
            )
            .await
        }
        Err(e) => Err(e),
    };
    peer.disconnect();
    let _release = lane.lock().await;
    let owned = {
        let mut registry = server.active.lock().expect("owner registry");
        registry
            .by_uid
            .get_mut(&uid)
            .and_then(|o| {
                if o.active
                    .as_ref()
                    .is_some_and(|p| p.generation == generation)
                {
                    o.active.take()
                } else {
                    None
                }
            })
            .is_some()
    };
    if owned {
        runtime.disconnected(&peer).await;
    }
    server
        .active
        .lock()
        .expect("owner registry")
        .forget_idle(uid);
    drop(_release);
    drop(lane);
    // The writer owns its bounded final batch, never live game authority.
    // Drain it only after cleanup and ticket release have finished.
    let _ = pump.await;
    result
}

#[cfg(test)]
pub async fn serve<R: GameRuntime>(
    listener: TcpListener,
    runtime: Arc<R>,
    max_connections: usize,
    shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    if max_connections == 0 || max_connections > Semaphore::MAX_PERMITS {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    serve_with_admission(
        listener,
        runtime,
        rebuild_gateway::Admission::new(max_connections, 0),
        shutdown,
    )
    .await
}
#[cfg(test)]
pub async fn serve_with_admission<R: GameRuntime>(
    listener: TcpListener,
    runtime: Arc<R>,
    admissions: Arc<rebuild_gateway::Admission>,
    shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    let server = Server::shared(&admissions);
    serve_tcp(listener, runtime, server, admissions, shutdown).await
}

pub(crate) async fn serve_tls<R: GameRuntime>(
    mut reader: rebuild_gateway::GameRead,
    writer: rebuild_gateway::GameWrite,
    runtime: Arc<R>,
    server: Arc<Server>,
    admissions: Arc<rebuild_gateway::Admission>,
    mut shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    let ticket = tokio::select! {
        biased;
        _=stopped(&mut shutdown)=>return Ok(()),
        result=rebuild_gateway::native_ticket(&mut reader)=>result?,
    };
    let Some(_slot) = admissions.game() else {
        FULL_ADMISSIONS.fetch_add(1, Ordering::Relaxed);
        return Ok(());
    };
    connection(
        reader,
        writer,
        Some(ticket),
        None,
        server,
        runtime,
        shutdown,
    )
    .await
}

pub(crate) async fn serve_tcp<R: GameRuntime>(
    listener: TcpListener,
    runtime: Arc<R>,
    server: Arc<Server>,
    admissions: Arc<rebuild_gateway::Admission>,
    mut shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = stopped(&mut shutdown) => break,
            Some(_) = tasks.join_next(), if !tasks.is_empty() => (),
            accepted = listener.accept() => {
                let (socket, _) = accepted?;
                let Some(permit) = admissions.game() else {
                    FULL_ADMISSIONS.fetch_add(1,Ordering::Relaxed);
                    continue;
                };
                let srv = server.clone();
                let rt = runtime.clone();
                let stop = shutdown.clone();
                tasks.spawn(async move {
                    let _permit = permit;
                    if socket.set_nodelay(true).is_ok(){
                        let endpoints=socket.peer_addr().ok().zip(socket.local_addr().ok());
                        let (r,w)=socket.into_split();
                        let _ = connection(BufReader::with_capacity(4096,r),w,None,endpoints,srv,rt,stop).await;
                    }
                });
            }
        }
    }
    drop(listener);
    while tasks.join_next().await.is_some() {}
    Ok(())
}

#[cfg(test)]
#[path = "network/tests.rs"]
mod tests;
