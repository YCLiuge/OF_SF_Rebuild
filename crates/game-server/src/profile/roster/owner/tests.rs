use super::*;
use crate::profile::roster::{available, main_view, peer_packet, EXPLORER_FALLBACK as FEI};

const OPT_IN: &str = "5099-03-01-06-20-13";
const RESTORED: &str = "5099-03-01-06-20-12";
const FEI_MEDAL: u32 = 41010010;

fn view<T: Message + Default>(id: u32, source: &T) -> T {
    let bytes = Bytes::from(source.encode_to_vec());
    let full = peer_packet(id, OPT_IN, bytes.clone()).unwrap().unwrap();
    assert_eq!(bytes.as_ptr(), full.as_ptr());
    T::decode(peer_packet(id, RESTORED, bytes).unwrap().unwrap()).unwrap()
}

#[test]
fn explorer_owner_relogin_preserves_raw_team_and_each_characters_progress() {
    for template in [crate::profile::INTRO, crate::profile::PLAZA] {
        let mut saved = pb::PlayerMainDataRsp::decode(template).unwrap();
        let fei = saved.characters.iter_mut().find(|c| c.character_id == FEI).unwrap();
        fei.rewarded_achievement_id_lst = vec![FEI_MEDAL];
        let donor = fei.clone();
        let mut hero = donor.clone();
        hero.character_id = EXPLORER;
        hero.rewarded_achievement_id_lst = (FIRST_GOAL..=LAST_GOAL).collect();
        hero.reward_index_lst = vec![1, 3];
        saved.characters.push(hero);
        saved.placed_characters = vec![EXPLORER, FEI];
        saved.team = Some(pb::Team { char1: EXPLORER, char2: 202003, char3: FEI });
        let raw = saved.encode_to_vec();
        for (label, n, expected) in
            [("", 27, [FEI, 0, 0]), (RESTORED, 36, [202003, FEI, 0]), (OPT_IN, 37, [EXPLORER, 202003, FEI])]
        {
            let mut login = pb::PlayerMainDataRsp::decode(raw.as_slice()).unwrap();
            main_view(&mut login, label);
            assert_eq!(login.characters.len(), n);
            let team = login.team.unwrap();
            assert_eq!([team.char1, team.char2, team.char3], expected);
            assert!(login.characters.contains(&donor));
            if label != OPT_IN {
                assert_eq!(login.placed_characters, [FEI]);
                assert!(login.characters.iter().all(|c| available(c.character_id, label)));
            } else {
                assert_eq!(login, saved);
            }
        }
    }
    let mut sparse = pb::PlayerMainDataRsp {
        characters: [EXPLORER, 101002]
            .map(|character_id| pb::Character { character_id, ..Default::default() })
            .into(),
        team: Some(pb::Team { char1: EXPLORER, ..Default::default() }),
        ..Default::default()
    };
    main_view(&mut sparse, "");
    assert_eq!(sparse.team.unwrap().char1, 101002);
}

fn base(item_id: u32) -> pb::ItemInfo {
    pb::ItemInfo {
        item_id,
        item: Some(Item::BaseItem(pb::BaseItem { item_id, num: i64::from(EXPLORER) })),
        ..Default::default()
    }
}

fn entry(item: pb::ItemInfo) -> pb::ItemDetail {
    pb::ItemDetail { main_item: Some(item), ..Default::default() }
}

#[test]
fn explorer_reconnected_receipts_cannot_restore_an_unavailable_actor() {
    let stale =
        pb::CharacterStarUpRsp { status: 1, char_id: EXPLORER, star: 5, items: vec![entry(base(31199))] };
    let rejected = pb::StatusCode::BadReq as i32;
    assert_eq!(view(1038, &stale), pb::CharacterStarUpRsp { status: rejected, ..Default::default() });
    let owned = pb::CharacterStarUpRsp { char_id: FEI, items: vec![entry(base(31101))], ..stale };
    assert_eq!(view(1038, &owned), owned);
    let team = Some(pb::SceneTeam {
        char1: Some(pb::SceneCharacter { char_id: FEI, ..Default::default() }),
        char2: Some(pb::SceneCharacter { char_id: EXPLORER, ..Default::default() }),
        ..Default::default()
    });
    let rsp = pb::DungeonEnterRsp { status: 1, team: team.clone(), ..Default::default() };
    for id in [1332, 1336] {
        assert_eq!(view(id, &rsp), pb::DungeonEnterRsp { status: rejected, ..Default::default() });
    }
    let second = pb::AbyssTeamSwitchRsp { status: 1, team };
    assert_eq!(view(2118, &second), pb::AbyssTeamSwitchRsp { status: rejected, team: None });
    let notice = pb::CharacterBpBuyNotice { character_id: EXPLORER, status: 1 };
    assert!(peer_packet(2128, RESTORED, notice.encode_to_vec().into()).unwrap().is_none());
}

