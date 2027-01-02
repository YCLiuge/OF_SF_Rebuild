//! Project character views for retail, restored and opt-in resource catalogues.
use crate::proto as pb;
use prost::{
    bytes::Bytes,
    encoding::{decode_key, decode_varint, skip_field, WireType},
    Message,
};
use std::{collections::HashMap, sync::OnceLock};

pub(crate) const EXPLORER: u32 = 101099;
// Fei is the only retail character using weapon type 15.
pub(crate) const EXPLORER_FALLBACK: u32 = 101001;

mod peer;
pub(crate) use peer::peer_packet;
mod owner;
pub(crate) use owner::{blocked_request, inventory_view, owner_team};

pub(crate) fn explorer_enabled(label: &str) -> bool {
    label == "5099-03-01-06-20-13"
}

pub fn restored(label: &str) -> bool {
    let b = label.as_bytes();
    if b.len() != 19
        || !b.iter().enumerate().all(|(i, c)| {
            if matches!(i, 4 | 7 | 10 | 13 | 16) {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
    {
        return false;
    }
    let year = label[..4].parse::<u16>().expect("four ASCII digits");
    [4600, 4800, 5000, 6000, 6200]
        .iter()
        .any(|&y| (y..=y + 136).contains(&year))
}
// The issued presets include the restored character overrides. In particular
// 102004 borrows 102002's body and has no hair or clothing in Character.json.
pub(crate) fn issued_outfit(id: u32) -> pb::SceneCharacterOutfitPreset {
    static PRESETS: OnceLock<HashMap<u32, pb::OutfitPreset>> = OnceLock::new();
    let presets = PRESETS.get_or_init(|| {
        pb::PlayerMainDataRsp::decode(super::INTRO)
            .expect("bundled starter roster")
            .characters
            .into_iter()
            .filter_map(|c| Some((c.character_id, *c.outfit_presets.first()?)))
            .collect()
    });
    // A WORLD/1 guest has no wardrobe and the optional explorer is absent
    // from the bundled starter roster. Borrow only Fei's base clothing.
    let outfit = if id == EXPLORER { EXPLORER_FALLBACK } else { id };
    let preset = presets.get(&outfit).copied().unwrap_or_default();
    pb::SceneCharacterOutfitPreset {
        hat: preset.hat,
        hair: preset.hair,
        clothes: preset.clothes,
        hide_info: preset.outfit_hide_info,
        ..Default::default()
    }
}

fn models(id: u32) -> &'static [u32] {
    match id {
        102003 => &[102001, 102002],
        102004 => &[102002, 102001],
        103001 => &[103002],
        202003 | 202004 => &[202001, 202002],
        302001 => &[302003, 302002],
        402001 => &[402002, 402003],
        403003 | 403004 => &[403001, 403002],
        _ => &[],
    }
}
pub fn hidden(id: u32) -> bool {
    !models(id).is_empty()
}

/// A resource catalogue is independent of which roles the account owns.
/// Never treat an existing row in the saved roster as session opt-in.
pub(crate) fn available(id: u32, label: &str) -> bool {
    if id == EXPLORER {
        explorer_enabled(label)
    } else {
        !hidden(id) || restored(label)
    }
}

// Keep the nine retail exclusions separate from the optional explorer.
// A regular restored PC still needs a substitute for the latter.
fn choices(id: u32, restored: bool) -> &'static [u32] {
    if id == EXPLORER {
        &[EXPLORER_FALLBACK]
    } else if restored {
        &[]
    } else {
        models(id)
    }
}

pub(crate) fn retail_id(id: u32) -> u32 {
    models(id).first().copied().unwrap_or(id)
}

pub fn main_view(main: &mut pb::PlayerMainDataRsp, label: &str) {
    let restored = restored(label);
    let enabled = explorer_enabled(label);
    if !enabled {
        main.characters.retain(|c| c.character_id != EXPLORER && (restored || !hidden(c.character_id)));
        for c in &mut main.characters { owner::rewards(c); }
        // Residents are keyed by their real character IDs in both the login
        // inventory and the garden. A model substitute could name a different seat.
        main.placed_characters.retain(|&id| available(id, label));
    }
    let owns = |id| main.characters.iter().any(|c| c.character_id == id);
    let team = main.team.get_or_insert_default();
    let slots = [team.char1, team.char2, team.char3];
    let invalid = slots[0] == 0
        || slots.iter().enumerate().any(|(index, &id)| {
            id != 0 && (!owns(id) || slots[..index].contains(&id))
        });
    if !invalid {
        return;
    }
    // Historic restore can leave its selected leader outside the loaded roster.
    // Keep the usable saved members and use the same repaired team for the
    // authenticating client and the scene actor derived from this response.
    let mut visible = [0; 3];
    let mut next = 0;
    for id in slots {
        if id != 0 && owns(id) && !visible[..next].contains(&id) {
            visible[next] = id;
            next += 1;
        }
    }
    if visible[0] == 0 {
        visible[0] = if owns(101001) {
            101001
        } else {
            main.characters.iter().map(|c| c.character_id).find(|&id| id != 0).unwrap_or(101001)
        };
    }
    *team = pb::Team { char1: visible[0], char2: visible[1], char3: visible[2] };
}

/// Assign unique retail IDs and give the rendered lead priority. If there
/// aren't enough same-weapon donors, old viewers omit a secondary slot.
pub(crate) struct LegacyTeam {
    source: [u32; 3],
    display: [u32; 3],
    restored: bool,
}

impl LegacyTeam {
    pub(crate) fn ids(team: Option<&pb::SceneTeam>) -> [u32; 3] {
        team.map_or([0; 3], |t| {
            [&t.char1, &t.char2, &t.char3].map(|slot| slot.as_ref().map_or(0, |c| c.char_id))
        })
    }

    pub(crate) fn from_ids(source: [u32; 3], restored: bool) -> Self {
        let options = source.map(|id| choices(id, restored));
        let mut display = [0; 3];
        for (slot, id) in source.into_iter().enumerate() {
            if options[slot].is_empty() && !display[..slot].contains(&id) {
                display[slot] = id;
            }
        }
        for (slot, choices) in options.into_iter().enumerate() {
            if let Some(&candidate) = choices.iter().find(|c| !display.contains(c)) {
                display[slot] = candidate;
            } else if slot == 0 {
                if let Some(&candidate) = choices.first() {
                    if let Some(previous) = display.iter_mut().find(|id| **id == candidate) {
                        *previous = 0;
                    }
                    display[0] = candidate;
                }
            }
        }
        Self { source, display, restored }
    }

    pub(crate) fn changes(&self) -> bool {
        self.source != self.display
    }

    fn recorder_id(&self, id: u32) -> Option<u32> {
        if let Some(slot) = self.source.iter().position(|&source| source == id) {
            return (self.display[slot] != 0).then_some(self.display[slot]);
        }
        // Keep a late Fei sample from moving the projected explorer.
        let stale_fei = id == EXPLORER_FALLBACK
            && self.source.contains(&EXPLORER)
            && self.display.contains(&id);
        (choices(id, self.restored).is_empty() && !stale_fei).then_some(id)
    }
}

pub fn scene_player(view: &mut pb::ScenePlayer) -> bool {
    project_player(view, false)
}

pub(crate) fn project_ids(ids: [u32; 3], restored: bool) -> [u32; 3] {
    LegacyTeam::from_ids(ids, restored).display
}

pub(crate) fn project_player(view: &mut pb::ScenePlayer, restored: bool) -> bool {
    let Some(team) = &mut view.team else { return false };
    let ids = LegacyTeam::ids(Some(team));
    if restored && !ids.contains(&EXPLORER) {
        return false;
    }
    let projection = LegacyTeam::from_ids(ids, restored);
    for (slot, member) in [&mut team.char1, &mut team.char2, &mut team.char3].into_iter().enumerate() {
        let (source, visible) = (projection.source[slot], projection.display[slot]);
        if source == visible {
            continue;
        }
        if visible == 0 {
            *member = None;
        } else if let Some(c) = member {
            c.char_id = visible;
            c.outfit_preset = Some(issued_outfit(visible));
        }
    }
    projection.changes()
}

/// A substitute character could collide with an actual resident and could
/// never be recalled by original ID. Only filter the viewer's snapshot copy.
pub(crate) fn residents(actors: &mut Vec<pb::ScenePlacedCharacter>, label: &str) {
    actors.retain(|a| available(a.character_id, label));
}

/// Keep retained records byte-for-byte apart from their projected character ID.
/// Every projected ID fits three varint octets, including padded encodings.
pub fn movement(raw: &Bytes, projection: &LegacyTeam) -> Result<Option<Bytes>, prost::DecodeError> {
    let mut output: Option<Vec<u8>> = None;
    let mut copied = 0;
    let mut record = &raw[..];
    while !record.is_empty() {
        let frame_start = raw.len() - record.len();
        let (tag, kind) = decode_key(&mut record)?;
        if (tag, kind) != (1, WireType::LengthDelimited) {
            skip_field(kind, tag, &mut record, Default::default())?;
            continue;
        }
        let n = usize::try_from(decode_varint(&mut record)?)
            .map_err(|_| prost::DecodeError::new("actor length"))?;
        let offset = raw.len() - record.len();
        let Some((mut actor, rest)) = record.split_at_checked(n) else {
            return Err(prost::DecodeError::new("short actor"));
        };
        record = rest;
        let mut last_id = None;
        while !actor.is_empty() {
            let (tag, kind) = decode_key(&mut actor)?;
            if (tag, kind) != (1, WireType::Varint) {
                skip_field(kind, tag, &mut actor, Default::default())?;
                continue;
            }
            let start = offset + n - actor.len();
            let id = decode_varint(&mut actor)? as u32;
            last_id = Some((id, start, offset + n - actor.len()));
        }
        let Some((id, start, end)) = last_id else { continue };
        match projection.recorder_id(id) {
            Some(visible) if visible == id => {}
            Some(mut donor) => {
                let out = output.get_or_insert_with(|| Vec::with_capacity(raw.len()));
                out.extend_from_slice(&raw[copied..start]);
                for i in start..end {
                    out.push((donor as u8 & 127) | if i + 1 < end { 128 } else { 0 });
                    donor >>= 7;
                }
                copied = end;
            }
            None => {
                let out = output.get_or_insert_with(|| Vec::with_capacity(raw.len()));
                out.extend_from_slice(&raw[copied..frame_start]);
                copied = offset + n;
            }
        }
    }
    Ok(output.map(|mut out| {
        out.extend_from_slice(&raw[copied..]);
        out.into()
    }))
}

#[cfg(test)]
mod projection_tests {
    use super::*;

    #[test]
    fn resident_ids_agree_between_login_snapshot_placement_and_recall() {
        let ids = [
            101001, 102001, 102002, 102003, 102004, 103001, 202003, 202004, 302001, 402001,
            403003, 403004, EXPLORER,
        ];
        let saved = pb::PlayerMainDataRsp {
            placed_characters: ids.to_vec(),
            characters: ids.iter().map(|&character_id| pb::Character {
                character_id, ..Default::default()
            }).collect(),
            team: Some(pb::Team { char1: 102001, char2: 102002, char3: 101001 }),
            ..Default::default()
        };
        for (label, visible) in [
            ("2026-11-25-19-54-41", 3),
            ("5072-07-23-21-41-38", 12),
            ("5099-03-01-06-20-13", 13),
        ] {
            let mut login = saved.clone();
            main_view(&mut login, label);
            assert_eq!(login.placed_characters, &ids[..visible]);
            assert_eq!(login.characters, &saved.characters[..visible]);
            assert_eq!(login.team, saved.team);
            let mut snapshot = ids.iter().enumerate().map(|(i, &character_id)| {
                pb::ScenePlacedCharacter {
                    character_id, furniture_id: -(i as i64 + 1), ..Default::default()
                }
            }).collect::<Vec<_>>();
            let original = snapshot.clone();
            residents(&mut snapshot, label);
            assert_eq!(snapshot, &original[..visible]);
            for (index, &character_id) in ids.iter().enumerate() {
                let resident = pb::ScenePlacedCharacter {
                    character_id, furniture_id: -7, seat_id: 1,
                    outfit_preset: Some(pb::SceneCharacterOutfitPreset {
                        hat: 102003, ..Default::default()
                    }),
                };
                for notice in [
                    pb::GardenPlaceCharacterNotice {
                        status: 1, character: Some(resident), ..Default::default()
                    },
                    pb::GardenPlaceCharacterNotice {
                        status: 1, remove_character_id: character_id, ..Default::default()
                    },
                ] {
                    let body = Bytes::from(notice.encode_to_vec());
                    let actual = peer_packet(2628, label, body.clone()).unwrap();
                    assert_eq!(actual, (index < visible).then_some(body), "{label} {character_id}");
                }
            }
        }
    }

    #[test]
    fn resident_replacement_retains_only_the_supported_operation() {
        let change = |remove_character_id, character_id| pb::GardenPlaceCharacterNotice {
            status: 1, remove_character_id,
            character: (character_id != 0).then_some(pb::ScenePlacedCharacter {
                character_id, furniture_id: -10, seat_id: 1, ..Default::default()
            }),
        };
        for (input, expected) in [
            (change(102003, 102001), Some(change(0, 102001))),
            (change(102001, 102003), Some(change(102001, 0))),
            (change(102003, 102004), None),
        ] {
            let visible = peer_packet(2628, "", input.encode_to_vec().into()).unwrap();
            assert_eq!(visible.map(|body| pb::GardenPlaceCharacterNotice::decode(body).unwrap()), expected);
        }
    }

    #[test]
    fn replacing_a_hidden_resident_on_the_same_furniture_matches_a_fresh_snapshot() {
        let seat = |character_id, seat_id| pb::ScenePlacedCharacter {
            character_id, furniture_id: -10, seat_id, ..Default::default()
        };
        for label in ["", "5072-07-23-21-41-38"] {
            let mut saved = vec![seat(102001, 0), seat(102003, 1)];
            let mut displayed = saved.clone();
            residents(&mut displayed, label);
            for next in [102002, 102004, 102003] {
                let removed = saved.pop().unwrap();
                let added = seat(next, 1);
                saved.push(added.clone());
                for update in [
                    pb::GardenPlaceCharacterNotice {
                        status: 1, remove_character_id: removed.character_id, ..Default::default()
                    },
                    pb::GardenPlaceCharacterNotice {
                        status: 1, character: Some(added), ..Default::default()
                    },
                ] {
                    let Some(bytes) = peer_packet(2628, label, update.encode_to_vec().into()).unwrap()
                    else { continue };
                    let notice = pb::GardenPlaceCharacterNotice::decode(bytes).unwrap();
                    if let Some(row) = notice.character {
                        assert!(displayed.iter().all(|r| r.seat_id != row.seat_id
                            && r.character_id != row.character_id));
                        displayed.push(row);
                    } else {
                        displayed.retain(|r| r.character_id != notice.remove_character_id);
                    }
                }
                let mut snapshot = saved.clone();
                residents(&mut snapshot, label);
                assert_eq!(displayed, snapshot);
                assert_eq!(displayed[0], seat(102001, 0));
            }
        }
    }

    fn team(ids: [u32; 3]) -> pb::SceneTeam {
        let [char1, char2, char3] = ids.map(|char_id| {
            (char_id != 0).then(|| pb::SceneCharacter { char_id, ..Default::default() })
        });
        pb::SceneTeam { char1, char2, char3 }
    }

    fn sample(id: u32, x: i32) -> Vec<u8> {
        // ActorRecorder field 1 contains ID, position and an opaque extension.
        // Unknown fields on the outer recorder must also survive filtering.
        let mut actor = vec![8];
        prost::encoding::encode_varint(u64::from(id), &mut actor);
        actor.push(26);
        pb::Vector3 { x, ..Default::default() }.encode_length_delimited(&mut actor).unwrap();
        actor.extend([88, 37]);
        let mut record = vec![10, actor.len() as u8];
        record.extend(actor);
        record
    }

    #[test]
    fn explorer_every_starter_party_projects_the_same_models_and_recorder_slots() {
        let mut candidates = vec![0];
        candidates.extend(pb::PlayerMainDataRsp::decode(crate::profile::INTRO).unwrap()
            .characters.into_iter().map(|c| c.character_id).filter(|&id| id != EXPLORER));
        assert!(candidates.contains(&EXPLORER_FALLBACK));
        for &a in &candidates {
            for &b in &candidates {
                if a == b && a != 0 { continue; }
                for ids in [[EXPLORER, a, b], [a, EXPLORER, b], [a, b, EXPLORER]] {
                    if ids[0] == 0 { continue; }
                    let raw = |slots: [u32; 3]| slots.into_iter().enumerate()
                        .filter(|&(_, id)| id != 0)
                        .flat_map(|(i, id)| sample(id, i as i32 + 1))
                        .collect::<Vec<u8>>();
                    let source = Bytes::from(raw(ids));
                    for restored in [false, true] {
                        let mut actor = pb::ScenePlayer { team: Some(team(ids)), ..Default::default() };
                        assert!(project_player(&mut actor, restored));
                        let shown = LegacyTeam::ids(actor.team.as_ref());
                        assert_ne!(shown[0], 0);
                        assert!(!shown.contains(&EXPLORER));
                        assert!(restored || !shown.iter().copied().any(hidden));
                        assert_eq!(shown.iter().filter(|&&id| id == EXPLORER_FALLBACK).count(), 1);
                        for (i, &id) in shown.iter().enumerate() {
                            assert!(id == 0 || !shown[..i].contains(&id));
                            if ids[i] == EXPLORER {
                                let suppressed = i != 0 && ids.contains(&EXPLORER_FALLBACK);
                                assert_eq!(id, if suppressed { 0 } else { EXPLORER_FALLBACK });
                            }
                        }
                        assert!(!project_player(&mut actor, restored));
                        let projected = movement(&source, &LegacyTeam::from_ids(ids, restored)).unwrap().unwrap();
                        assert_eq!(projected.as_ref(), raw(shown).as_slice(), "{ids:?}");
                    }
                }
            }
        }
    }
}
