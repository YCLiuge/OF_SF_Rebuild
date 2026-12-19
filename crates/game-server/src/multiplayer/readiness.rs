//! Native 1.1.12 reports beacon proximity through GenericSceneA. Dedicated
//! clients still use MPBeaconPlayerReady. Both use the same per-team commit.
use super::*;
use pb::StatusCode as Status;

const READY: u32 = 3;

pub(super) struct Request {
    team: u32,
    pub in_place: bool,
    generic: bool,
}

impl Request {
    pub fn decode(packet: &Packet) -> Result<Option<Self>, Bytes> {
        match packet.msg_id {
            2305 => {
                let input = pb::GenericSceneAReq::decode(packet.body.clone())
                    .map_err(|_| generic_reply(0, Status::BadReq, None))?;
                Self::native(&input)
                    .map(Some)
                    .ok_or_else(|| generic_reply(input.generic_msg_id, Status::BadReq, None))
            }
            2469 => {
                let input = pb::MpBeaconPlayerReadyReq::decode(packet.body.clone())
                    .map_err(|_| failure(Status::BadReq as i32))?;
                Ok(Some(Self {
                    team: input.team_id,
                    in_place: input.is_ready,
                    generic: false,
                }))
            }
            _ => Ok(None),
        }
    }

    fn native(input: &pb::GenericSceneAReq) -> Option<Self> {
        // Both type tags are omitted in retail. For false the second message
        // itself is present with a zero-length body. An absent argument is not false.
        let [team, flag] = input.params.as_slice() else {
            return None;
        };
        if input.generic_msg_id != READY
            || !matches!(team.param_type, 0 | 1)
            || !matches!(flag.param_type, 0 | 4)
            || team.int_value <= 0
        {
            return None;
        }
        Some(Self {
            team: u32::try_from(team.int_value).ok()?,
            in_place: flag.bool_value,
            generic: true,
        })
    }

    pub fn matches(&self, id: i64) -> bool {
        self.team == 0 || i64::from(self.team) == id
    }

    pub fn reply(&self, status: Status) -> Bytes {
        if self.generic {
            generic_reply(READY, status, Some(self))
        } else {
            bytes(pb::MpBeaconPlayerReadyRsp {
                status: status as i32,
            })
        }
    }
}

fn generic_reply(id: u32, status: Status, ack: Option<&Request>) -> Bytes {
    // UpdateReadyStateRsp reads both slots. A bare success causes one new
    // request per rendered frame even if the membership notice arrived.
    let params = match ack {
        Some(r) if status == Status::Ok => vec![
            pb::CommonParam {
                int_value: i64::from(r.team),
                ..Default::default()
            },
            pb::CommonParam {
                bool_value: r.in_place,
                ..Default::default()
            },
        ],
        _ => vec![],
    };
    bytes(pb::GenericSceneARsp {
        generic_msg_id: id,
        status: status as i32,
        params,
        ..Default::default()
    })
}

impl Teams {
    /// Only a committed beacon may satisfy a retry. Called inside the team's
    /// ordered gate, including after leave, withdrawal, or a new call.
    pub(super) fn retry_status(
        &self,
        scene: &Scene,
        peer: &Peer,
        team: i64,
        request: &Request,
    ) -> Option<Status> {
        let uid = peer.player.uid;
        let current = self.beacon_roles.lock().unwrap().get(&uid)?.clone();
        if i64::from(current.owner_id) != team
            || !request.matches(team)
            || current.status != 3
            || current.members.get(&uid) != Some(&request.in_place)
        {
            return None;
        }
        if request.in_place && !beacon::nearby(scene, peer, &current, self.range) {
            return Some(Status::MpMembersNotAround);
        }
        Some(Status::Ok)
    }

    pub(super) async fn ready(
        &self,
        tx: &mut Tx<'_>,
        scene: &Scene,
        peer: &Peer,
        team: &Team,
        in_place: bool,
        out: &mut beacon::Effects,
    ) -> Result<Status> {
        let Some(mut current) = beacon::get(tx, team.0).await? else {
            return Ok(Status::MpBeaconNotExist);
        };
        if current.status != 3 {
            return Ok(Status::MpBeaconCannotStart);
        }
        if in_place && !beacon::nearby(scene, peer, &current, self.range) {
            return Ok(Status::MpMembersNotAround);
        }
        let uid = peer.player.uid;
        // The captain is always ready while calling. Retries must not rewrite
        // the saved beacon or fan out another scene and team snapshot.
        if i64::from(uid) == team.2 || current.members.get(&uid) == Some(&in_place) {
            return Ok(Status::Ok);
        }
        let prior = current.members.keys().copied().collect();
        current.members.insert(uid, in_place);
        self.relay(tx, team, &mut current, out, false, prior)
            .await?;
        Ok(Status::Ok)
    }
}
