//! Runtime projection of the client table audit. Never use a projected bag or
//! character as a replacement for the original inventory or stored presets.
use super::equipment;
use crate::proto::{self as pb, item_info::Item};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Deserialize)]
struct Audit {
    version: u32,
    no_star1: Vec<u32>,
    no_passive: Vec<u32>,
}

fn audited() -> BTreeSet<u32> {
    let audit: Audit = serde_json::from_str(include_str!("../../content/poster-client-v1.json"))
        .expect("bundled poster client audit");
    assert_eq!(audit.version, 1);
    audit.no_star1.into_iter().chain(audit.no_passive).collect()
}

// Restrict the exception to the audited stock templates that remain broken
// in this realm. A hidden illustration alone is not an invalid poster.
pub(super) fn quarantine(table: &Value) -> BTreeSet<u32> {
    fn rows(v: &Value) -> &[Value] {
        v.as_array().map(Vec::as_slice).unwrap_or_default()
    }
    let known = audited();
    let hidden: BTreeSet<_> = rows(&table["poster_illustration"]["datas"])
        .iter()
        .filter(|r| r["is_show"].as_bool() != Some(true))
        .filter_map(|r| r["i_d"].as_u64())
        .collect();
    let unusable: BTreeSet<_> = rows(&table["poster_property"]["datas"])
        .iter()
        .filter(|r| {
            !rows(&r["poster_property_group_info"]).iter().any(|t| {
                t["star"].as_u64() == Some(1) && t["spell_passive"].as_u64().is_some_and(|n| n > 0)
            })
        })
        .filter_map(|r| r["i_d"].as_u64())
        .collect();
    rows(&table["poster"]["datas"])
        .iter()
        .filter_map(|r| {
            let id = u32::try_from(r["i_d"].as_u64()?).ok()?;
            let item = r["item_i_d"].as_u64()?;
            let property = r["property_i_d"].as_u64()?;
            let illustration = r["illustration_i_d"].as_u64()?;
            (known.contains(&id)
                && item == u64::from(id)
                && hidden.contains(&illustration)
                && unusable.contains(&property))
            .then_some(id)
        })
        .collect()
}

pub(crate) fn blocked(template: u32) -> bool {
    equipment::get().is_ok_and(|c| c.quarantined.contains(&template))
}

fn blocked_instance(d: &pb::ItemDetail) -> Option<u32> {
    match d.main_item.as_ref()?.item.as_ref()? {
        Item::Poster(p) if blocked(p.poster_id) => Some(p.instance_id),
        _ => None,
    }
}

pub(crate) fn deliver(d: &pb::ItemDetail) -> bool {
    blocked_instance(d).is_none()
}

pub(crate) fn omitted<'a>(rows: impl IntoIterator<Item = &'a pb::ItemDetail>) -> BTreeSet<u32> {
    rows.into_iter()
        .filter_map(blocked_instance)
        .filter(|&id| id != 0)
        .collect()
}

pub(crate) fn mask(actors: &mut [pb::Character], omitted: &BTreeSet<u32>) {
    if omitted.is_empty() {
        return;
    }
    for slot in actors
        .iter_mut()
        .flat_map(|c| &mut c.equipment_presets)
        .flat_map(|p| &mut p.posters)
    {
        if omitted.contains(&slot.poster_id) {
            slot.poster_id = 0;
        }
    }
}

// The slot field is an instance key. Template ids are never matched here.
pub(crate) fn referenced<'a>(
    actors: impl Iterator<Item = &'a pb::Character> + 'a,
) -> impl Iterator<Item = u32> + 'a {
    actors
        .flat_map(|c| &c.equipment_presets)
        .flat_map(|p| &p.posters)
        .map(|p| p.poster_id)
        .filter(|&id| id != 0)
}

// The client sends back a full preset, including zero placeholders for
// quarantined slots. Preserve those slots during edits to unrelated gear.
pub(super) fn restore(
    stored: &pb::EquipmentPreset,
    edited: &mut pb::EquipmentPreset,
    omitted: &BTreeSet<u32>,
) {
    for (original, slot) in stored.posters.iter().zip(&mut edited.posters) {
        if slot.poster_id == 0
            && original.poster_index == slot.poster_index
            && omitted.contains(&original.poster_id)
        {
            slot.poster_id = original.poster_id;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_confirmed_hidden_broken_stock_is_suppressed() {
        assert_eq!(audited().len(), 35);
        let mut data = json!({
            "poster_illustration":{"datas":[{"i_d":1},{"i_d":2,"is_show":true}]},
            "poster_property":{"datas":[
                {"i_d":1}, {"i_d":2,"poster_property_group_info":[{"star":1}]},
                {"i_d":3,"poster_property_group_info":[{"star":1,"spell_passive":77}]},
                {"i_d":4,"poster_property_group_info":[{"star":1,"spell_passive":0},{"star":2,"spell_passive":88}]}
            ]},
            "poster":{"datas":[]}
        });
        for (id, property, ill) in [
            (11150, 1, 1),
            (10470, 2, 1),
            (10520, 4, 1), // confirmed
            (11160, 3, 1),
            (11180, 1, 2), // fixed or made visible
            (10020, 3, 1),
            (999999, 3, 1),
            (999998, 1, 1), // other stock and extensions
        ] {
            data["poster"]["datas"].as_array_mut().unwrap().push(json!({
                "i_d":id,"item_i_d":id,"property_i_d":property,"illustration_i_d":ill
            }));
        }
        assert_eq!(quarantine(&data), [11150, 10470, 10520].into());
    }

    #[test]
    fn neutralize_only_matching_instances_without_mutating_the_save() {
        let stored = pb::Character {
            equipment_presets: vec![pb::EquipmentPreset {
                weapon: 777,
                posters: [(0, 10), (1, 20), (2, 10470)]
                    .into_iter()
                    .map(|(poster_index, poster_id)| pb::PosterInfo {
                        poster_index,
                        poster_id,
                    })
                    .collect(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut display = vec![stored.clone()];
        mask(&mut display, &[20].into());
        assert_eq!(referenced(display.iter()).collect::<Vec<_>>(), [10, 10470]);
        assert_eq!(display[0].equipment_presets[0].weapon, 777);
        assert_eq!(display[0].equipment_presets[0].posters[1].poster_id, 0);
        assert_eq!(stored.equipment_presets[0].posters[1].poster_id, 20);
        let mut sent = display[0].equipment_presets[0].clone();
        restore(&stored.equipment_presets[0], &mut sent, &[20].into());
        assert_eq!(sent, stored.equipment_presets[0]);
        sent.posters[1].poster_id = 33;
        restore(&stored.equipment_presets[0], &mut sent, &[20].into());
        assert_eq!(sent.posters[1].poster_id, 33);
    }
}
