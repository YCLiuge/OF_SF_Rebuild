//! Projections of committed home changes. The database remains authoritative
//! for admission, inventory, capacity and fresh visits. A scene replay uses
//! the same ownership rules without reading every item on each edit.
use super::pb;
use super::pb::{
    FurnitureDetailsInfo as Item, SceneGardenData as Garden, SceneGardenOtherPlayerData as Other,
};

pub(super) enum Edit {
    Hold {
        fid: i64,
        item: u32,
    },
    Cancel(i64),
    Place {
        item: Item,
        added_points: u32,
    },
    Remove {
        fid: i64,
        points: u32,
        held: Option<u32>,
    },
}

pub(super) fn set(garden: &mut Garden, channel: u32, fid: i64, player: u32, item: Item) {
    garden.garden_furniture_info_map.insert(fid, item);
    garden.furniture_player_map.insert(fid, player);
    if player != channel {
        garden.other_player_furniture_info_map.insert(
            fid,
            Other {
                player_id: player,
                furniture_info: Some(item),
            },
        );
    } else {
        garden.other_player_furniture_info_map.remove(&fid);
    }
}

pub(super) fn hold(garden: &mut Garden, fid: i64, player: u32, item: u32) {
    garden.player_handing_furniture_info_map.insert(
        fid,
        Other {
            player_id: player,
            furniture_info: Some(Item {
                furniture_id: fid,
                furniture_item_id: item,
                ..Default::default()
            }),
        },
    );
}

pub(super) fn remove(garden: &mut Garden, fid: i64, points: u32) {
    if garden.garden_furniture_info_map.remove(&fid).is_some() {
        garden.furniture_current_point_num =
            garden.furniture_current_point_num.saturating_sub(points);
    }
    garden.furniture_player_map.remove(&fid);
    garden.other_player_furniture_info_map.remove(&fid);
}

impl Edit {
    pub(super) fn apply(self, garden: &mut Garden, channel: u32, player: u32) {
        match self {
            Edit::Hold { fid, item } => hold(garden, fid, player, item),
            Edit::Cancel(fid) => {
                garden.player_handing_furniture_info_map.remove(&fid);
            }
            Edit::Place { item, added_points } => {
                let fid = item.furniture_id;
                garden.player_handing_furniture_info_map.remove(&fid);
                set(garden, channel, fid, player, item);
                garden.furniture_current_point_num = garden
                    .furniture_current_point_num
                    .saturating_add(added_points);
            }
            Edit::Remove { fid, points, held } => {
                remove(garden, fid, points);
                if let Some(item) = held {
                    hold(garden, fid, player, item);
                }
            }
        }
    }
}

/// Applying an owner's layout never removes a visitor's furniture or preview.
pub(super) fn scheme(
    scene: &mut pb::SceneData,
    layout: &pb::GardenFurnitureBatchUpdateNotice,
    recalled: &[u32],
) {
    let g = scene.scene_garden_data.get_or_insert_with(Default::default);
    let owner = layout.player_id;
    g.furniture_player_map.retain(|fid, player| {
        if *player == owner {
            g.garden_furniture_info_map.remove(fid);
        }
        *player != owner
    });
    for &item in &layout.new_furniture_list {
        set(g, owner, item.furniture_id, owner, item);
    }
    g.furniture_current_point_num = layout.furniture_point_num;
    scene
        .placed_characters
        .retain(|actor| !recalled.contains(&actor.character_id));
}

#[cfg(test)]
mod tests {
    use super::*;
    const HOME: u32 = 1000001;
    const GUEST: u32 = HOME + 1;

    fn item(fid: i64) -> Item {
        Item {
            furniture_id: fid,
            furniture_item_id: 5043910,
            ..Default::default()
        }
    }

    #[test]
    fn guest_moves_then_holds_a_chair_without_duplicating_its_cost() {
        let mut g = Garden::default();
        Edit::Hold {
            fid: 7,
            item: 5043910,
        }
        .apply(&mut g, HOME, GUEST);
        assert_eq!(g.player_handing_furniture_info_map[&7].player_id, GUEST);
        let mut moved = item(7);
        moved.pos = Some(pb::Vector3 {
            x: 77,
            ..Default::default()
        });
        for (item, added_points) in [(item(7), 31), (moved, 0)] {
            Edit::Place { item, added_points }.apply(&mut g, HOME, GUEST);
            assert_eq!(g.garden_furniture_info_map[&7], item);
            assert_eq!(g.furniture_player_map[&7], GUEST);
            assert_eq!(
                g.other_player_furniture_info_map[&7].furniture_info,
                Some(item)
            );
            assert!(g.player_handing_furniture_info_map.is_empty());
            assert_eq!(g.furniture_current_point_num, 31);
        }
        Edit::Remove {
            fid: 7,
            points: 31,
            held: Some(5043910),
        }
        .apply(&mut g, HOME, GUEST);
        assert_eq!(
            g.player_handing_furniture_info_map[&7].furniture_info,
            Some(item(7))
        );
        Edit::Cancel(7).apply(&mut g, HOME, GUEST);
        assert_eq!(g, Garden::default());
    }

    #[test]
    fn replacing_the_owner_does_not_clear_other_players_or_previews() {
        let mut g = Garden::default();
        set(&mut g, HOME, 1, HOME, item(1));
        set(&mut g, HOME, 2, GUEST, item(2));
        hold(&mut g, 3, GUEST, 5043910);
        let mut s = pb::SceneData {
            scene_garden_data: Some(g),
            placed_characters: [11, 12]
                .into_iter()
                .map(|character_id| pb::ScenePlacedCharacter {
                    character_id,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let layout = pb::GardenFurnitureBatchUpdateNotice {
            player_id: HOME,
            furniture_point_num: 62,
            new_furniture_list: vec![item(4)],
            status: 1,
        };
        scheme(&mut s, &layout, &[11]);
        let g = s.scene_garden_data.unwrap();
        assert_eq!(g.furniture_player_map, [(2, GUEST), (4, HOME)].into());
        assert_eq!(
            g.garden_furniture_info_map,
            [(2, item(2)), (4, item(4))].into()
        );
        assert_eq!(g.other_player_furniture_info_map.len(), 1);
        assert_eq!(g.other_player_furniture_info_map[&2].player_id, GUEST);
        assert_eq!(g.player_handing_furniture_info_map[&3].player_id, GUEST);
        assert_eq!(g.furniture_current_point_num, 62);
        assert_eq!(s.placed_characters.len(), 1);
        assert_eq!(s.placed_characters[0].character_id, 12);
    }
}
