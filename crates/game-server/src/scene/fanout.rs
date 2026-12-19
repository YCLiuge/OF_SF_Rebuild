//! Select recipients and resource variants under the membership lock. Each
//! variant is encoded once; each socket still owns its FIFO and pressure limit.
use super::*;
use crate::{network::Broadcast, profile::roster};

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
        self.offer_views(team, except, notice, None)
    }

    pub(super) fn offer_views(
        &self,
        team: u32,
        except: Option<u32>,
        notice: &Broadcast,
        legacy: Option<&Broadcast>,
    ) -> usize {
        let mut recipients = 0;
        for member in self.audience(team, except) {
            let frame = if member.restored {
                notice
            } else {
                legacy.unwrap_or(notice)
            };
            frame.offer(&member.peer);
            recipients += 1;
        }
        recipients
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
        let legacy = if roster::LegacyTeam::new(actor.team.as_ref()).changes()
            && (!first.restored || audience.any(|member| !member.restored))
        {
            let mut projected = actor.clone();
            roster::scene_player(&mut projected);
            Some(encode(projected)?)
        } else {
            None
        };
        let recipients = self.offer_views(team, except, &notice, legacy.as_ref());
        crate::telemetry::room_fanout(uid, 1208, recipients);
        Ok(())
    }
}
