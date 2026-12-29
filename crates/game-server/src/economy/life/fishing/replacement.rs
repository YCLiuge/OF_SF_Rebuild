//! Change only the slots still pointing at a rod that just broke.
use super::{rod::Rod, *};
use crate::economy::{gear, recovery};

const LAST_SWITCH: &str = "fishing_rod_switch";

fn displayed(actor: &pb::Character) -> u32 {
    actor
        .character_appearance
        .map_or(0, |a| a.fishing_rod_instance_id)
}

fn candidate(item: &pb::ItemDetail, key: u32, lead: u32, cfg: &Resources) -> Option<Rod> {
    let w = rod::rod(item, cfg)?;
    let pb::item_info::Item::Weapon(info) = item.main_item.as_ref()?.item.as_ref()? else {
        return None;
    };
    (w.instance == key && w.remaining > 0 && (info.wearer_id == 0 || info.wearer_id == lead))
        .then_some(w)
}

fn best(actor: &pb::Character, template: u32, rods: impl Iterator<Item = Rod>) -> Option<Rod> {
    // An already selected spare wins, then a copy of this model. Stable order
    // makes the fallback identical for starter, purchased and imported rods.
    rods.min_by_key(|w| {
        (
            w.instance != actor.gather_weapon && w.instance != displayed(actor),
            w.template != template,
            w.instance,
        )
    })
}

pub(super) struct Change {
    lead: u32,
    hand: Option<u32>,
    appearance: Option<u32>,
}

impl Change {
    fn apply(actor: &mut pb::Character, broken: u32, spare: &Rod) -> Self {
        let hand = (actor.gather_weapon == broken).then(|| {
            actor.gather_weapon = spare.instance;
            spare.template
        });
        let appearance = actor
            .character_appearance
            .as_mut()
            .filter(|a| a.fishing_rod_instance_id == broken)
            .map(|a| {
                a.fishing_rod_instance_id = spare.instance;
                spare.instance
            });
        Self {
            lead: actor.character_id,
            hand,
            appearance,
        }
    }

    pub(super) fn publish(self, scene: &Scene, p: &Peer) -> std::io::Result<()> {
        if scene.location(p).is_none() {
            return Ok(());
        }
        let kind = if self.appearance.is_some() {
            pb::SceneActionType::UpdateAppearance
        } else {
            pb::SceneActionType::UpdateEquip
        };
        scene.update_equipment_view(p, kind as i32, true, |view| {
            let Some(t) = view.team.as_mut() else {
                return false;
            };
            for c in [&mut t.char1, &mut t.char2, &mut t.char3]
                .into_iter()
                .flatten()
            {
                if c.char_id == self.lead {
                    // The scene hand stores a template, unlike the saved character.
                    if let Some(template) = self.hand {
                        c.gather_weapon = template;
                    }
                    if let Some(instance) = self.appearance {
                        c.character_appearance
                            .get_or_insert_default()
                            .fishing_rod_instance_id = instance;
                    }
                    return true;
                }
            }
            false
        })
    }
}

pub(super) async fn on_break(
    tx: &mut Tx<'_>,
    uid: i64,
    cast: &Cast,
    result: &pb::FishingResultNotice,
    out: &mut Frames,
) -> Result<Option<Change>, sqlx::Error> {
    let cfg = &get()?.angling;
    if cast.lead == 0
        || cast.instance == 0
        || cast.preview.cost_endurance == 0
        || !result.items.iter().any(|item| {
            rod::rod(item, cfg).is_some_and(|w| {
                w.instance == cast.instance && w.template == cast.rod && w.remaining == 0
            })
        })
    {
        return Ok(None);
    }
    let Some(mut actor) = gear::saved_actor(tx, uid, cast.lead).await? else {
        return Ok(None);
    };
    if actor.gather_weapon != cast.instance && displayed(&actor) != cast.instance {
        return Ok(None);
    }

    // Read the effective inventory AFTER the debit. Sparse overrides shadow the
    // starter durability, and imported saves may have no starter tools at all.
    let mut keys: Set<_> = rod::starter_rods()?.values().flatten().copied().collect();
    let acquired: Vec<i64> =
        sqlx::query_scalar("SELECT item_key FROM of_native_econ_items WHERE uid=$1 AND instance")
            .bind(uid)
            .fetch_all(&mut **tx)
            .await?;
    keys.extend(
        acquired
            .into_iter()
            .filter_map(|key| u32::try_from(key).ok()),
    );
    let inventory = gear::items(tx, uid, true, &keys).await?;
    let rods = inventory
        .iter()
        .filter_map(|(&key, item)| candidate(item, key, cast.lead, cfg));
    let Some(spare) = best(&actor, cast.rod, rods) else {
        return Ok(None);
    };
    let change = Change::apply(&mut actor, cast.instance, &spare);
    gear::save_actor(tx, uid, &actor).await?;
    recovery::put(
        tx,
        uid,
        LAST_SWITCH,
        &cast.lead.to_string(),
        format!("{}:{}:{}", cast.rod, cast.instance, spare.instance),
    )
    .await?;

    // 1674 has no character ID. Send an addressed character update instead,
    // separate from the catch items so the rod wear and rewards stay exact.
    let card = pb::ItemDetail {
        main_item: Some(pb::ItemInfo {
            item_id: cast.lead,
            item_tag: pb::EBagItemTag::Card as i32,
            item: Some(pb::item_info::Item::Character(actor)),
            ..Default::default()
        }),
        ..Default::default()
    };
    let pack = pb::PackNotice {
        status: OK,
        items: vec![card],
        ..Default::default()
    };
    out.push((1400, 0, pack.encode_to_vec()));
    Ok(Some(change))
}

