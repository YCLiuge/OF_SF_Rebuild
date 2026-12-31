//! The PC wire format is a flat JSON object. Encode the shared room state
//! once per public character catalogue on each broadcast.
use super::*;
use crate::profile::roster;
use std::{num::NonZeroU32, sync::atomic::AtomicBool};

#[derive(Default)]
pub(super) struct Delivery {
    pub bytes: Vec<u8>,
    pub taken: AtomicBool,
}

#[derive(Serialize)]
struct Header<'a> {
    now: Ms,
    note: &'a str,
    event: u32,
    mode: u8,
    area: u8,
    cd: Ms,
    room: Id,
    #[serde(skip_serializing_if = "Option::is_none")]
    me: Option<usize>,
}

#[derive(Serialize)]
struct Member<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    uid: Option<NonZeroU32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hero: Option<NonZeroU32>,
    name: &'a str,
    side: usize,
    ready: bool,
    loaded: bool,
    again: bool,
    away: Ms,
}

#[derive(Serialize)]
struct Game {
    score: [u32; 2],
    goal: u32,
    ot: bool,
    time: Ms,
    actors: Vec<combat::State>,
}

#[derive(Serialize)]
struct Match<'a> {
    phase: Phase,
    round: u32,
    size: usize,
    point: [f32; 3],
    left: Ms,
    team: Vec<Member<'a>>,
    #[serde(flatten)]
    game: Option<Game>,
}

#[derive(Serialize)]
struct Beacon<'a> {
    room: Id,
    point: [f32; 3],
    size: usize,
    count: usize,
    left: Ms,
    host: &'a str,
}

#[derive(Serialize)]
struct Plaza<'a> {
    beacons: Vec<Beacon<'a>>,
}

// Match the viewer-specific leader in scene::projected_actor, even when
// an older client must borrow a model from another slot.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Catalogue {
    Explorer,
    Restored,
    Retail,
}

impl Catalogue {
    fn viewer(label: &str) -> Self {
        if roster::explorer_enabled(label) {
            Self::Explorer
        } else if roster::restored(label) {
            Self::Restored
        } else {
            Self::Retail
        }
    }
    fn leader(self, team: [Id; 3]) -> Option<NonZeroU32> {
        let id = match self {
            Self::Explorer => team[0],
            Self::Restored => roster::project_ids(team, true)[0],
            Self::Retail => roster::project_ids(team, false)[0],
        };
        NonZeroU32::new(id)
    }
}

impl Room {
    fn encode(&self, now: Ms, view: Catalogue) -> serde_json::Result<Vec<u8>> {
        let team = self
            .seats
            .iter()
            .enumerate()
            .map(|(i, s)| Member {
                // JSON bypasses Broadcast's protobuf identity translation.
                // Use the same native ID as ScenePlayer, even on a legacy role.
                uid: NonZeroU32::new(crate::identities::wire_id(s.uid)),
                hero: view.leader(s.team),
                name: s.label(i),
                side: s.side,
                ready: s.ready,
                loaded: s.loaded,
                again: s.again,
                away: s.lost.map_or(0, |t| t.saturating_sub(now)),
            })
            .collect();
        let game = self.game.as_ref().map(|b| Game {
            score: b.scores,
            goal: b.goal,
            ot: b.overtime,
            time: b.end.saturating_sub(now),
            actors: b
                .fighters
                .iter()
                .enumerate()
                .map(|(i, f)| f.view(i, now))
                .collect(),
        });
        let mut body =
            Vec::with_capacity(128 + self.count * if game.is_some() { 600 } else { 160 });
        serde_json::to_writer(
            &mut body,
            &Match {
                phase: self.phase,
                round: self.round,
                size: self.count,
                point: self.xyz,
                left: self.until.saturating_sub(now),
                team,
                game,
            },
        )?;
        Ok(body)
    }
}

impl Header<'_> {
    fn encode(&self, body: &[u8]) -> serde_json::Result<Vec<u8>> {
        // Both halves are nonempty objects produced by serde_json. Only
        // replace the boundary braces, preserving all string escaping.
        let mut bytes = Vec::with_capacity(192 + body.len());
        serde_json::to_writer(&mut bytes, self)?;
        debug_assert_eq!(body.first(), Some(&b'{'));
        debug_assert_eq!(bytes.last(), Some(&b'}'));
        bytes.pop();
        bytes.push(b',');
        bytes.extend_from_slice(&body[1..]);
        Ok(bytes)
    }
}

impl Hub {
    pub(super) fn publish(&mut self, now: Ms) {
        let mut cache = HashMap::new();
        for (&uid, c) in &mut self.clients {
            if !c.verified {
                continue;
            }
            let member = self.roster.get(&uid).and_then(|r| self.rooms.get(r));
            let playing = member.is_some_and(|r| r.phase == Phase::Playing);
            if c.due != 0 && (if playing { !self.half } else { c.due > now }) {
                continue;
            }
            if !c.eligible(&self.scene) {
                continue;
            }
            let mut header = Header {
                now,
                note: c.note,
                event: c.seq,
                mode: self.opts.mode,
                area: self.opts.area,
                cd: self
                    .cool
                    .get(&uid)
                    .copied()
                    .unwrap_or(0)
                    .saturating_sub(now),
                room: 0,
                me: None,
            };
            let plaza;
            let body = if let Some(r) = member {
                if r.channel != c.channel {
                    continue;
                }
                let Some(i) = r.index(uid) else { continue };
                header.room = r.id;
                header.me = Some(i);
                c.due = now
                    + if playing {
                        67
                    } else if r.phase == Phase::Countdown {
                        100
                    } else {
                        400
                    };
                let view = Catalogue::viewer(&c.actor.resource_version);
                let Ok(bytes) = cache
                    .entry((r.id, view))
                    .or_insert_with(|| r.encode(now, view))
                else {
                    continue;
                };
                bytes.as_slice()
            } else {
                let Some(spot) = c.spot(&self.scene) else {
                    continue;
                };
                let beacons = self
                    .rooms
                    .values()
                    .filter(|r| {
                        r.phase == Phase::Lobby
                            && r.channel == c.channel
                            && distance(r.xyz, spot.xyz) < 32.
                    })
                    .map(|r| Beacon {
                        room: r.id,
                        point: r.xyz,
                        size: r.count,
                        count: r.seats.len(),
                        left: r.until.saturating_sub(now),
                        host: r.seats[0].label(0),
                    })
                    .collect();
                let Ok(bytes) = serde_json::to_vec(&Plaza { beacons }) else {
                    continue;
                };
                plaza = bytes;
                c.due = now + 1500;
                plaza.as_slice()
            };
            let Ok(bytes) = header.encode(body) else {
                continue;
            };
            let previous = c.output.send_replace(Arc::new(Delivery {
                bytes,
                taken: AtomicBool::new(false),
            }));
            // A writer may still hold a frame already consumed from the
            // watch channel. Only count a frame skipped before consumption.
            if !previous.bytes.is_empty() && !previous.taken.load(Ordering::Acquire) {
                self.stats.replaced += 1
            }
        }
    }
}
