use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::OnceLock,
};

pub(super) struct Catalog {
    files: HashMap<&'static str, (PathBuf, OnceLock<Option<File>>)>,
}
struct File {
    data: Value,
    indexes: HashMap<String, HashMap<u32, usize>>,
}
impl Catalog {
    pub(super) fn new(root: &Path) -> Self {
        let names = [
            "Level",
            "WorldLevel",
            "CharacterSkills",
            "NPC",
            "Scene",
            "StoryMapPoints",
            "CollectionItem",
            "MoonStone",
            "AchieveQuest",
            "Character",
            "Quest",
            "Story",
            "Achieve",
            "Activity",
            "Item",
            "Fashion",
            "Weapon",
            "Armor",
            "Poster",
            "Pet",
            "GlobalConfig",
            "Fishing",
            "Head",
            "Achievement",
            "HomeItem",
            "ScenesConfigAsset",
            "Collection",
            "Map",
            "Area",
            "Challenge",
            "Riddle",
            "PlayerMap",
            "Badge",
            "Ability",
            "Dungeon",
            "Gathering",
            "Furniture",
            "Phone",
            "PetSkill",
        ];
        Self {
            files: names
                .into_iter()
                .map(|name| {
                    (
                        name,
                        (
                            root.join("data").join(format!("{name}.json")),
                            OnceLock::new(),
                        ),
                    )
                })
                .collect(),
        }
    }
    fn file(&self, name: &str) -> Option<&File> {
        let (path, cell) = self.files.get(name)?;
        cell.get_or_init(|| {
            let data: Value =
                serde_json::from_reader(std::io::BufReader::new(std::fs::File::open(path).ok()?))
                    .ok()?;
            let mut indexes = HashMap::new();
            for (name, table) in data.as_object()? {
                let Some(rows) = table.get("datas").and_then(Value::as_array) else {
                    continue;
                };
                let primary = match name.as_str() {
                    "head" => "head_i_d",
                    "home_item" => "item_i_d",
                    "stone_area_data" => "scene_i_d",
                    _ => "i_d",
                };
                let index = rows
                    .iter()
                    .enumerate()
                    .filter_map(|(i, row)| Some((row[primary].as_u64()?.try_into().ok()?, i)))
                    .collect();
                indexes.insert(name.clone(), index);
            }
            Some(File { data, indexes })
        })
        .as_ref()
    }
    pub(super) fn raw(&self, file: &str) -> Option<&Value> {
        Some(&self.file(file)?.data)
    }
    pub(super) fn table(&self, file: &str, key: &str) -> Option<&Value> {
        self.file(file)?.data.get(key)
    }
    pub(super) fn row(&self, file: &str, key: &str, id: u32) -> Option<&Value> {
        let f = self.file(file)?;
        let i = *f.indexes.get(key)?.get(&id)?;
        f.data.get(key)?.get("datas")?.get(i)
    }
}
