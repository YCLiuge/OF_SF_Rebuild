//! Suppress only a repeated, inert native pose for other people in the plaza.
//! Ignore only clock ticks and ping in canonical, stationary captures. New
//! viewers force a full update. Self echoes and replay checks use the exact wire.
use super::*;
use std::time::{Duration, Instant};

const MAX_IDLE_BYTES: usize = 512;
const REFRESH: Duration = Duration::from_secs(1);

pub(in crate::scene) struct LastRecord {
    packet_id: u32,
    body: Bytes,
    idle: Option<Window>,
}

#[derive(Clone, Copy, PartialEq)]
struct Pose {
    lead: u32,
    pos: Option<pb::Vector3>,
    rot: Option<pb::Vector3>,
    frame_pos: Option<pb::Vector3>,
    frame_rot: Option<pb::Vector3>,
    grounded: bool,
    samples: usize,
}

#[derive(Clone, Copy)]
pub(super) struct Window {
    sent: Instant,
    audience: Option<u64>,
    pose: Pose,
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
        if self.audience == Some(audience) && now.saturating_duration_since(self.sent) < REFRESH {
            return true;
        }
        self.sent = now;
        self.audience = Some(audience);
        false
    }
}

pub(super) fn candidate(
    packet: &Packet,
    previous: Option<(Window, bool)>,
    lead: u32,
    eligible: bool,
) -> Option<Window> {
    if !eligible || packet.body.len() > MAX_IDLE_BYTES {
        return None;
    }
    if let Some((w, true)) = previous.filter(|(w, _)| w.pose.lead == lead) {
        return Some(w);
    }
    let pose = plain_idle(&packet.body, lead)?;
    if let Some((w, _)) = previous.filter(|(w, _)| w.pose == pose) {
        return Some(w);
    }
    Some(Window {
        sent: Instant::now(),
        audience: None,
        pose,
    })
}

fn plain_idle(bytes: &Bytes, lead: u32) -> Option<Pose> {
    let req = pb::PlayerSceneRecordReq::decode(bytes.clone()).ok()?;
    let data = req.data.as_ref()?;
    if !data.frame_data.is_empty()
        || !data.network_event.is_empty()
        || !data.pet_record_data_lst.is_empty()
    {
        return None;
    }
    let [actor] = data.char_recorder_data_lst.as_slice() else {
        return None;
    };
    if actor.char_id != lead || actor.data_lst.is_empty() {
        return None;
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
        return None;
    }
    // Prost drops unrecognised fields. Requiring an exact round-trip also
    // protects extensions nested in vectors, duplicate tags and custom order.
    if req.encode_to_vec().as_slice() != bytes.as_ref() {
        return None;
    }
    Some(Pose {
        lead,
        pos: actor.pos,
        rot: actor.rot,
        frame_pos: first.pos,
        frame_rot: first.rot,
        grounded: first.anime_is_grounded,
        samples: actor.data_lst.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn periodic_refresh_uses_last_publication_not_last_echo() {
        let start = Instant::now();
        let mut w = Window {
            sent: start,
            audience: Some(5),
            pose: Pose {
                lead: 1,
                pos: None,
                rot: None,
                frame_pos: None,
                frame_rot: None,
                grounded: true,
                samples: 1,
            },
        };
        for tick in 1..10 {
            assert!(w.reuse(5, start + Duration::from_millis(100 * tick)));
        }
        assert!(!w.reuse(5, start + REFRESH));
        assert!(w.reuse(5, start + REFRESH + Duration::from_millis(20)));
        assert!(!w.reuse(6, start + REFRESH + Duration::from_millis(25)));
    }
}
