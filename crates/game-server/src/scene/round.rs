//! Round transitions retain the public membership reservation until departure.
use super::*;

enum RoundChange<'a> {
    Native,
    EnterDeck {
        channel: u32,
        consent: u64,
        plaza: &'a DeckPlaza,
    },
    LeaveDeck {
        room: u32,
    },
}

impl Scene {
    fn deck_busy(room: &Room, member: &Member) -> bool {
        let uid = member.peer.player.uid;
        member.seat.is_some()
            || member.mount.is_some()
            || (room.passengers > 0
                && room
                    .members
                    .values()
                    .any(|m| m.mount.is_some_and(|seat| seat.owner == uid)))
            || room.boards.values().any(|b| b.seats.contains_key(&uid))
            || actions::paired(room, uid)
    }
    pub(crate) fn deck_spot(&self, p: &Peer) -> Option<crate::deck::Spot> {
        let e = self.entry(p).ok()?;
        let c = e.cursor.lock().unwrap();
        let (key, room) = c.location.as_ref()?;
        if key.0 != 9999
            || c.instance.is_some()
            || !public_channel(key.1)
            || (p.room_team() != 0 && !p.deck_active.load(std::sync::atomic::Ordering::Acquire))
        {
            return None;
        }
        let (pos, busy, team) = {
            let room = room.lock().ok()?;
            let uid = p.player.uid;
            let member = room.members.get(&uid)?;
            if member.peer.generation != p.generation {
                return None;
            }
            let lead = member.view.team.as_ref()?.char1.as_ref()?;
            (
                lead.pos?,
                lead.is_dead || Self::deck_busy(&room, member),
                crate::profile::roster::LegacyTeam::ids(member.view.team.as_ref()),
            )
        };
        let channel = key.1;
        let plaza = DeckPlaza(Arc::downgrade(room));
        drop(c);
        let busy = busy
            || p.field_challenge.lock().ok()?.is_some()
            || p.fishing_cast.lock().ok()?.is_some();
        Some(crate::deck::Spot {
            channel,
            team,
            plaza,
            xyz: [
                pos.x as f32 / 100.,
                pos.y as f32 / 100.,
                pos.z as f32 / 100.,
            ],
            busy,
        })
    }
    pub(crate) fn enter_deck(
        &self,
        p: &Peer,
        room: u32,
        channel: u32,
        consent: u64,
        plaza: &DeckPlaza,
    ) -> bool {
        self.change_round_room(
            p,
            room,
            RoundChange::EnterDeck {
                channel,
                consent,
                plaza,
            },
        );
        p.deck_active.load(std::sync::atomic::Ordering::Acquire) && p.room_team() == room
    }
    pub(crate) fn leave_deck(&self, p: &Peer, room: u32) {
        self.change_round_room(p, 0, RoundChange::LeaveDeck { room });
    }
    pub fn set_round_room(&self, p: &Peer, next: u32) {
        self.change_round_room(p, next, RoundChange::Native);
    }
    fn change_round_room(&self, p: &Peer, next: u32, change: RoundChange<'_>) {
        // Closing a pending round can run during disconnect, before leave().
        // Detach must retire this session from its old audience only.
        if !p.mod_session_active() {
            return;
        }
        let ordering = std::sync::atomic::Ordering::Release;
        if let Ok(entry) = self.entry(p) {
            let mut cursor = entry.cursor.lock().unwrap();
            if let Some((key, room)) = cursor.location.clone() {
                if let RoundChange::EnterDeck { plaza, .. } = change {
                    if plaza.0.as_ptr() != Arc::as_ptr(&room) {
                        return;
                    }
                }
                let mut room = room.lock().unwrap();
                // A terminal 1010 may have been queued while we waited.
                if !p.mod_session_active() {
                    return;
                }
                let previous = p.room_team();
                if previous != next
                    && room
                        .members
                        .get(&p.player.uid)
                        .is_some_and(|member| member.peer.generation == p.generation)
                {
                    let uid = p.player.uid;
                    // Another player can invite or mount this actor between a
                    // proximity check and admission. Recheck under the same room
                    // lock as the public departure and consent transition.
                    let held = p.deck_active.load(std::sync::atomic::Ordering::Acquire);
                    match change {
                        RoundChange::EnterDeck {
                            channel, consent, ..
                        } => {
                            if held
                                || previous != 0
                                || key != (9999, channel)
                                || cursor.instance.is_some()
                                || !public_channel(channel)
                                || !cursor.mod_consent.is_some_and(|c| c.binds(consent))
                                || Self::deck_busy(&room, &room.members[&uid])
                            {
                                return;
                            }
                            p.deck_active.store(true, ordering);
                        }
                        RoundChange::LeaveDeck { room } if held && previous == room => {}
                        RoundChange::Native if !held => {}
                        _ => return,
                    }
                    actions::depart(&mut room, uid);
                    chairs::depart(&mut room, uid);
                    passengers::depart(&mut room, uid);
                    gomoku::depart(&mut room, uid);
                    // The round's own protocol manages its players. Update
                    // the public room when a role stops or resumes being public.
                    if previous == 0 {
                        crate::economy::life::fishing::cancel_on_departure(p);
                        cursor.loading.set(None);
                        room.history.record(uid, false);
                        if cursor.instance.is_none() {
                            cursor
                                .paused_public
                                .set(Some(PublicRoster::capture(&mut room, uid)));
                        }
                        publish_departure(&room, p);
                    }
                    let member = room.members.get_mut(&uid).unwrap();
                    let previous_generation = member.mod_generation;
                    let new_generation = self.mod_revision();
                    cursor.boss_return = None;
                    cursor.room_access = new_generation;
                    member.mod_generation = new_generation;
                    member.last_record = None;
                    p.mp_room.store(next, ordering);
                    if previous == 0 {
                        self.mod_member_changed(&mut room, uid, previous_generation, false);
                    }
                    if next == 0 {
                        let visit = room.history.record(uid, true);
                        room.members.get_mut(&uid).unwrap().public_visit = visit;
                        self.mod_member_changed(&mut room, uid, new_generation, true);
                        let _ = publish_actor(&room, p, pb::SceneActionType::Enter as i32, true);
                        let before = cursor.paused_public.take();
                        if cursor.instance.is_none() {
                            let before = before.unwrap_or_default();
                            if before.missed_furniture(&room) {
                                // A full view also restores both local and federated
                                // occupants. Do not replay the roster delta as well.
                                if send_snapshot(&room, key, p, &cursor).is_err() {
                                    p.disconnect();
                                }
                            } else {
                                let _ = before.resume(&room, p);
                            }
                        }
                        if held {
                            p.deck_active.store(false, ordering);
                        }
                    }
                    if cursor.mod_consent.is_some() {
                        self.mod_access_changed();
                    }
                }
                return;
            }
        }
        if matches!(change, RoundChange::Native) {
            p.mp_room.store(next, ordering);
        }
    }
}
