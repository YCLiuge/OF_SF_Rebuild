//! Admission to a single recipient FIFO. Keep byte reservations with queued frames.
use super::*;
use std::num::NonZeroU64;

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
    /// Each peer gets its normal nonblocking offer immediately. Publish the
    /// admission counters once per room broadcast, including skipped peers.
    #[inline]
    pub(crate) fn offer_many<'a>(
        &self,
        peers: impl Iterator<Item = (&'a Peer, &'a Broadcast)>,
    ) -> usize {
        delivery::fanout(
            self.msg_id,
            peers.map(|(peer, frame)| {
                (
                    frame.msg_id,
                    peer.enqueue_inner(frame.msg_id, 0, frame.body.clone(), None),
                )
            }),
        )
    }
    #[inline]
    pub(crate) fn observe_many<'a>(
        &self,
        peers: impl Iterator<Item = (&'a Peer, Option<NonZeroU64>)>,
    ) -> usize {
        debug_assert_eq!(self.msg_id, 1206);
        delivery::fanout(
            self.msg_id,
            peers.map(|(peer, group)| {
                (
                    self.msg_id,
                    peer.enqueue_inner(self.msg_id, 0, self.body.clone(), group),
                )
            }),
        )
    }
    pub(crate) fn fits_wire(&self) -> bool {
        self.body.len() <= wire::MAX_BODY
    }
}

impl Peer {
    /// Never wait on a recipient's socket from a scene or another player's task.
    /// Overflow disconnects the lagging stream, preserving order until close.
    pub fn send(&self, msg_id: u32, packet_id: u32, body: Bytes) -> io::Result<()> {
        self.send_tracked(msg_id, packet_id, body).map(|_| ())
    }
    /// A snapshot may only advance the visitor's baseline if it was queued.
    pub(crate) fn send_tracked(
        &self,
        msg_id: u32,
        packet_id: u32,
        body: Bytes,
    ) -> io::Result<bool> {
        let body = crate::identities::packet(msg_id, body, crate::identities::Direction::Output)?;
        self.enqueue(msg_id, packet_id, body)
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
        let queued = self.queue_partner_batch(frames);
        for &(id, _) in frames {
            delivery::admission(id, &Ok(queued));
        }
        queued
    }

    fn queue_partner_batch(&self, frames: &[(u32, Bytes)]) -> bool {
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
            let Some(local) = self.bytes.reserve(weight) else {
                return false;
            };
            let Some(capacity) = self.total.charge(self.player.uid, weight) else {
                return false;
            };
            *slot = Some(Outbound {
                packet: Packet {
                    msg_id,
                    packet_id: 0,
                    body,
                },
                observation: Observation::default(),
                _peer_bytes: local,
                _capacity: capacity,
            });
        }
        if self.is_disconnected() || self.output.draining.load(Ordering::Acquire) {
            return false;
        }
        // Start queue timing only after the entire delta has passed admission.
        for (slot, mut frame) in slots.zip(pending.into_iter().flatten()) {
            frame.observation = Observation::timestamp(frame.packet.msg_id, None);
            slot.send(frame);
        }
        true
    }
    fn enqueue(&self, msg_id: u32, packet_id: u32, body: Bytes) -> io::Result<bool> {
        let result = self.enqueue_inner(msg_id, packet_id, body, None);
        delivery::admission(msg_id, &result);
        result
    }

    fn enqueue_inner(
        &self,
        msg_id: u32,
        packet_id: u32,
        body: Bytes,
        group: Option<NonZeroU64>,
    ) -> io::Result<bool> {
        if msg_id == 0 || body.len() > wire::MAX_BODY {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if self.is_disconnected() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        // A player who already requested logout no longer receives room broadcasts.
        // Let publishers finish normally so they cannot cancel the terminal write.
        if self.output.draining.load(Ordering::Acquire) {
            return Ok(false);
        }
        let Some(body) = crate::profile::roster::peer_packet(msg_id, &self.resource_version, body)?
        else {
            return Ok(false);
        };
        if msg_id == 1010 {
            if self.output.draining.swap(true, Ordering::AcqRel) {
                return Ok(false);
            }
            self.invalidate_mod_authority();
        }
        let weight = (body.len() + 32) as u32;
        let queued = (|| {
            let local = self
                .bytes
                .reserve(weight)
                .ok_or(io::ErrorKind::WouldBlock)?;
            // Bulk data cannot consume another socket's small control reserve.
            // Both paths still enter the same FIFO and obey the peer byte cap.
            let capacity = self
                .total
                .charge(self.player.uid, weight)
                .or_else(|| {
                    if weight <= CONTROL_FRAME
                        && matches!(msg_id, 1002 | 1004 | 1008 | 1010 | 1212 | 1214)
                    {
                        self.control.reserve(weight).map(Charge::one)
                    } else {
                        None
                    }
                })
                .ok_or(io::ErrorKind::WouldBlock)?;
            // Reserve synchronously after both byte charges. On pressure, the
            // failure path carries () instead of copying a full outbound frame.
            let observation = Observation::timestamp(msg_id, group);
            let slot = self.queue.try_reserve().map_err(|error| match error {
                mpsc::error::TrySendError::Full(()) => io::ErrorKind::WouldBlock,
                mpsc::error::TrySendError::Closed(()) => io::ErrorKind::BrokenPipe,
            })?;
            slot.send(Outbound {
                observation,
                packet: Packet {
                    msg_id,
                    packet_id,
                    body,
                },
                _peer_bytes: local,
                _capacity: capacity,
            });
            Ok::<(), io::ErrorKind>(())
        })();
        if let Err(kind) = queued {
            if msg_id != 1010 && self.output.draining.load(Ordering::Acquire) {
                return Ok(false);
            }
            // A failed writer can drop the receiver before notifying the session.
            if self.mark_closed() && kind == io::ErrorKind::WouldBlock {
                PRESSURE_CLOSES.fetch_add(1, Ordering::Relaxed);
            }
            return Err(kind.into());
        }
        Ok(true)
    }
}
