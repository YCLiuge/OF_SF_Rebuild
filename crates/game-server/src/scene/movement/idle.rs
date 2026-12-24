//! Suppress only a repeated, inert native pose for other people in the plaza.
//! Never infer inactivity from position alone. Keep the original bytes, not a
//! fingerprint, and make every membership change an immediate refresh boundary.
use super::*;
use std::time::{Duration, Instant};

const MAX_IDLE_BYTES: usize = 512;
const REFRESH: Duration = Duration::from_secs(1);

pub(in crate::scene) struct LastRecord {
    packet_id: u32,
    body: Bytes,
    idle: Option<Window>,
}

#[derive(Clone, Copy)]
pub(super) struct Window {
    sent: Instant,
    audience: u64,
    // Lazily classified on the first exact repeat. Moving players never pay
    // for a second protobuf decode. A new lead requires a new full send.
    lead: u32,
    inert: Option<bool>,
}

impl LastRecord {
    pub(in crate::scene) fn reset_audience(&mut self) {
        self.idle = None;
    }

    pub(super) fn matches(&self, packet: &Packet) -> bool {
        self.body == packet.body
    }

    pub(super) fn id(&self) -> u32 {
        self.packet_id
    }

    pub(super) fn window(&self) -> Option<Window> {
        self.idle
    }

    pub(super) fn remember(
        packet: &Packet,
        mut idle: Option<Window>,
        audience: u64,
    ) -> (Option<Self>, bool) {
        if packet.body.len() > 4096 || (packet.packet_id == 0 && idle.is_none()) {
            return (None, false);
        }
        let echo_only = idle
            .as_mut()
            .is_some_and(|w| w.reuse(audience, Instant::now()));
        (
            Some(Self {
                packet_id: packet.packet_id,
                body: packet.body.clone(),
                idle,
            }),
            echo_only,
        )
    }
}

impl Window {
    fn reuse(&mut self, audience: u64, now: Instant) -> bool {
        if self.inert == Some(true)
            && self.audience == audience
            && now.saturating_duration_since(self.sent) < REFRESH
        {
            return true;
        }
        self.sent = now;
        self.audience = audience;
        false
    }
}

pub(super) fn candidate(
    packet: &Packet,
    previous: Option<Window>,
    lead: u32,
    eligible: bool,
) -> Option<Window> {
    if !eligible || packet.body.len() > MAX_IDLE_BYTES {
        return None;
    }
    if let Some(mut w) = previous.filter(|w| w.lead == lead) {
        w.inert
            .get_or_insert_with(|| plain_idle(&packet.body, lead));
        return Some(w);
    }
    Some(Window {
        sent: Instant::now(),
        audience: 0,
        lead,
        inert: None,
    })
}

fn plain_idle(bytes: &Bytes, lead: u32) -> bool {
    let Ok(req) = pb::PlayerSceneRecordReq::decode(bytes.clone()) else {
        return false;
    };
    let Some(data) = &req.data else { return false };
    if !data.frame_data.is_empty()
        || !data.network_event.is_empty()
        || !data.pet_record_data_lst.is_empty()
    {
        return false;
    }
    let [actor] = data.char_recorder_data_lst.as_slice() else {
        return false;
    };
    if actor.char_id != lead || actor.data_lst.is_empty() {
        return false;
    }
    // An idle batch can contain several samples. Do not discard a transition
    // hidden between two stationary values, any commands, or animation flags.
    let first = &actor.data_lst[0];
    if !actor.data_lst.iter().all(|f| {
        *f == pb::SyncRecorderProperty {
            sync_type: 1,
            is_static: true,
            framestamp: f.framestamp,
            pos: first.pos,
            rot: first.rot,
            anime_is_grounded: first.anime_is_grounded,
            ..Default::default()
        }
    }) {
        return false;
    }
    // Prost drops unrecognised fields. Requiring an exact round-trip also
    // protects extensions nested in vectors, duplicate tags and custom order.
    req.encode_to_vec().as_slice() == bytes.as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn periodic_refresh_uses_last_publication_not_last_echo() {
        let start = Instant::now();
        let mut w = Window {
            sent: start,
            audience: 5,
            lead: 1,
            inert: Some(true),
        };
        for tick in 1..10 {
            assert!(w.reuse(5, start + Duration::from_millis(100 * tick)));
        }
        assert!(!w.reuse(5, start + REFRESH));
        assert!(w.reuse(5, start + REFRESH + Duration::from_millis(20)));
        assert!(!w.reuse(6, start + REFRESH + Duration::from_millis(25)));
    }
}
