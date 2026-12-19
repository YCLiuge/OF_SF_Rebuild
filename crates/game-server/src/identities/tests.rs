use super::{fields, translate, Direction, Labels};
use crate::proto as pb;
use prost::Message;

const KEY: u32 = 1_000_001;
const LABEL: u32 = 3_900_000_014;

fn convert(id: u32, raw: &[u8], labels: &Labels, dir: Direction) -> Option<Vec<u8>> {
    translate::message(fields::packet(id).unwrap(), raw, labels, dir, 0).unwrap()
}

#[test]
fn split_namespaces_preserve_unrelated_mod_bytes() {
    let mut ids = Labels::default();
    ids.insert(KEY, KEY, LABEL);
    let mut raw = pb::PlayerMainDataRsp {
        player_id: KEY,
        player_label: KEY,
        channel_id: KEY,
        channel_label: KEY,
        ..Default::default()
    }
    .encode_to_vec();
    // Unknown tag 2000, non-minimal encoding of the value 1.
    let extension = [0x80, 0x7d, 0x81, 0];
    raw.extend(extension);
    let converted = convert(1006, &raw, &ids, Direction::Output).unwrap();
    assert!(converted.ends_with(&extension));
    let view = pb::PlayerMainDataRsp::decode(converted.as_slice()).unwrap();
    assert_eq!(
        (
            view.player_id,
            view.channel_id,
            view.player_label,
            view.channel_label
        ),
        (KEY, KEY, LABEL, LABEL)
    );
    let wire = pb::OtherPlayerInfoReq { player_id: KEY }.encode_to_vec();
    assert!(convert(1965, &wire, &ids, Direction::Input).is_none());
    let wrong = pb::OtherPlayerInfoReq { player_id: LABEL }.encode_to_vec();
    let invalid = convert(1965, &wrong, &ids, Direction::Input).unwrap();
    assert_eq!(
        pb::OtherPlayerInfoReq::decode(invalid.as_slice())
            .unwrap()
            .player_id,
        u32::MAX
    );
}

#[test]
fn friend_search_preserves_input_and_translates_the_result() {
    assert!(fields::packet(1727).is_none());
    let mut ids = Labels::default();
    let wire = 3_800_000_012;
    ids.insert(KEY, wire, LABEL);
    let result = pb::FriendSearchRsp {
        data: Some(pb::PlayerBriefInfo {
            player_id: KEY,
            player_label: KEY,
            ..Default::default()
        }),
        ..Default::default()
    }
    .encode_to_vec();
    let bytes = convert(1728, &result, &ids, Direction::Output).unwrap();
    let target = pb::FriendSearchRsp::decode(bytes.as_slice())
        .unwrap()
        .data
        .unwrap();
    assert_eq!((target.player_id, target.player_label), (wire, LABEL));
}

#[test]
fn historical_alias_rewrites_map_keys_members_and_leader_together() {
    let mut ids = Labels::default();
    ids.insert(KEY, LABEL, LABEL);
    let team = pb::MpTeamInfoRsp {
        status: 1,
        team_detail: Some(pb::MpTeamDetail {
            base: None,
            members: Some(pb::MpTeamMembers {
                leader: KEY,
                members: [(
                    KEY,
                    pb::MpPlayer {
                        player_id: KEY,
                        ..Default::default()
                    },
                )]
                .into(),
            }),
        }),
    };
    let raw = team.encode_to_vec();
    let result = convert(2423, &raw, &ids, Direction::Output).unwrap();
    let members = pb::MpTeamInfoRsp::decode(result.as_slice())
        .unwrap()
        .team_detail
        .unwrap()
        .members
        .unwrap();
    assert_eq!(members.leader, LABEL);
    assert_eq!(members.members[&LABEL].player_id, LABEL);
    let back = convert(2423, &result, &ids, Direction::Input).unwrap();
    assert_eq!(pb::MpTeamInfoRsp::decode(back.as_slice()).unwrap(), team);
}

#[test]
fn shared_beacon_keys_are_teams_even_when_they_collide_with_a_uid() {
    let mut ids = Labels::default();
    let wire = 3_800_000_012;
    ids.insert(KEY, wire, LABEL);
    let beacon = pb::MpBeacon {
        owner_id: KEY,
        members: [(KEY, true)].into(),
        ..Default::default()
    };
    let change = pb::SceneMpBeaconNotice {
        status: 1,
        beacons: [(KEY, beacon)].into(),
    }
    .encode_to_vec();
    let bytes = convert(2424, &change, &ids, Direction::Output).unwrap();
    let change = pb::SceneMpBeaconNotice::decode(bytes.as_slice()).unwrap();
    assert_eq!(change.beacons[&KEY].owner_id, KEY);
    assert_eq!(change.beacons[&KEY].members, [(wire, true)].into());
}
