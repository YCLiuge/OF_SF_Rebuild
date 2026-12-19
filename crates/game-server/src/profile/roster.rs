//! Render the original PC's nine restored characters for clients with older resources.
use crate::proto as pb;
use prost::{
    bytes::Bytes,
    encoding::{decode_key, decode_varint, skip_field, WireType},
    Message,
};
use std::{collections::HashMap, sync::OnceLock};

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
    let preset = presets.get(&id).copied().unwrap_or_default();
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

pub(crate) fn retail_id(id: u32) -> u32 {
    models(id).first().copied().unwrap_or(id)
}

pub fn main_view(main: &mut pb::PlayerMainDataRsp, label: &str) {
    if !restored(label) {
        main.characters.retain(|c| !hidden(c.character_id));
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
}

impl LegacyTeam {
    pub(crate) fn new(team: Option<&pb::SceneTeam>) -> Self {
        let source = team.map_or([0; 3], |t| {
            [&t.char1, &t.char2, &t.char3].map(|slot| slot.as_ref().map_or(0, |c| c.char_id))
        });
        let mut display = source.map(|id| if hidden(id) { 0 } else { id });
        for (slot, id) in source.into_iter().enumerate() {
            let choices = models(id);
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
        Self { source, display }
    }

    pub(crate) fn changes(&self) -> bool {
        self.source != self.display
    }

    fn recorder_id(&self, id: u32) -> Option<u32> {
        if let Some(slot) = self.source.iter().position(|&source| source == id) {
            return (self.display[slot] != 0).then_some(self.display[slot]);
        }
        (!hidden(id)).then_some(id)
    }
}

pub fn scene_player(view: &mut pb::ScenePlayer) -> bool {
    let Some(team) = &mut view.team else { return false };
    let projection = LegacyTeam::new(Some(team));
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

pub fn residents(actors: &mut [pb::ScenePlacedCharacter]) {
    for a in actors {
        if let Some(&model) = models(a.character_id).first() {
            a.character_id = model;
            a.outfit_preset = Some(issued_outfit(model));
        }
    }
}

/// Keep retained records byte-for-byte apart from their projected character ID.
/// All nine IDs and donors fit three varint octets, including padded encodings.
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
