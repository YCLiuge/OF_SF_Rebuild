//! Session-only projections. The database and receipt cache always keep the
//! original instances, equipment owners, recorded scores and character IDs.
use super::{explorer_enabled, pb, peer::copy_view as preview, EXPLORER};
use crate::wire::Packet;
use pb::item_info::Item;
use prost::{bytes::Bytes, Message};
use std::io;

#[cfg(test)]
mod tests;

fn exclusive(id: u32) -> bool {
    matches!(id, EXPLORER | 31199 | 51199)
}

const FIRST_GOAL: u32 = 41010990;
const LAST_GOAL: u32 = 41010997;

fn goal(id: u32) -> bool {
    (FIRST_GOAL..=LAST_GOAL).contains(&id)
}

pub(super) fn rewards(c: &mut pb::Character) -> bool {
    filter(&mut c.rewarded_achievement_id_lst, |&id| !goal(id))
}

/// Reject a direct request before looking up idempotency receipts. Decode the
/// actual field, including padded varints, rather than searching arbitrary bytes.
pub(crate) fn blocked_request(q: &Packet, label: &str) -> io::Result<bool> {
    if explorer_enabled(label) {
        return Ok(false);
    }
    macro_rules! read {
        ($ty:ident) => {
            pb::$ty::decode(q.body.clone()).map_err(io::Error::other)?
        };
    }
    let id = match q.msg_id {
        1035 => read!(CharacterSkillLevelUpReq).char_id,
        1037 => read!(CharacterStarUpReq).char_id,
        1039 => read!(CharacterLevelUpReq).char_id,
        1041 => read!(CharacterLevelBreakReq).char_id,
        1413 => read!(TempPackWearEquipReq).char_id,
        1417 => read!(CharacterEquipUpdateReq).char_id,
        1419 => read!(CharacterEquipPresetSwitchReq).char_id,
        1479 => read!(GetCharacterAchievementListReq).character_id,
        1481 => read!(GetCharacterAchievementAwardReq).character_id,
        1483 => read!(GetCharacterAchievementUnlockPaymentReq).character_id,
        1485 => {
            let req = read!(GetCharacterAchievementBadgeAwardReq);
            return Ok(req.character_id == EXPLORER || goal(req.achievement_id));
        }
        1657 => read!(OutfitPresetUpdateReq).char_id,
        1659 => read!(OutfitPresetSwitchReq).char_id,
        1661 => read!(OutfitHideSwitchReq).char_id,
        1671 => read!(UpdateCharacterAppearanceReq).char_id,
        1953 => read!(CharacterDeadReq).character_id,
        1955 => read!(CharacterGatherWeaponUpdateReq).character_id,
        2213 => read!(CharacterReviveReq).character_id,
        1355 => return Ok(exclusive(read!(ItemSweepReq).item_id)),
        1447 => return Ok(exclusive(read!(GachaFullPickReq).item_id)),
        1677 => return Ok(exclusive(read!(ShopBuyReq).item_id)),
        1759 => return Ok(goal(read!(GetOneAchieveAwardReq).achieve_id)),
        1959 => {
            let req = read!(ItemUseReq);
            return Ok(exclusive(req.item_id) || exclusive(req.choose_item_id));
        }
        2207 => return Ok(exclusive(read!(OptionalUpPoolItemReq).item_id)),
        _ => return Ok(false),
    };
    Ok(id == EXPLORER)
}

// An owner's history is not an opponent's appearance. Do not invent a
// victory for Fei, or mark her as spent by a different character's battle.
fn visible_actor(id: u32, restored: bool) -> bool {
    id != EXPLORER && (restored || !super::hidden(id))
}

pub(crate) fn owner_team(slots: [u32; 3], restored: bool) -> [u32; 3] {
    let mut visible = [0; 3];
    let mut next = 0;
    for id in slots {
        if id != 0 && visible_actor(id, restored) && !visible.contains(&id) {
            visible[next] = id;
            next += 1;
        }
    }
    visible
}

fn dungeon(data: &mut pb::DungeonData, restored: bool) -> bool {
    let slots = [data.char1, data.char2, data.char3];
    if !slots.contains(&EXPLORER) {
        return false;
    }
    [data.char1, data.char2, data.char3] = owner_team(slots, restored);
    true
}

