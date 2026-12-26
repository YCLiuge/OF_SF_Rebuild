//! A ballot is private to one screen and selection. No participant IDs leave
//! the relay, even in acknowledgements. The media version stays independent.
use super::*;

pub(super) const COOLDOWN: Duration = Duration::from_secs(60);
const WINDOW: Duration = Duration::from_secs(60);

/// Production votes follow the authenticated game role across connections.
/// In standalone rooms the old TCP protocol only identifies a connection.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum Voter {
    Role(u32),
    Local(String),
}

impl Voter {
    pub(super) fn of(peer: &Peer) -> Option<Self> {
        match &peer.binding {
            Some(binding) => binding.screen_role().map(Self::Role),
            None => Some(Self::Local(peer.id.clone())),
        }
    }
}

impl Viewers {
    fn eligible(&self, peer: &Peer, owner: &Peer, now: Instant) -> Option<Voter> {
        if peer.binding.is_some() != owner.binding.is_some()
            || peer.id == owner.id
            || peer.binding.as_ref().is_some_and(|b| {
                !b.current()
                    || b.screen_role() == owner.binding.as_ref().and_then(RelayBinding::screen_role)
            })
        {
            return None;
        }
        let (_, seen) = self.0.get(&peer.id)?;
        if seen.is_some_and(|when| now.saturating_duration_since(when) >= WATCH_IDLE) {
            return None;
        }
        Voter::of(peer)
    }

    fn needed(&self, owner: &Peer, now: Instant) -> usize {
        // At most two distinct identities need to be remembered. Most
        // snapshots only visit four entries, regardless of channel size.
        let mut distinct = [None, None];
        let mut n = 0;
        for (peer, _) in self.0.values() {
            let Some(key) = self.eligible(peer, owner, now) else {
                continue;
            };
            if distinct[..n].iter().flatten().any(|id| *id == key) {
                continue;
            }
            if n == 2 {
                return 3;
            }
            distinct[n] = Some(key);
            n += 1;
        }
        2
    }
}

#[derive(Clone)]
struct Round {
    until: Instant,
    ends_at_ms: u64,
    required: usize,
    // At most two votes can remain pending. On the winning vote the screen
    // is immediately released. Remember the socket to withdraw a departed vote.
    votes: Vec<(Voter, String)>,
}

#[derive(Clone)]
pub(super) struct Ballot {
    number: u64,
    round: Option<Round>,
}

pub(super) enum Decision {
    Duplicate,
    Counted,
    Release,
}

impl Ballot {
    pub(super) fn new() -> Self {
        Self {
            number: 1,
            round: None,
        }
    }

    pub(super) fn reset(&mut self) {
        self.number += 1;
        self.round = None;
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.round.as_ref().map(|r| r.until)
    }

    pub(super) fn voted(&self, peer: &Peer) -> bool {
        self.round.as_ref().is_some_and(|r| {
            Voter::of(peer).is_some_and(|id| r.votes.iter().any(|(v, _)| *v == id))
        })
    }

    pub(super) fn describe(&self, json: &mut Value, viewers: &Viewers, owner: &Peer, now: Instant) {
        let round = self.round.as_ref();
        json["voteRound"] = self.number.into();
        json["releaseVotes"] = round.map_or(0, |r| r.votes.len()).into();
        json["votesNeeded"] = round
            .map_or_else(|| viewers.needed(owner, now), |r| r.required)
            .into();
        json["voteEndsAtMs"] = round.map_or(0, |r| r.ends_at_ms).into();
    }

    /// A lost connection or stale viewing subscription withdraws its vote.
    /// Departures alone can never evict a host by lowering the threshold.
    pub(super) fn prune(&mut self, viewers: &Viewers, owner: &Peer, now: Instant) -> bool {
        let Some(round) = &mut self.round else {
            return false;
        };
        if now >= round.until {
            self.reset();
            return true;
        }
        let n = round.votes.len();
        round.votes.retain(|(_, socket)| {
            viewers
                .0
                .get(socket)
                .is_some_and(|(peer, _)| viewers.eligible(peer, owner, now).is_some())
        });
        let changed = round.votes.len() != n;
        if round.votes.is_empty() {
            self.reset();
        }
        changed
    }

    pub(super) fn cast(
        &mut self,
        viewers: &Viewers,
        owner: &Peer,
        peer: &Peer,
        number: u64,
        now: Instant,
    ) -> Result<Decision, Fault> {
        let id = viewers.eligible(peer, owner, now).ok_or(Fault(
            "not_screen_viewer",
            "Only other active viewers may vote",
        ))?;
        if number != self.number {
            return Err(Fault("vote_expired", "Refresh the screen before voting"));
        }
        let round = self.round.get_or_insert_with(|| Round {
            until: now + WINDOW,
            ends_at_ms: millis() + WINDOW.as_millis() as u64,
            required: viewers.needed(owner, now),
            votes: Vec::with_capacity(2),
        });
        if round.votes.iter().any(|(voter, _)| *voter == id) {
            return Ok(Decision::Duplicate);
        }
        if round.votes.len() + 1 >= round.required {
            return Ok(Decision::Release);
        }
        round.votes.push((id, peer.id.clone()));
        Ok(Decision::Counted)
    }
}
