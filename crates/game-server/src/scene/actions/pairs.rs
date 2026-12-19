use super::*;

// Keep the status submessage intact on live broadcasts. Mods can append
// fields the generated retail ScenePlayerActionStatus does not know.
#[derive(Clone, PartialEq, Message)]
struct PlaybackRequest {
    #[prost(bytes = "bytes", tag = "1")]
    action_status: Bytes,
    #[prost(int32, tag = "2")]
    push_type: i32,
}

#[derive(Clone, PartialEq, Message)]
struct PlaybackNotice {
    #[prost(int32, tag = "1")]
    status: i32,
    #[prost(bytes = "bytes", optional, tag = "2")]
    action_status: Option<Bytes>,
    #[prost(int32, tag = "3")]
    push_type: i32,
    #[prost(uint32, tag = "4")]
    player_id: u32,
}

pub(super) struct Invitation {
    pub action: u32,
    pub expires: i64,
    pub learned: bool,
}

impl Invitation {
    pub(super) fn notice(&self, starter: u32) -> pb::SendMultipleActionNotice {
        pb::SendMultipleActionNotice {
            status: 1,
            action_id: self.action,
            from_player_id: starter,
            end_time: self.expires,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct ActivePair {
    starter: u32,
    guest: u32,
    action: u32,
    starter_clip: u32,
    guest_clip: u32,
}

impl ActivePair {
    fn start_notice(self) -> pb::SendMultipleActionCompleteNotice {
        pb::SendMultipleActionCompleteNotice {
            status: 1,
            action_id: self.action,
            from_player_id: self.starter,
            action_player_ids: vec![self.starter, self.guest],
        }
    }
    pub(super) fn accepted(self, starter: u32, guest: u32, action: u32) -> bool {
        self.starter == starter && self.guest == guest && self.owns_clip(starter, action)
    }
    pub(super) fn owns_clip(self, player: u32, id: u32) -> bool {
        id == self.action
            || id
                == if player == self.starter {
                    self.starter_clip
                } else {
                    self.guest_clip
                }
    }
}

pub(in crate::scene) fn enter_pairs(room: &Room, peer: &Peer) -> io::Result<()> {
    if peer.room_team() == 0 {
        let now = stamp() / 1000;
        for (&uid, invite) in &room.actions.invites {
            if invite.expires > now {
                if let Some(starter) = room.members.get(&uid) {
                    peer.send(
                        1970,
                        0,
                        wire(pb::SendActionNotice {
                            status: 1,
                            action_id: invite.action,
                            from_player_id: uid,
                            from_player_name: starter.view.player_name.clone(),
                            is_study: invite.learned,
                            end_time: invite.expires,
                            multiple_need_count: rules().pairs[&invite.action].need,
                        }),
                    )?;
                    peer.send(1976, 0, wire(invite.notice(uid)))?;
                    crate::telemetry::room_fanout(uid, 1970, 1);
                    crate::telemetry::room_fanout(uid, 1976, 1);
                }
            }
        }
        // Both participants index the same group. Only the new observer needs
        // the original completion packet, once, after their scene snapshot.
        for (&uid, pair) in &room.actions.active {
            if uid == pair.starter {
                peer.send(1980, 0, wire(pair.start_notice()))?;
                crate::telemetry::room_fanout(uid, 1980, 1);
            }
        }
    }
    Ok(())
}

pub(super) fn repeats(room: &Room, uid: u32, action: u32) -> bool {
    room.actions
        .invites
        .get(&uid)
        .is_some_and(|invite| invite.action == action && invite.expires * 1000 > stamp())
        || room
            .actions
            .active
            .get(&uid)
            .is_some_and(|pair| pair.owns_clip(uid, action))
        // A role's clip can arrive after its group has stopped or changed.
        // An explicit menu invitation, including a repeat of that dance, starts
        // a fresh group and must still be allowed through.
        || (room.actions.stale_clips.get(&uid).is_some_and(|ids| ids.contains(&action))
            && !rules().pairs.contains_key(&action))
        || (action == 0 && room.actions.stopped.contains(&uid))
}

pub(super) fn complete(room: &mut Room, starter: u32, guest: u32, action: u32) {
    // The accepted invitation is consumed, not cancelled. Send any previous
    // group's stop before publishing the new group's start under the room lock.
    room.actions.invites.remove(&starter);
    cancel(room, guest);
    cancel(room, starter);
    let roles = rules().pairs[&action];
    let active = ActivePair {
        starter,
        guest,
        action,
        starter_clip: roles.lead,
        guest_clip: roles.guest,
    };
    for uid in [starter, guest] {
        room.actions.playback.remove(&uid);
        room.actions.active.insert(uid, active);
        room.actions.last_removal.remove(&uid);
        room.actions.stopped.remove(&uid);
    }
    emit(room, 0, 1980, active.start_notice());
}

pub(super) fn cancel(room: &mut Room, uid: u32) {
    let starter = if let Some(pair) = room.actions.active.get(&uid).copied() {
        for participant in [pair.starter, pair.guest] {
            room.actions.playback.remove(&participant);
            room.actions.active.remove(&participant);
            room.actions.stopped.insert(participant);
            if let Some(member) = room.members.get_mut(&participant) {
                if member
                    .view
                    .status
                    .is_some_and(|s| pair.owns_clip(participant, s.id))
                {
                    member.view.status = None;
                    room.actions.kept_digest.remove(&participant);
                }
            }
            room.actions
                .stale_clips
                .entry(participant)
                .or_default()
                .extend([
                    pair.action,
                    if participant == pair.starter {
                        pair.starter_clip
                    } else {
                        pair.guest_clip
                    },
                ]);
        }
        pair.starter
    } else if room.actions.invites.remove(&uid).is_some() {
        room.actions.stopped.insert(uid);
        uid
    } else {
        return;
    };
    // The retail client's completion handler calls StopLooping(from_player_id)
    // for action zero. A solo SendActionNotice(0) does not release the partner.
    emit(
        room,
        0,
        1980,
        pb::SendMultipleActionCompleteNotice {
            status: 1,
            from_player_id: starter,
            ..Default::default()
        },
    );
}

pub(super) fn playback(p: &Peer, q: &Packet, here: &Here) -> Result<()> {
    let request = PlaybackRequest::decode(q.body.clone())?;
    let payload = pb::ScenePlayerActionStatus::decode(request.action_status.clone())?;
    let uid = p.player.uid;
    let kind = request.push_type;
    let digest = gestures::digest(q);
    if p.gesture_receipts.replay(p, q, digest)? {
        return Ok(());
    }
    if !p.moderation.action(p, q.msg_id, rules().fireworks.contains(&payload.id)) {
        return Ok(());
    }
    if !(0..=3).contains(&kind) || (kind == 2 && payload.id == 0) {
        return reply(p, q, status(3));
    }
    let mut room = here.room.lock().unwrap();
    if kind == 2
        && room
            .actions
            .stale_clips
            .get(&uid)
            .is_some_and(|ids| ids.contains(&payload.id))
        && !room
            .actions
            .active
            .get(&uid)
            .is_some_and(|pair| pair.owns_clip(uid, payload.id))
    {
        crate::telemetry::action_repeat(uid, q.msg_id);
        let sent = p.gesture_receipts.ack(p, q, digest);
        return sent;
    }
    let actor = &mut room
        .members
        .get_mut(&uid)
        .filter(|m| m.peer.generation == p.generation)
        .context("departed actor")?
        .view;
    let changed = match kind {
        2 => {
            let was = actor.status;
            actor.status = Some(payload);
            let previous = room.actions.kept_digest.insert(uid, digest);
            room.actions.last_removal.remove(&uid);
            room.actions.stopped.remove(&uid);
            was != Some(payload) || previous != Some(digest)
        }
        3 => {
            if payload.id == 0 || actor.status.is_some_and(|s| s.id == payload.id) {
                actor.status = None;
                room.actions.kept_digest.remove(&uid);
            }
            if room
                .actions
                .active
                .get(&uid)
                .is_some_and(|pair| payload.id == 0 || pair.owns_clip(uid, payload.id))
                || room
                    .actions
                    .invites
                    .get(&uid)
                    .is_some_and(|invite| payload.id == 0 || payload.id == invite.action)
            {
                cancel(&mut room, uid);
            }
            room.actions.last_removal.insert(uid, digest) != Some(digest)
        }
        _ => {
            // Use the full digest so distinct Mod fields remain distinct events.
            room.actions.last_removal.remove(&uid);
            room.actions.stopped.remove(&uid);
            room.actions.playback.entry(uid).or_default().instant(digest, Instant::now())
        }
    };
    if kind == 3 {
        // Removal ends a run even if the next start uses the same clip.
        room.actions.playback.remove(&uid);
    } else if changed && kind == 2 {
        if let Some(state) = room.actions.playback.get_mut(&uid) {
            state.pose_changed();
        }
    }
    let sent = p.gesture_receipts.ack(p, q, digest);
    if !changed {
        crate::telemetry::action_repeat(uid, q.msg_id);
    }
    if changed {
        emit(
            &room,
            p.room_team(),
            1922,
            PlaybackNotice {
                status: 1,
                player_id: uid,
                push_type: kind,
                action_status: Some(request.action_status),
            },
        );
    }
    sent
}