#[test]
fn explorer_mixed_mail_claim_preserves_visible_rewards_and_message_ids() {
    let usable = entry(base(51101));
    let claim = pb::OperateMailsRsp {
        status: 1,
        mails: vec![pb::MailBriefData {
            mail_id: EXPLORER,
            reward: vec![entry(base(31199)), usable.clone()],
            items: vec![pb::BaseItem { item_id: 51199, num: 5 }, pb::BaseItem { item_id: 51101, num: 1 }],
            ..Default::default()
        }],
        claim_result: vec![entry(base(101099)), usable.clone()],
        deleted_mail_ids: vec![31199],
        ..Default::default()
    };
    let shown = view(1126, &claim);
    assert_eq!(shown.mails[0].mail_id, EXPLORER);
    assert_eq!(shown.deleted_mail_ids, [31199]);
    assert_eq!(shown.mails[0].items, [pb::BaseItem { item_id: 51101, num: 1 }]);
    assert_eq!(shown.mails[0].reward, [usable.clone()]);
    assert_eq!(shown.claim_result, [usable]);
}

#[test]
fn explorer_owner_warehouse_and_live_pack_filter_templates_only() {
    let mut retained = entry(base(1));
    retained.extras = vec![base(31199), base(2)];
    retained.transformed_item = vec![base(3), base(51199)];
    let weapon = pb::WeaponInstance {
        weapon_id: 123,
        instance_id: EXPLORER,
        wearer_id: EXPLORER,
        level: 31,
        ..Default::default()
    };
    let weapon_entry =
        |weapon| entry(pb::ItemInfo { item_id: 123, item: Some(Item::Weapon(weapon)), ..Default::default() });
    let mut rows = vec![
        entry(base(31199)),
        entry(base(51199)),
        entry(base(EXPLORER)),
        entry(pb::ItemInfo {
            item: Some(Item::Character(pb::Character { character_id: EXPLORER, ..Default::default() })),
            ..Default::default()
        }),
        retained.clone(),
        weapon_entry(weapon.clone()),
    ];
    let full = rows.clone();
    inventory_view(&mut rows, OPT_IN);
    assert_eq!(rows, full);
    inventory_view(&mut rows, "");
    retained.extras.remove(0);
    retained.transformed_item.pop();
    let projected = pb::WeaponInstance { wearer_id: 0, ..weapon.clone() };
    assert_eq!(rows, [retained, weapon_entry(projected.clone())]);
    let notice =
        pb::PackNotice { status: 1, items: full.clone(), temp_pack_max_size: 20, is_clear_temp_pack: true };
    assert_eq!(view(1400, &notice), pb::PackNotice { items: rows.clone(), ..notice });
    let page = pb::GetWeaponRsp { status: 1, weapons: vec![weapon], total_num: 1, end_index: 1 };
    assert_eq!(view(1402, &page), pb::GetWeaponRsp { weapons: vec![projected], ..page });
    let gift = pb::UseRedemptionCodeRsp { status: 1, code: "101099".into(), rewards: full };
    assert_eq!(view(2152, &gift), pb::UseRedemptionCodeRsp { rewards: rows, ..gift });
    let ids = pb::GetCollectItemIdsRsp {
        status: 1,
        item_ids: vec![31199, 1, 51199, FEI, EXPLORER],
        ..Default::default()
    };
    assert_eq!(view(1998, &ids).item_ids, [1, FEI]);
}