fn abyss(m: &mut pb::AbyssInfoRsp, restored: bool) -> bool {
    let Some(info) = &mut m.abyss_info else { return false };
    let mut changed = false;
    for season in info.season_info.values_mut() {
        for group in [&mut season.dungeon_info, &mut season.dungeon_info0, &mut season.dungeon_info50] {
            for t in group.values_mut().flat_map(|d| &mut d.abyss_teams) {
                let slots = [t.char1, t.char2, t.char3];
                if slots.contains(&EXPLORER) {
                    [t.char1, t.char2, t.char3] = owner_team(slots, restored);
                    changed = true;
                }
            }
        }
    }
    changed
}

fn filter<T>(rows: &mut Vec<T>, keep: impl FnMut(&T) -> bool) -> bool {
    let n = rows.len();
    rows.retain(keep);
    n != rows.len()
}

fn stage(s: &mut pb::BossRushStageInfo, restored: bool) -> bool {
    let mut changed = false;
    for team in &mut s.teams {
        changed |= filter(&mut team.characters, |&id| visible_actor(id, restored));
    }
    changed
}

fn owner(wearer: &mut u32) -> bool {
    if *wearer != EXPLORER {
        return false;
    }
    *wearer = 0;
    true
}

fn keep(info: &mut pb::ItemInfo, changed: &mut bool) -> bool {
    if exclusive(info.item_id) {
        return false;
    }
    match &mut info.item {
        Some(Item::Character(c)) => {
            *changed |= rewards(c);
            return c.character_id != EXPLORER;
        }
        Some(Item::BaseItem(b)) => return !exclusive(b.item_id),
        Some(Item::Weapon(w)) => *changed |= owner(&mut w.wearer_id),
        Some(Item::Armor(a)) => *changed |= owner(&mut a.wearer_id),
        Some(Item::Poster(p)) => *changed |= owner(&mut p.wearer_id),
        _ => {}
    }
    true
}

fn infos(rows: &mut Vec<pb::ItemInfo>) -> bool {
    let mut changed = false;
    let n = rows.len();
    rows.retain_mut(|item| keep(item, &mut changed));
    changed || rows.len() != n
}

fn items(rows: &mut Vec<pb::ItemDetail>) -> bool {
    let n = rows.len();
    let mut changed = false;
    rows.retain_mut(|detail| {
        if detail.main_item.as_mut().is_some_and(|info| !keep(info, &mut changed)) {
            return false;
        }
        changed |= infos(&mut detail.transformed_item);
        changed |= infos(&mut detail.extras);
        true
    });
    changed || rows.len() != n
}

pub(crate) fn inventory_view(rows: &mut Vec<pb::ItemDetail>, label: &str) {
    if !explorer_enabled(label) {
        items(rows);
    }
}

fn mail(v: &mut pb::MailBriefData) -> bool {
    items(&mut v.reward) | filter(&mut v.items, |i| !exclusive(i.item_id))
}

fn letters(rows: &mut [pb::MailBriefData]) -> bool {
    let mut changed = false;
    for v in rows {
        changed |= mail(v);
    }
    changed
}

fn characters(rows: &mut Vec<pb::Character>) -> bool {
    let mut changed = filter(rows, |c| c.character_id != EXPLORER);
    for c in rows {
        changed |= rewards(c);
    }
    changed
}

fn unsupported_team(team: &Option<pb::SceneTeam>) -> bool {
    super::LegacyTeam::ids(team.as_ref()).contains(&EXPLORER)
}

/// Fast prefilter for server-generated prost messages. A coincidental instance
/// ID or unrelated number only triggers a typed read and keeps the original.
fn relevant(body: &[u8]) -> bool {
    const fn bytes(id: u32) -> [u8; 3] {
        [(id as u8) | 128, (id >> 7) as u8 | 128, (id >> 14) as u8]
    }
    // All eight four-octet achievement keys share the same last three bytes.
    body.windows(3).any(|v| {
        v == bytes(EXPLORER) || v == bytes(31199) || v == bytes(51199) || v == bytes(FIRST_GOAL >> 7)
    })
}

#[inline]
pub(super) fn packet(id: u32, label: &str, body: Bytes) -> io::Result<Option<Bytes>> {
    if !matches!(
        id,
        1036 | 1038
            | 1040
            | 1042
            | 1044
            | 1122
            | 1126
            | 1128
            | 1332
            | 1334
            | 1336
            | 1340
            | 1400
            | 1402
            | 1404
            | 1406
            | 1408
            | 1410
            | 1412
            | 1414
            | 1416
            | 1418
            | 1420
            | 1422
            | 1446
            | 1448
            | 1450
            | 1480
            | 1482
            | 1484
            | 1486
            | 1650
            | 1658
            | 1660
            | 1662
            | 1672
            | 1678
            | 1702
            | 1720
            | 1756
            | 1760
            | 1762
            | 1764
            | 1958
            | 1960
            | 1998
            | 2104
            | 2106
            | 2112
            | 2118
            | 2128
            | 2152
            | 2702
            | 2704
    ) || explorer_enabled(label)
        || !relevant(&body)
    {
        return Ok(Some(body));
    }
    project(id, body, label)
}

