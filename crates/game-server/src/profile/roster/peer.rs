//! Low-frequency public views can be shared before the recipient is known.
//! Apply the optional-character projection only to a recipient's decoded copy.
//! Scene actors and recorders use shared, pre-encoded variants in scene/fanout.
use super::{available, explorer_enabled, pb, project_ids, restored, EXPLORER, EXPLORER_FALLBACK};
use prost::{bytes::Bytes, Message};
use std::io;

fn substitute(id: &mut u32) -> bool {
    if *id != EXPLORER {
        return false;
    }
    *id = EXPLORER_FALLBACK;
    true
}

fn brief(info: &mut pb::PlayerBriefInfo) -> bool {
    substitute(&mut info.character_id)
}

fn members(data: Option<&mut pb::MpTeamMembers>) -> bool {
    let Some(data) = data else { return false };
    let mut changed = false;
    for player in data.members.values_mut() {
        changed |= player.player_brief.as_mut().is_some_and(brief);
        if let Some(role) = player.player_info.as_mut().and_then(|p| p.character.as_mut()) {
            if substitute(&mut role.character_id) {
                // Progress is per explorer. Never attribute it to the donor.
                role.rewarded_achievement_id_lst.clear();
                role.reward_index_lst.clear();
                role.is_unlock_payment = false;
                changed = true;
            }
        }
    }
    changed
}

fn detail(team: &mut Option<pb::MpTeamDetail>) -> bool {
    members(team.as_mut().and_then(|d| d.members.as_mut()))
}

fn friends(rows: &mut [pb::FriendBriefInfo]) -> bool {
    let mut changed = false;
    for row in rows {
        changed |= row.info.as_mut().is_some_and(brief);
    }
    changed
}

fn abyss(reply: &mut pb::AbyssFriendRankRsp, restored: bool) -> bool {
    let mut changed = false;
    for row in &mut reply.rank_list {
        changed |= row.player_info.as_mut().is_some_and(brief);
        let Some(season) = &mut row.abyss_info else { continue };
        for dungeons in [&mut season.dungeon_info, &mut season.dungeon_info50, &mut season.dungeon_info0] {
            for team in dungeons.values_mut().flat_map(|d| &mut d.abyss_teams) {
                let ids = [team.char1, team.char2, team.char3];
                if ids.contains(&EXPLORER) {
                    [team.char1, team.char2, team.char3] = project_ids(ids, restored);
                    changed = true;
                }
            }
        }
    }
    changed
}

fn boss(reply: &mut pb::BossRushFriendDetailRsp, restored: bool) -> bool {
    let mut changed = false;
    for team in reply.details.iter_mut().flat_map(|s| &mut s.stage).flat_map(|s| &mut s.teams) {
        if team.characters.contains(&EXPLORER) {
            if team.characters.len() <= 3 {
                // Share the scene's slot priorities. This field packs its
                // members contiguously, so an omitted slot must be removed.
                let mut slots = [0; 3];
                slots[..team.characters.len()].copy_from_slice(&team.characters);
                team.characters.clear();
                team.characters.extend(project_ids(slots, restored).into_iter().filter(|&id| id != 0));
            } else {
                // Custom rules can allow more than three members.
                let mut seen = false;
                team.characters.retain_mut(|id| {
                    substitute(id);
                    *id != EXPLORER_FALLBACK || !std::mem::replace(&mut seen, true)
                });
            }
            changed = true;
        }
    }
    changed
}