#[test]
fn explorer_owner_keeps_unrelated_achievements_and_hides_exclusive_notices() {
    let mut ids = vec![FEI_MEDAL, FIRST_GOAL - 1, LAST_GOAL + 1];
    let retained = ids.clone();
    ids.extend(FIRST_GOAL..=LAST_GOAL);
    let notice = pb::AchieveNotice {
        status: 1,
        achieves: ids
            .iter()
            .map(|&achieve_id| pb::Achieve { achieve_id, count: u64::from(FIRST_GOAL) })
            .collect(),
    };
    assert_eq!(view(1720, &notice).achieves, notice.achieves[..3]);
    let book = pb::GetAchieveOneGroupRsp {
        current_group_achieve_info: Some(pb::OneGroupAchieveInfo {
            rewarded_achieve_id_lst: ids.clone(),
            achieve_lst: notice.achieves,
            finish_achieve_lst: ids
                .iter()
                .map(|&achieve_id| pb::FinishAchieveInfo { achieve_id, ..Default::default() })
                .collect(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let shown = view(1762, &book).current_group_achieve_info.unwrap();
    assert_eq!(shown.rewarded_achieve_id_lst, retained);
    assert_eq!(shown.achieve_lst.len(), 3);
    assert_eq!(shown.finish_achieve_lst.len(), 3);
    for achieve_id in ids {
        let finish = pb::AchieveFinishNotice {
            status: 1,
            finish_info: Some(pb::FinishAchieveInfo { achieve_id, ..Default::default() }),
        };
        let wire = Bytes::from(finish.encode_to_vec());
        assert_eq!(peer_packet(1764, "", wire.clone()).unwrap().is_some(), retained.contains(&achieve_id));
        assert!(peer_packet(1764, OPT_IN, wire).unwrap().is_some());
    }
}

#[test]
fn explorer_owner_preserves_visible_participants_without_charging_fei() {
    assert_eq!(owner_team([EXPLORER, 202003, FEI], false), [FEI, 0, 0]);
    assert_eq!(owner_team([EXPLORER, 202003, FEI], true), [202003, FEI, 0]);
    let raw = pb::Team { char1: EXPLORER, char2: 101002, char3: 0 };
    let floor = pb::AbyssDungeonInfo { abyss_teams: vec![raw], finish_time: 32, ..Default::default() };
    let season = pb::AbyssSeasonInfo {
        season_id: 9,
        dungeon_info: [(1, floor.clone())].into(),
        dungeon_info0: [(1, floor.clone())].into(),
        dungeon_info50: [(1, floor)].into(),
    };
    let response = pb::AbyssInfoRsp {
        status: 1,
        abyss_info: Some(pb::AbyssInfo { season_info: [(9, season)].into(), player_id: EXPLORER }),
        in_progress_season_id: 9,
    };
    let shown = view(2112, &response).abyss_info.unwrap();
    assert_eq!(shown.player_id, EXPLORER);
    let s = &shown.season_info[&9];
    for map in [&s.dungeon_info, &s.dungeon_info0, &s.dungeon_info50] {
        assert_eq!(map[&1].finish_time, 32);
        assert_eq!(map[&1].abyss_teams, [pb::Team { char1: 101002, ..Default::default() }]);
    }
    let history = pb::BossRushInfoRsp {
        status: 1,
        info: Some(pb::BossRushInfo {
            used_characters: vec![EXPLORER, 101002],
            best_total_score: 550,
            stage_infos: vec![pb::BossRushStageInfo {
                teams: vec![pb::BossRushSeasonDetailStageTeam {
                    characters: vec![EXPLORER, 101002],
                    total_damage_hp: 999,
                    total_consume_time: 777,
                }],
                ..Default::default()
            }],
            ..Default::default()
        }),
    };
    let shown = view(2702, &history).info.unwrap();
    assert_eq!(shown.used_characters, [101002]);
    assert_eq!(shown.best_total_score, 550);
    let team = &shown.stage_infos[0].teams[0];
    assert_eq!(team.characters, [101002]);
    assert_eq!((team.total_damage_hp, team.total_consume_time), (999, 777));
    let dungeon = pb::DungeonViewRsp {
        dungeon_data: Some(pb::DungeonData { char1: EXPLORER, char3: FEI, ..Default::default() }),
        ..Default::default()
    };
    let d = view(1334, &dungeon).dungeon_data.unwrap();
    assert_eq!([d.char1, d.char2, d.char3], [FEI, 0, 0]);
}

fn request(msg_id: u32, payload: impl Message) -> Packet {
    Packet { msg_id, packet_id: 17, body: payload.encode_to_vec().into() }
}

#[test]
fn explorer_owner_direct_actions_require_the_exact_enabled_session() {
    let requests = [
        request(1039, pb::CharacterLevelUpReq { char_id: EXPLORER, nums: vec![1] }),
        request(1413, pb::TempPackWearEquipReq { index: 4, char_id: EXPLORER }),
        request(
            1485,
            pb::GetCharacterAchievementBadgeAwardReq {
                character_id: FEI,
                achievement_id: LAST_GOAL,
                ..Default::default()
            },
        ),
        request(1759, pb::GetOneAchieveAwardReq { achieve_id: FIRST_GOAL }),
        request(1959, pb::ItemUseReq { item_id: 31199, ..Default::default() }),
        request(1959, pb::ItemUseReq { choose_item_id: 51199, ..Default::default() }),
        Packet { msg_id: 1417, packet_id: 17, body: Bytes::from_static(&[8, 0xeb, 0x95, 0x86, 0]) },
    ];
    for req in &requests {
        for label in ["", RESTORED, "5099-03-01-06-20-13 ", "5099-03-01-06-20-130"] {
            assert!(!available(EXPLORER, label));
            assert!(blocked_request(req, label).unwrap(), "{}", req.msg_id);
        }
        assert!(available(EXPLORER, OPT_IN));
        assert!(!blocked_request(req, OPT_IN).unwrap());
    }
    let legitimate = request(
        1417,
        pb::CharacterEquipUpdateReq {
            char_id: FEI,
            equipment_preset: Some(pb::EquipmentPreset { weapon: EXPLORER, ..Default::default() }),
        },
    );
    assert!(!blocked_request(&legitimate, "").unwrap());
}