fn prior_switch(last: &str, template: u32, request: u32) -> Option<u32> {
    let (model, pair) = last.split_once(':')?;
    let (old, new) = pair.split_once(':')?;
    if model.parse::<u32>().ok()? != template
        || (request != template && old.parse::<u32>().ok()? != request)
    {
        return None;
    }
    new.parse::<u32>().ok().filter(|id| *id != 0)
}

// Some clients repeat the previous 1397 ID on the next click. Accept only
// the last real break for this actor, while its replacement remains selected.
pub(super) async fn follow(
    tx: &mut Tx<'_>,
    uid: i64,
    lead: u32,
    request: u32,
    selected: Rod,
    cfg: &Resources,
) -> Result<Rod, sqlx::Error> {
    if selected.remaining > 0 || selected.instance == 0 || lead == 0 {
        return Ok(selected);
    }
    let Some(last) = recovery::value(tx, uid, LAST_SWITCH, &lead.to_string()).await? else {
        return Ok(selected);
    };
    let Some(new) = prior_switch(&last, selected.template, request) else {
        return Ok(selected);
    };
    let Some(actor) = gear::saved_actor(tx, uid, lead).await? else {
        return Ok(selected);
    };
    if actor.gather_weapon != new && !(actor.gather_weapon == 0 && displayed(&actor) == new) {
        return Ok(selected);
    }
    Ok(rod::weapon(tx, uid, new)
        .await?
        .as_ref()
        .and_then(|item| candidate(item, new, lead, cfg))
        .unwrap_or(selected))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(template: u32, instance: u32) -> Rod {
        Rod {
            template,
            instance,
            remaining: 1,
        }
    }

    fn actor(hand: u32, appearance: u32) -> pb::Character {
        pb::Character {
            character_id: 101001,
            gather_weapon: hand,
            character_appearance: Some(pb::CharacterAppearance {
                fishing_rod_instance_id: appearance,
                insect_net_instance_id: 14,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn prefers_equipped_then_same_model_then_stable_instance() {
        let rods = || [tool(1006002, 32), tool(1006006, 900008), tool(1006001, 31)].into_iter();
        assert_eq!(best(&actor(36, 32), 1006006, rods()).unwrap().instance, 32);
        assert_eq!(
            best(&actor(36, 36), 1006006, rods()).unwrap().instance,
            900008
        );
        assert_eq!(best(&actor(36, 36), 1006003, rods()).unwrap().instance, 31);
        assert!(best(&actor(36, 36), 1006006, std::iter::empty()).is_none());
    }

    #[test]
    fn changed_hand_and_other_appearance_survive_break() {
        let spare = tool(1006001, 31);
        for hand in [0, 14, 35, 36] {
            let mut a = actor(hand, 36);
            let change = Change::apply(&mut a, 36, &spare);
            assert_eq!(change.hand, (hand == 36).then_some(1006001));
            assert_eq!(a.gather_weapon, if hand == 36 { 31 } else { hand });
            assert_eq!(change.appearance, Some(31));
            assert_eq!(displayed(&a), 31);
            assert_eq!(a.character_appearance.unwrap().insect_net_instance_id, 14);
        }
        let mut a = actor(36, 33);
        assert_eq!(Change::apply(&mut a, 36, &spare).appearance, None);
        assert_eq!(displayed(&a), 33);
    }

    #[test]
    fn only_real_usable_owned_rods_can_replace() {
        let cfg = Resources {
            weapons: [
                (1006006, serde_json::json!({"new_weapon_type":18})),
                (1004001, serde_json::json!({"new_weapon_type":16})),
            ]
            .into(),
            events: Map::new(),
            visit: Set::new(),
            ponds: Set::new(),
            scene_names: Map::new(),
            seasonal: vec![],
            published: Set::new(),
        };
        let eligible = |weapon_id, instance_id, durability, wearer_id| {
            let item = pb::ItemDetail {
                main_item: Some(pb::ItemInfo {
                    item_id: weapon_id,
                    item: Some(pb::item_info::Item::Weapon(pb::WeaponInstance {
                        weapon_id,
                        instance_id,
                        durability,
                        wearer_id,
                        ..Default::default()
                    })),
                    ..Default::default()
                }),
                ..Default::default()
            };
            candidate(&item, 36, 101001, &cfg).is_some()
        };
        assert!(eligible(1006006, 36, 1, 0));
        assert!(eligible(1006006, 36, 1, 101001));
        assert!(!eligible(1006006, 36, 1, 101002));
        assert!(!eligible(1006006, 36, 0, 0));
        assert!(!eligible(1006006, 31, 1, 0));
        assert!(!eligible(1004001, 36, 1, 0));
    }

    #[test]
    fn only_the_previous_template_or_instance_can_follow() {
        let last = "1006006:36:900008";
        assert_eq!(prior_switch(last, 1006006, 36), Some(900008));
        assert_eq!(prior_switch(last, 1006006, 1006006), Some(900008));
        assert_eq!(prior_switch(last, 1006006, 35), None);
        assert_eq!(prior_switch(last, 1006001, 36), None);
        assert_eq!(prior_switch("invalid", 1006006, 36), None);
    }
}
