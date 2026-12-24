use super::*;
use pb::item_info::Item;
use std::sync::OnceLock;

pub(super) fn scenery(id: u32) -> pb::SceneData {
    static MAPS: OnceLock<HashMap<u32, pb::SceneData>> = OnceLock::new();
    macro_rules! maps {
        ($($id:literal),+) => {{
            [$(($id,pb::SceneData::decode(include_bytes!(concat!("templates/",stringify!($id),".pb")).as_slice())
                .expect("bundled 1.1.12 scene"))),+].into_iter().collect()
        }};
    }
    MAPS.get_or_init(|| maps!(1, 2, 3, 4, 5, 100, 9999, 1000, 1001, 1002, 1003))
        .get(&id)
        .cloned()
        .unwrap_or_default()
}

fn issued() -> &'static pb::ScenePlayer {
    static ACTOR: OnceLock<pb::ScenePlayer> = OnceLock::new();
    ACTOR.get_or_init(|| {
        pb::ScenePlayer::decode(include_bytes!("templates/actor.pb").as_slice())
            .expect("bundled 1.1.12 starter")
    })
}
type Gear<'a> = HashMap<(bool,u32), &'a Item>;

// Older archives can reference an item in the wrong slot or a placeholder
// without a model. Keep owned mod items and authorized cross-dressing intact.
fn fits_slot(id: u32, slot: u8) -> bool {
    static CLOTHING: OnceLock<HashMap<u32, Option<u8>>> = OnceLock::new();
    let parts = CLOTHING.get_or_init(|| {
        serde_json::from_str(include_str!("templates/clothing.json")).expect("fashion catalog")
    });
    match parts.get(&id) {
        Some(None) => false,
        Some(Some(part)) => *part == slot || (slot == 3 && *part >= 3),
        None => id != 0,
    }
}

fn selected_outfit(c: &pb::Character) -> Option<&pb::OutfitPreset> {
    c.outfit_presets
        .get(c.in_use_outfit_preset_index as usize)
        .or_else(|| c.outfit_presets.first())
}

fn outfit(c: &pb::Character, gear: &Gear<'_>) -> pb::SceneCharacterOutfitPreset {
    // Hair and clothes supply the rendered body. A partial preset (for example
    // a single pendant) or missing inventory row must still produce both.
    let mut out = crate::profile::roster::issued_outfit(c.character_id);
    let Some(o) = selected_outfit(c) else {
        return out;
    };
    out.hide_info = o.outfit_hide_info.or(out.hide_info);
    // A hat is optional even on characters issued with one.
    if o.hat != out.hat {
        out.hat = 0;
    }
    macro_rules! equip {
        ($part:literal, $slot:ident, $choice:ident, $color:ident) => {
            if let Some(Item::Outfit(fashion)) = gear.get(&(false, o.$slot))
                .filter(|_| fits_slot(o.$slot, $part))
            {
                out.$slot = fashion.outfit_id;
                out.$color = fashion
                    .dye_schemes
                    .get(o.$choice as usize)
                    .filter(|d| d.is_un_lock)
                    .or_else(|| fashion.dye_schemes.iter().find(|d| d.is_un_lock))
                    .cloned();
            }
        };
    }
    equip!(0, hat, hat_dye_scheme_index, hat_dye_scheme);
    equip!(1, hair, hair_dye_scheme_index, hair_dye_scheme);
    equip!(2, clothes, clothes_dye_scheme_index, cloth_dye_scheme);
    equip!(3, ornament, ornament_dye_scheme_index, orn_dye_scheme);
    equip!(4, pend_top, pend_top_dye_scheme_index, pend_top_dye_scheme);
    equip!(
        5,
        pend_chest,
        pend_chest_dye_scheme_index,
        pend_chest_dye_scheme
    );
    equip!(
        6,
        pend_pelvis,
        pend_pelvis_dye_scheme_index,
        pend_pelvis_dye_scheme
    );
    equip!(
        7,
        pend_up_face,
        pend_up_face_dye_scheme_index,
        pend_up_face_dye_scheme
    );
    equip!(
        8,
        pend_down_face,
        pend_down_face_dye_scheme_index,
        pend_down_face_dye_scheme
    );
    equip!(
        9,
        pend_left_hand,
        pend_left_hand_dye_scheme_index,
        pend_left_hand_dye_scheme
    );
    equip!(
        10,
        pend_right_hand,
        pend_right_hand_dye_scheme_index,
        pend_right_hand_dye_scheme
    );
    equip!(
        11,
        pend_left_foot,
        pend_left_foot_dye_scheme_index,
        pend_left_foot_dye_scheme
    );
    equip!(
        12,
        pend_right_foot,
        pend_right_foot_dye_scheme_index,
        pend_right_foot_dye_scheme
    );
    out
}

