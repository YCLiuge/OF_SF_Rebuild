//! Admission to a single recipient FIFO. Keep byte reservations with queued frames.
use super::*;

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

impl Peer {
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
    pub(super) fn enqueue(&self, msg_id: u32, packet_id: u32, body: Bytes) -> io::Result<bool> {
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
}