fn project(id: u32, body: Bytes, label: &str) -> io::Result<Option<Bytes>> {
    let restored = super::restored(label);
    // A delayed receipt must not activate a different actor on a new socket.
    macro_rules! checked {
        ($ty:ident, $m:ident, $unsupported:expr, $edit:expr) => {
            preview(body, |$m: &mut pb::$ty| {
                if $unsupported {
                    *$m = pb::$ty { status: pb::StatusCode::BadReq as i32, ..Default::default() };
                    return true;
                }
                $edit
            })
        };
    }
    macro_rules! gear {
        ($ty:ident, $field:ident) => {
            preview(body, |m: &mut pb::$ty| {
                let mut changed = false;
                for entry in &mut m.$field {
                    changed |= owner(&mut entry.wearer_id);
                }
                changed
            })
        };
    }
    match id {
        1036 => checked!(CharacterSkillLevelUpRsp, m, m.char_id == EXPLORER, items(&mut m.items)),
        1038 => checked!(CharacterStarUpRsp, m, m.char_id == EXPLORER, items(&mut m.items)),
        1040 => checked!(CharacterLevelUpRsp, m, m.char_id == EXPLORER, false),
        1042 => checked!(CharacterLevelBreakRsp, m, m.char_id == EXPLORER, false),
        1044 => preview(body, |m: &mut pb::TeamCharExpUpdateNotice| {
            filter(&mut m.char_levels, |c| c.character_id != EXPLORER)
        }),
        1122 => preview(body, |m: &mut pb::GetMailsRsp| letters(&mut m.mails)),
        1126 => {
            preview(body, |m: &mut pb::OperateMailsRsp| letters(&mut m.mails) | items(&mut m.claim_result))
        }
        1128 => preview(body, |m: &mut pb::ReceiveMailNotice| m.mail.as_mut().is_some_and(mail)),
        1332 | 1336 => checked!(DungeonEnterRsp, m, unsupported_team(&m.team), {
            m.dungeon_data.as_mut().is_some_and(|d| dungeon(d, restored)) | items(&mut m.update_item)
        }),
        1334 => preview(body, |m: &mut pb::DungeonViewRsp| {
            m.dungeon_data.as_mut().is_some_and(|d| dungeon(d, restored))
        }),
        1340 => preview(body, |m: &mut pb::DungeonFinishRsp| {
            m.dungeon_data.as_mut().is_some_and(|d| dungeon(d, restored))
                | items(&mut m.update_items)
                | items(&mut m.rewards)
        }),
        1400 => preview(body, |m: &mut pb::PackNotice| items(&mut m.items)),
        1402 => gear!(GetWeaponRsp, weapons),
        1404 => gear!(GetArmorRsp, armors),
        1406 => gear!(GetPosterRsp, posters),
        1408 | 1412 | 1414 => preview(body, |m: &mut pb::TempPackSortRsp| {
            m.temp_pack.as_mut().is_some_and(|p| infos(&mut p.item_infos))
        }),
        1410 => preview(body, |m: &mut pb::TempPackItemStoreRsp| items(&mut m.items)),
        1416 => preview(body, |m: &mut pb::GetAllCharacterEquipRsp| items(&mut m.items)),
        1418 => preview(body, |m: &mut pb::CharacterEquipUpdateRsp| {
            characters(&mut m.character) | items(&mut m.items)
        }),
        1420 => preview(body, |m: &mut pb::CharacterEquipPresetSwitchRsp| items(&mut m.items)),
        1422 => preview(body, |m: &mut pb::PosterStarUpRsp| characters(&mut m.character)),
        1446 => preview(body, |m: &mut pb::GachaRsp| items(&mut m.items)),
        1448 => preview(body, |m: &mut pb::GachaFullPickRsp| items(&mut m.item)),
        1450 => preview(body, |m: &mut pb::GachaRecordRsp| filter(&mut m.records, |r| !exclusive(r.item_id))),
        1480 => checked!(GetCharacterAchievementListRsp, m, m.character_id == EXPLORER, {
            filter(&mut m.character_achievement_lst, |a| !goal(a.achieve_id))
                | filter(&mut m.rewarded_id_lst, |&id| !goal(id))
        }),
        1482 => checked!(GetCharacterAchievementAwardRsp, m, m.character_id == EXPLORER, items(&mut m.items)),
        1484 => checked!(
            GetCharacterAchievementUnlockPaymentRsp,
            m,
            m.character_id == EXPLORER,
            items(&mut m.update_item)
        ),
        1486 => preview(body, |m: &mut pb::GetCharacterAchievementBadgeAwardRsp| {
            items(&mut m.update_items)
                | filter(&mut m.achieves, |a| !goal(a.achieve_id))
                | filter(&mut m.rewarded_achievement_id_lst, |&id| !goal(id))
        }),
        1650 => preview(body, |m: &mut pb::OutfitPresetUpdateNotice| characters(&mut m.chars)),
        1658 => checked!(OutfitPresetUpdateRsp, m, m.char_id == EXPLORER, false),
        1660 => checked!(OutfitPresetSwitchRsp, m, m.char_id == EXPLORER, false),
        1662 => checked!(OutfitHideSwitchRsp, m, m.char_id == EXPLORER, false),
        1672 => checked!(UpdateCharacterAppearanceRsp, m, m.char_id == EXPLORER, false),
        1678 => preview(body, |m: &mut pb::ShopBuyRsp| items(&mut m.items)),
        1702 => preview(body, |m: &mut pb::WeaponInscriptionInlaidRsp| {
            let mut changed = items(&mut m.items);
            for w in &mut m.weapon_instances {
                changed |= owner(&mut w.wearer_id);
            }
            changed
        }),
        1720 => preview(body, |m: &mut pb::AchieveNotice| filter(&mut m.achieves, |a| !goal(a.achieve_id))),
        1756 => preview(body, |m: &mut pb::GetAchieveGroupAwardRsp| items(&mut m.rewards)),
        1760 => preview(body, |m: &mut pb::GetOneAchieveAwardRsp| items(&mut m.rewards)),
        1762 => preview(body, |m: &mut pb::GetAchieveOneGroupRsp| {
            let Some(info) = &mut m.current_group_achieve_info else { return false };
            filter(&mut info.rewarded_achieve_id_lst, |&id| !goal(id))
                | filter(&mut info.achieve_lst, |a| !goal(a.achieve_id))
                | filter(&mut info.finish_achieve_lst, |a| !goal(a.achieve_id))
        }),
        1764 => {
            let m = pb::AchieveFinishNotice::decode(body.clone()).map_err(io::Error::other)?;
            Ok((!m.finish_info.is_some_and(|a| goal(a.achieve_id))).then_some(body))
        }
        1958 => preview(body, |m: &mut pb::EquipDisassembleRsp| {
            characters(&mut m.character) | items(&mut m.items)
        }),
        1960 => preview(body, |m: &mut pb::ItemUseRsp| items(&mut m.items)),
        1998 => preview(body, |m: &mut pb::GetCollectItemIdsRsp| filter(&mut m.item_ids, |&k| !exclusive(k))),
        2104 => preview(body, |m: &mut pb::PaySendGoodsNotice| items(&mut m.items)),
        2106 => preview(body, |m: &mut pb::PackNotShowNotice| items(&mut m.items)),
        2112 => preview(body, |m| abyss(m, restored)),
        2118 => checked!(AbyssTeamSwitchRsp, m, unsupported_team(&m.team), false),
        2128 => {
            let m = pb::CharacterBpBuyNotice::decode(body.clone()).map_err(io::Error::other)?;
            Ok((m.character_id != EXPLORER).then_some(body))
        }
        2152 => preview(body, |m: &mut pb::UseRedemptionCodeRsp| items(&mut m.rewards)),
        2702 => preview(body, |m: &mut pb::BossRushInfoRsp| {
            let Some(info) = &mut m.info else { return false };
            let mut changed = filter(&mut info.used_characters, |&id| visible_actor(id, restored));
            for s in &mut info.stage_infos {
                changed |= stage(s, restored);
            }
            changed
        }),
        2704 => preview(body, |m: &mut pb::BossRushStartChallengeRsp| {
            m.stage_info.as_mut().is_some_and(|s| stage(s, restored))
        }),
        _ => Ok(Some(body)),
    }
}
