use super::*;
use crate::profile::roster;
use messages::{ActorRecord, MotionFrame, MovementActor, MovementNotice, Record, RecordReq};
mod idle;
pub(super) use idle::LastRecord;

impl Scene {
    pub(super) fn record(&self, peer: &Peer, packet: &Packet) -> io::Result<()> {
        let entry = self.entry(peer)?;
        let cursor = entry.cursor.lock().unwrap();
        let (key, room) = cursor.location.as_ref().ok_or_else(gone)?;
        let uid = peer.player.uid;
        let team = peer.room_team();
        let (lead_id, ids, previous) = {
            let room = room.lock().unwrap();
            let member = room.members.get(&uid).ok_or_else(gone)?;
            let last = member.last_record.as_ref();
            let identical = last.is_some_and(|entry| entry.matches(packet));
            if packet.packet_id != 0 && identical && last.is_some_and(|v| v.id() == packet.packet_id) {
                crate::telemetry::action_repeat(uid, 1203);
                return Ok(());
            }
            let party = member.view.team.as_ref();
            let lead_id = party
                .and_then(|team| team.char1.as_ref())
                .ok_or_else(gone)?
                .char_id;
            (
                lead_id,
                roster::LegacyTeam::ids(party),
                last.and_then(LastRecord::window).map(|w| (w, identical)),
            )
        };
        // The cursor pins this sender's room. Decode outside the room lock so
        // unrelated players can update their movement in parallel.
        let raw = RecordReq::decode(packet.body.clone()).map_err(bad)?.data;
        let record = Record::decode(raw.clone()).map_err(bad)?;
        let mut maybe_static = record.actors.len() == 1;
        let mut has_lead = false;
        let mut casts = 0u32;
        let (mut new_position, mut new_rotation) = (None, None);
        let mut explorer = ids.contains(&roster::EXPLORER);
        let mut legacy_only = ids.iter().copied().any(roster::hidden);
        // A single recorder can contain more than one sample for the same
        // character. Resolve each axis of the pose from its latest sample.
        for actor in record.actors.into_iter().rev() {
            let actor = ActorRecord::decode(actor).map_err(bad)?;
            if actor.char_id != lead_id {
                explorer |= actor.char_id == roster::EXPLORER;
                legacy_only |= roster::hidden(actor.char_id);
                continue;
            }
            // Count the controlled character only. Other party members can
            // act autonomously while the player is moving.
            casts = casts.saturating_add(skill_casts(&actor.frames));
            // Canonical stationary frames contain is_static = true (tag 3).
            // This is just a cheap rejection filter. The full check is below.
            maybe_static &= actor.frames.first().is_some_and(|f| f.contains(&0x18));
            has_lead = true;
            let (mut position, mut rotation) = (actor.pos, actor.rot);
            // Batches can report the last genuine movement in an inner sample.
            for frame in actor.frames.into_iter().rev() {
                if position.is_some() && rotation.is_some() {
                    break;
                }
                let frame = MotionFrame::decode(frame).map_err(bad)?;
                if frame.kind == 1 && !frame.stationary {
                    if position.is_none() {
                        position = frame.pos;
                    }
                    if rotation.is_none() {
                        rotation = frame.rot;
                    }
                }
            }
            if new_position.is_none() {
                new_position = position.map(pb::Vector3::decode).transpose().map_err(bad)?;
            }
            if new_rotation.is_none() {
                new_rotation = rotation.map(pb::Vector3::decode).transpose().map_err(bad)?;
            }
        }
        // Keep the entire recorder body, including unfamiliar fields and tag order;
        // the outer actor ID is supplied exclusively by this authenticated socket.
        if !peer.moderation.cast(peer, casts) {
            return Ok(());
        }
        let wire_uid = crate::identities::wire_id(uid);
        let make_notice = |raw| {
            crate::network::Broadcast::from_wire_ids(
                1206,
                wire(MovementNotice {
                    status: 1,
                    data: Some(MovementActor {
                        player_id: wire_uid,
                        data: raw,
                    }),
                }),
            )
        };
        let notice = make_notice(raw.clone());
        if !notice.fits_wire() {
            crate::telemetry::oversized_recorder(uid);
            return Ok(());
        }
        // A restored client can see the nine original IDs alongside the optional
        // explorer. Both projections start from the same immutable recorder.
        let ordinary = if explorer {
            roster::movement(&raw, &roster::LegacyTeam::from_ids(ids, true))
                .map_err(bad)?.map(make_notice)
        } else {
            None
        };
        let projected = if legacy_only {
            roster::movement(&raw, &roster::LegacyTeam::from_ids(ids, false))
                .map(|data| data.map(make_notice))
        } else {
            Ok(None)
        };
        // Only a known stationary capture can reuse a prior publication.
        // Compare outside the room lock. Never normalize the outgoing bytes.
        let idle = idle::candidate(
            packet,
            previous,
            lead_id,
            key.0 == 9999 && team == 0 && cursor.instance.is_none() && has_lead && maybe_static,
        );
        let mut room = room.lock().unwrap();
        // A Mod recorder that is opaque to legacy projection can still be
        // delivered untouched to a room containing only restored clients.
        let legacy = match projected {
            Ok(notice) => notice,
            Err(error) if room.audience(team, None).any(|member| !member.restored) => {
                return Err(bad(error))
            }
            Err(_) => None,
        };
        let revision = room.history.audience_revision();
        let member = room.members.get_mut(&uid).ok_or_else(gone)?;
        let lead = member
            .view
            .team
            .as_mut()
            .and_then(|t| t.char1.as_mut())
            .ok_or_else(gone)?;
        lead.pos = new_position.or(lead.pos);
        lead.rot = new_rotation.or(lead.rot);
        let (last, echo_only) = LastRecord::remember(packet, idle, revision);
        member.last_record = last;
        let restored = member.restored;
        if has_lead {
            cursor.ready(&room, *key, peer)?;
        }
        let recipients = if echo_only {
            // The sender's own timing and legacy projection are unchanged.
            let frame = fanout::select(peer, restored, &notice, ordinary.as_ref(), legacy.as_ref());
            frame.offer(peer);
            crate::telemetry::idle_echo(uid, previous.is_some_and(|(_, identical)| !identical));
            1
        } else {
            room.offer_views(team, None, &notice, ordinary.as_ref(), legacy.as_ref())
        };
        drop(room);
        if key.0 == 1 && cursor.instance.is_none() {
            if let Some(pos) = new_position {
                peer.story_battle.moved(peer, pos)?;
            }
        }
        crate::telemetry::room_fanout(uid, 1206, recipients);
        Ok(())
    }
}

// eUnitSyncRecorderType.操作 = 2, eUnitSyncCommandType.释放技能 = 1.
// Skip normal frames without a command tag. A custom recorder remains opaque
// if this optional observation cannot be decoded.
fn skill_casts(frames: &[Bytes]) -> u32 {
    let mut count = 0u32;
    let mut last = None;
    for raw in frames {
        if !raw.contains(&0x70) {
            continue;
        }
        let Ok(frame) = MotionFrame::decode(raw.clone()) else {
            continue;
        };
        if frame.kind == 2
            && frame.command_type == 1
            && (frame.frame_stamp == 0 || last != Some(frame.frame_stamp))
        {
            count = count.saturating_add(1);
            last = Some(frame.frame_stamp);
        }
    }
    count
}