fn equipped(c: &pb::Character, gear: &Gear<'_>) -> pb::SceneCharacter {
    let gather=match gear.get(&(true,c.gather_weapon)){Some(Item::Weapon(w))=>w.weapon_id,_=>c.gather_weapon};
    let mut result = pb::SceneCharacter {
        char_id: c.character_id,
        gather_weapon: if crate::economy::gathering_tool(gather){gather}else{0},
        char_lv: c.level,
        char_star: c.star,
        char_break_lv: c.max_level,
        character_appearance: Some(c.character_appearance.unwrap_or_default()),
        outfit_preset: Some(outfit(c, gear)),
        ..Default::default()
    };
    let Some(preset) = c
        .equipment_presets
        .iter()
        .find(|p| p.preset_index == c.in_use_equipment_preset_index)
    else {
        return result;
    };
    if let Some(Item::Weapon(w)) = gear.get(&(true,preset.weapon)) {
        result.weapon_id = w.weapon_id;
        result.weapon_star = w.star;
        if let Some(Item::Inscription(i)) = gear.get(&(false,w.inscription1)) {
            result.inscription_id = w.inscription1;
            result.inscription_lv = i.level;
        }
    }
    for a in &preset.armors {
        if let Some(Item::Armor(item)) = gear.get(&(true,a.armor_id)) {
            result.armors.push(pb::BaseArmor {
                armor_id: item.armor_id,
                armor_star: item.strength_level,
            })
        }
    }
    for p in &preset.posters {
        if let Some(Item::Poster(item)) = gear.get(&(true,p.poster_id)) {
            result.posters.push(pb::BasePoster {
                poster_id: item.poster_id,
                poster_star: item.star,
            })
        }
    }
    result
}

