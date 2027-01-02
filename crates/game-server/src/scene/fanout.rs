//! Select recipients and resource variants under the membership lock. Each
//! variant is encoded once; each socket still owns its FIFO and pressure limit.
use super::*;
use crate::{network::Broadcast, profile::roster};

/// The intermediate variant is shared by old and restored clients when only
/// the optional explorer needs translating.
pub(super) fn select<'a, T>(
    peer: &Peer,
    restored: bool,
    original: &'a T,
    ordinary: Option<&'a T>,
    retail: Option<&'a T>,
) -> &'a T {
    if !restored {
        return retail.or(ordinary).unwrap_or(original);
    }
    if let Some(view) = ordinary {
        if !roster::explorer_enabled(&peer.resource_version) {
            return view;
        }
    }
    original
}

impl Room {
    pub(super) fn audience(
        &self,
        team: u32,
        except: Option<u32>,
    ) -> impl Iterator<Item = &Member> + Clone {
        self.members.values().filter(move |member| {
            member.peer.room_team() == team && Some(member.peer.player.uid) != except
        })
    }

    pub(super) fn offer_team(&self, team: u32, except: Option<u32>, notice: &Broadcast) -> usize {
        self.offer_views(team, except, notice, None, None)
    }

    // Only an identical public projection reaches this branch. Self echoes
    // remain untagged FIFO barriers even when the dry run is enabled.
    pub(super) fn observe_movement(
        &self,
        source: u32,
        frame: &Broadcast,
        group: std::num::NonZeroU64,
    ) -> usize {
        frame.observe_many(self.audience(0, None).map(|member| {
            let tag = (member.peer.player.uid != source).then_some(group);
            (&member.peer, tag)
        }))
    }

    pub(super) fn offer_views(
        &self,
        team: u32,
        except: Option<u32>,
        notice: &Broadcast,
        ordinary: Option<&Broadcast>,
        legacy: Option<&Broadcast>,
    ) -> usize {
        notice.offer_many(self.audience(team, except).map(|member| {
            let frame = select(&member.peer, member.restored, notice, ordinary, legacy);
            (&member.peer, frame)
        }))
    }

    pub(super) fn publish_view(
        &self,
        source: &Peer,
        kind: i32,
        exclude_owner: bool,
        actor: &pb::ScenePlayer,
    ) -> io::Result<()> {
        let uid = source.player.uid;
        let team = source.room_team();
        let except = exclude_owner.then_some(uid);
        let mut audience = self.audience(team, except);
        let Some(first) = audience.next() else {
            crate::telemetry::room_fanout(uid, 1208, 0);
            return Ok(());
        };
        let encode = |view| Broadcast::new(1208, presence(uid, kind, Some(view)));
        let notice = encode(actor.clone())?;
        // The common roster requires neither a second deep clone nor a second
        // pass looking for legacy clients.
        let ids = roster::LegacyTeam::ids(actor.team.as_ref());
        let hidden = ids.iter().copied().any(roster::hidden);
        let needs_ordinary = |m: &Member| {
            // When the older nine models are also present, a retail viewer
            // will get its own variant and never needs the intermediate one.
            (!hidden || m.restored) && !roster::explorer_enabled(&m.peer.resource_version)
        };
        let ordinary = if ids.contains(&roster::EXPLORER)
            && (needs_ordinary(first) || audience.clone().any(needs_ordinary))
        {
            let mut projected = actor.clone();
            roster::project_player(&mut projected, true);
            Some(encode(projected)?)
        } else {
            None
        };
        let legacy = if hidden && (!first.restored || audience.any(|member| !member.restored)) {
            let mut projected = actor.clone();
            roster::scene_player(&mut projected);
            Some(encode(projected)?)
        } else {
            None
        };
        let recipients =
            self.offer_views(team, except, &notice, ordinary.as_ref(), legacy.as_ref());
        crate::telemetry::room_fanout(uid, 1208, recipients);
        Ok(())
    }
}