pub(super) fn copy_view<T: Message + Default>(original: Bytes, edit: impl FnOnce(&mut T) -> bool)
    -> io::Result<Option<Bytes>>
{
    let mut view = T::decode(original.clone()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok(Some(if edit(&mut view) { view.encode_to_vec().into() } else { original }))
}

#[inline]
pub(crate) fn peer_packet(id: u32, label: &str, body: Bytes) -> io::Result<Option<Bytes>> {
    // Scene fanout already picked the capability-specific 1206 projection.
    // Keep the hot path out of the two low-frequency inventory dispatch tables.
    if id == 1206 { return Ok(Some(body)); }
    project_if_needed(id, label, body)
}

fn project_if_needed(id: u32, label: &str, body: Bytes) -> io::Result<Option<Bytes>> {
    // No payload inspection for chat, motion, snapshots or login.
    if !matches!(id,
        1302 | 1728 | 1740 | 1966 | 2120 | 2407 | 2423 | 2446 | 2458 | 2462 |
        2552 | 2558 | 2628 | 2662 | 2684 | 2712 | 2714 | 4610
    ) {
        return super::owner::packet(id, label, body);
    }
    if explorer_enabled(label) {
        return Ok(Some(body));
    }
    // A garden notice may refer to any of the nine restored residents even
    // when it contains no explorer marker. Inspect just this typed message.
    if id == 2628 {
        return project(id, label, body);
    }
    // These messages are encoded by prost. A matching varint only triggers a
    // typed inspection: a UID, photograph code or string is never rewritten.
    const MARKER: [u8; 3] = [
        EXPLORER as u8 | 128,
        (EXPLORER >> 7) as u8 | 128,
        (EXPLORER >> 14) as u8,
    ];
    if !body.windows(MARKER.len()).any(|bytes| bytes == MARKER) {
        return Ok(Some(body));
    }
    project(id, label, body)
}

fn project(id: u32, label: &str, body: Bytes) -> io::Result<Option<Bytes>> {
    match id {
        1302 => copy_view(body, |m: &mut pb::ChallengeFriendRankRsp| {
            let mut changed = false;
            for row in &mut m.rank_info { changed |= row.player_info.as_mut().is_some_and(brief); }
            changed
        }),
        1728 => copy_view(body, |m: &mut pb::FriendSearchRsp| m.data.as_mut().is_some_and(brief)),
        1740 => copy_view(body, |m: &mut pb::FriendRsp| friends(&mut m.info)),
        1966 => copy_view(body, |m: &mut pb::OtherPlayerInfoRsp| m.other_info.as_mut().is_some_and(brief)),
        2120 => copy_view(body, |m: &mut pb::AbyssFriendRankRsp| abyss(m, restored(label))),
        2407 => copy_view(body, |m: &mut pb::MpTeamCreateRsp| detail(&mut m.team_detail)),
        2423 => copy_view(body, |m: &mut pb::MpTeamInfoRsp| detail(&mut m.team_detail)),
        2446 => copy_view(body, |m: &mut pb::MpTeamJoinRsp| detail(&mut m.team_detail)),
        2458 => copy_view(body, |m: &mut pb::MpTeamMemberNotice| members(m.members.as_mut())),
        2462 => copy_view(body, |m: &mut pb::PlayerMpGameNotice| detail(&mut m.m_p_team)),
        2552 => copy_view(body, |m: &mut pb::UploadPhotoShareRsp| {
            m.info.as_mut().is_some_and(|v| substitute(&mut v.character_id))
        }),
        2558 => copy_view(body, |m: &mut pb::PhotoShareDetailRsp| {
            m.info.as_mut().is_some_and(|v| substitute(&mut v.character_id))
        }),
        2628 => {
            // 1016 and 2628 index the same residents by original character ID.
            let mut m = pb::GardenPlaceCharacterNotice::decode(body.clone())
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            let remove = m.remove_character_id != 0 && !available(m.remove_character_id, label);
            let place = m.character.as_ref().is_some_and(|c| !available(c.character_id, label));
            if !remove && !place {
                return Ok(Some(body));
            }
            // Keep the other operation if a seat replacement is sent as a
            // single notice that both recalls and places a resident.
            if remove { m.remove_character_id = 0; }
            if place { m.character = None; }
            Ok((m.remove_character_id != 0 || m.character.is_some()).then(|| m.encode_to_vec().into()))
        }
        2662 => copy_view(body, |m: &mut pb::AbyssAllServerRankRsp| {
            let mut changed = false;
            for row in &mut m.rank_list { changed |= row.player_info.as_mut().is_some_and(brief); }
            changed
        }),
        2684 => copy_view(body, |m: &mut pb::WishListByShopIdRsp| friends(&mut m.info)),
        2712 => copy_view(body, |m: &mut pb::BossRushFriendRankRsp| {
            let mut changed = false;
            for row in &mut m.rank_info { changed |= row.player_info.as_mut().is_some_and(brief); }
            changed
        }),
        2714 => copy_view(body, |m| boss(m, restored(label))),
        4610 => copy_view(body, |m: &mut pb::GetGomokuOnlineChessboardRsp| {
            let mut changed = false;
            for player in m.chest_players.iter_mut().chain(&mut m.watch_players) {
                changed |= brief(player);
            }
            changed
        }),
        _ => Ok(Some(body)),
    }
}