impl Scene {
    /// Decode immutable starter inventory once, for profiles still on the shared PG baseline.
    pub fn starter_inventory(intro: bool) -> &'static [pb::ItemDetail] {
        static INTRO: OnceLock<Vec<pb::ItemDetail>> = OnceLock::new();
        static PLAZA: OnceLock<Vec<pb::ItemDetail>> = OnceLock::new();
        let (cache, mut packs) = if intro {
            (
                &INTRO,
                include_bytes!("../../content/starter-packs.bin").as_slice(),
            )
        } else {
            (
                &PLAZA,
                include_bytes!("../../content/starter-plaza-packs.bin").as_slice(),
            )
        };
        cache.get_or_init(|| {
            let mut items = Vec::new();
            while !packs.is_empty() {
                assert_eq!(u32::from_be_bytes(packs[..4].try_into().unwrap()), 1400);
                let size = u32::from_be_bytes(packs[4..8].try_into().unwrap()) as usize;
                items.extend(
                    pb::PackNotice::decode(&packs[8..8 + size])
                        .expect("starter pack")
                        .items,
                );
                packs = &packs[8 + size..];
            }
            items
        })
    }
    pub(crate) fn outfit_keys(c: &pb::Character) -> Vec<i64> {
        selected_outfit(c).into_iter()
            .flat_map(crate::profile::outfits)
            .filter_map(|(id, _)| (id != 0).then_some(i64::from(id)))
            .collect()
    }

    pub(crate) fn resident_outfit(c: &pb::Character, items: &[pb::ItemDetail]) -> pb::SceneCharacterOutfitPreset {
        let gear = items.iter().filter_map(|d| {
            let item = d.main_item.as_ref()?.item.as_ref()?;
            let Item::Outfit(fashion) = item else { return None };
            Some(((false, fashion.outfit_id), item))
        }).collect();
        outfit(c, &gear)
    }

    /// Construct a public actor exclusively from a server-loaded profile and its inventory.
    pub fn appearance(main: &pb::PlayerMainDataRsp, items: &[pb::ItemDetail]) -> pb::ScenePlayer {
        let mut gear = Gear::new();
        for item in items
            .iter()
            .filter_map(|d| d.main_item.as_ref())
            .filter_map(|i| i.item.as_ref())
        {
            let key = match item {
                Item::Outfit(i) => (false,i.outfit_id),
                Item::Weapon(i) => (true,i.instance_id),
                Item::Armor(i) => (true,i.instance_id),
                Item::Poster(i) if !crate::economy::poster_compat::blocked(i.poster_id) => (true,i.instance_id),
                Item::Inscription(i) => (false,i.inscription_id),
                _ => continue,
            };
            gear.insert(key, item);
        }
        let team = main.team.unwrap_or_default();
        let member = |id| {
            if id == 0 {
                return None;
            }
            if let Some(c) = main.characters.iter().find(|c| c.character_id == id) {
                return Some(equipped(c, &gear));
            }
            let starter = issued().team.as_ref()?.char1.as_ref()?;
            (starter.char_id == id).then(|| starter.clone())
        };
        let pet=items.iter().filter_map(|d|d.main_item.as_ref()?.item.as_ref()).find_map(|i|match i{Item::Pet(p) if main.pet_instance_id!=0&&p.instance_id==main.pet_instance_id=>Some(p),_=>None});
        let mut team = pb::SceneTeam {
            char1: member(if team.char1 == 0 { 101001 } else { team.char1 }),
            char2: member(team.char2),
            char3: member(team.char3),
        };
        if team.char1.is_none() {
            team.char1 = team.char2.take().or_else(|| team.char3.take())
                .or_else(|| member(101001))
                .or_else(|| main.characters.iter().find(|c| c.character_id != 0).map(|c| equipped(c, &gear)));
        }
        pb::ScenePlayer {
            pet_item_id:pet.map_or(0,|p|p.item_id),pet_name:pet.map_or_else(String::new,|p|p.name.clone()),
            player_name: main.player_name.clone(),
            team: Some(team),
            phone_case: main.phone_case,
            avatar_frame: main.appearance.as_ref().map_or(0, |a| a.avatar_frame),
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::roster;

    #[test]
    fn every_issued_model_survives_a_missing_wardrobe_and_legacy_projection() {
        let roster = pb::PlayerMainDataRsp::decode(
            include_bytes!("../../content/starter-plaza-main.pb").as_slice(),
        )
        .unwrap();
        assert_eq!(roster.characters.len(), 36);
        for c in roster.characters {
            let id = c.character_id;
            let issued = c.outfit_presets[0];
            assert!(issued.hair != 0 && issued.clothes != 0, "missing base for {id}");
            assert!(fits_slot(issued.hair, 1) && fits_slot(issued.clothes, 2));
            let main = pb::PlayerMainDataRsp {
                characters: vec![pb::Character { character_id: id, ..Default::default() }],
                team: Some(pb::Team { char1: id, ..Default::default() }),
                ..Default::default()
            };
            let mut actor = Scene::appearance(&main, &[]);
            let lead = actor.team.as_ref().unwrap().char1.as_ref().unwrap();
            assert!(lead.character_appearance.is_some());
            let out = lead.outfit_preset.as_ref().unwrap();
            assert_eq!((out.hat, out.hair, out.clothes), (issued.hat, issued.hair, issued.clothes));
            assert_eq!(roster::scene_player(&mut actor), roster::hidden(id));
            let lead = actor.team.unwrap().char1.unwrap();
            assert_eq!(lead.char_id, roster::retail_id(id));
            let out = lead.outfit_preset.unwrap();
            assert!(out.hair != 0 && out.clothes != 0 && !roster::hidden(lead.char_id));
        }
    }

    #[test]
    fn partial_presets_keep_owned_accessories_dyes_and_hide_flags() {
        let item = |id| Item::Outfit(pb::Outfit {
            outfit_id: id,
            dye_schemes: vec![pb::OutfitDyeScheme {
                is_un_lock: true,
                scheme_index: 1,
                ..Default::default()
            }],
        });
        let (pendant, clothes, placeholder, custom) =
            (item(4645001), item(4100013), item(4300013), item(9999999));
        let gear = Gear::from([
            ((false, 4645001), &pendant),
            ((false, 4100013), &clothes),
            ((false, 4300013), &placeholder),
            ((false, 9999999), &custom),
        ]);
        let mut c = pb::Character {
            character_id: 102004,
            outfit_presets: vec![pb::OutfitPreset {
                pend_pelvis: 4645001,
                outfit_hide_info: Some(pb::OutfitHideInfo { hide_orn: true, hide_braid: false }),
                ..Default::default()
            }],
            ..Default::default()
        };
        for (hair, clothes) in [(0, 0), (4645001, 4300013), (4100013, 4200013)] {
            c.outfit_presets[0].hair = hair;
            c.outfit_presets[0].clothes = clothes;
            let out = outfit(&c, &gear);
            assert_eq!((out.hat, out.hair, out.clothes), (0, 4012022, 4012023));
            assert!(out.hair_dye_scheme.is_none() && out.cloth_dye_scheme.is_none());
            assert!(out.hide_info.unwrap().hide_orn);
            assert_eq!(out.pend_pelvis, 4645001);
            assert_eq!(out.pend_pelvis_dye_scheme.unwrap().scheme_index, 1);
        }
        c.outfit_presets[0].hair = 9999999;
        c.outfit_presets[0].clothes = 4100013;
        let out = outfit(&c, &gear);
        assert_eq!((out.hair, out.clothes), (9999999, 4100013));
        assert_eq!(out.cloth_dye_scheme.unwrap().scheme_index, 1);
    }
}
