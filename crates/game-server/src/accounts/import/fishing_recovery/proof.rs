use super::{assets, Catalog};
use anyhow::{ensure, Context, Result};
use serde::{de::MapAccess, de::Visitor, Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    io::Read,
    path::Path,
};

pub(super) const FORMAT: &str = "of-sf-rod-proof/1";
const SNAPSHOT_LIMIT: u64 = 16 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
pub(super) struct Proof {
    pub format: String,
    pub uid: u32,
    pub count: usize,
    pub digest: String,
    pub rods: Vec<[u32; 5]>,
}

pub(super) fn digest(ids: &[u32]) -> String {
    hex::encode(Sha256::digest(
        serde_json::to_vec(ids).expect("integer array"),
    ))
}

impl Proof {
    pub fn validate(&self, catalog: &Catalog) -> Result<()> {
        ensure!(
            self.format == FORMAT
                && self.uid > 0
                && (1..=super::super::GEAR_LIMIT).contains(&self.count)
                && self.digest.len() == 64
                && self
                    .digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && (1..=self.count).contains(&self.rods.len()),
            "invalid rod recovery proof"
        );
        let mut seen = BTreeSet::new();
        for &[index, template, level, star, wear] in &self.rods {
            let config = catalog
                .row("Weapon", "weapon", template)
                .context("unknown rod template")?;
            ensure!(
                index > 0
                    && index as usize <= self.count
                    && seen.insert(index)
                    && config["new_weapon_type"] == 18
                    && (1..=100).contains(&level)
                    && star <= 5
                    && config["durability"]
                        .as_u64()
                        .is_some_and(|max| u64::from(wear) <= max),
                "invalid rod specification"
            );
        }
        Ok(())
    }
}

// Multiple decoded entries may contain the same equipment. The exporter retains
// the last observation within a message type, in source document order.
fn ordered_entries<'de, D: Deserializer<'de>>(
    input: D,
) -> std::result::Result<Vec<Value>, D::Error> {
    struct Entries;
    impl<'de> Visitor<'de> for Entries {
        type Value = Vec<Value>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("decoded backup entries")
        }
        fn visit_map<M: MapAccess<'de>>(
            self,
            mut map: M,
        ) -> std::result::Result<Vec<Value>, M::Error> {
            let mut entries = Vec::new();
            while let Some((_, entry)) = map.next_entry::<String, Value>()? {
                entries.push(entry);
            }
            Ok(entries)
        }
    }
    input.deserialize_map(Entries)
}
#[derive(Deserialize)]
struct Snapshot {
    format: String,
    #[serde(default)]
    account: Value,
    #[serde(deserialize_with = "ordered_entries")]
    decoded: Vec<Value>,
}

fn documents<'a>(snapshot: &'a Snapshot, name: &'a str) -> impl Iterator<Item = &'a Value> {
    snapshot
        .decoded
        .iter()
        .filter(move |entry| entry["name"] == name)
        .flat_map(|entry| list(&entry["frames"]))
        .filter(|frame| frame["ok"] == true)
        .map(|frame| &frame["decoded"])
        .filter(|data| integer(&data["status"]) == 1)
}
fn list(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}
fn scalar(v: &Value) -> &Value {
    if v.is_object() {
        &v["v"]
    } else {
        v
    }
}
fn integer(v: &Value) -> u32 {
    scalar(v)
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0)
}
fn bounded(v: &Value) -> u32 {
    let n = integer(v);
    if n <= i32::MAX as u32 {
        n
    } else {
        0
    }
}
fn instance(v: &Value) -> u64 {
    let v = scalar(v);
    v.as_u64()
        .or_else(|| {
            v.as_str()
                .filter(|s| s.len() <= 19 && s.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|s| s.parse().ok())
        })
        .filter(|n| *n <= i64::MAX as u64)
        .unwrap_or(0)
}
fn snapshot(path: &Path) -> Result<Snapshot> {
    let mut path = path.to_owned();
    if path.is_dir() {
        let flat = path.join("snapshot.json");
        if flat.is_file() {
            path = flat
        } else {
            let matches = fs::read_dir(&path)?
                .collect::<std::io::Result<Vec<_>>>()?
                .into_iter()
                .map(|p| p.path().join("snapshot.json"))
                .filter(|p| p.is_file())
                .collect::<Vec<_>>();
            ensure!(
                matches.len() == 1,
                "choose a directory containing one snapshot.json"
            );
            path = matches[0].clone();
        }
    }
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if filename == "private-server-import.json" {
        path.set_file_name("snapshot.json");
    }
    let file = fs::File::open(&path)?;
    let mut bytes = Vec::new();
    if filename.ends_with(".zip") {
        ensure!(
            file.metadata()?.len() <= 32 * 1024 * 1024,
            "personal snapshot ZIP exceeds 32 MiB"
        );
        let mut archive = zip::ZipArchive::new(file)?;
        ensure!(archive.len() <= 128, "too many files in personal snapshot");
        let names: Vec<_> = archive
            .file_names()
            .filter(|name| {
                name.rsplit(['/', '\\'])
                    .next()
                    .is_some_and(|n| n.eq_ignore_ascii_case("snapshot.json"))
            })
            .map(str::to_owned)
            .collect();
        ensure!(names.len() == 1, "expected exactly one snapshot.json");
        let entry = archive.by_name(&names[0])?;
        ensure!(
            entry.size() <= SNAPSHOT_LIMIT,
            "snapshot.json exceeds 16 MiB"
        );
        entry.take(SNAPSHOT_LIMIT + 1).read_to_end(&mut bytes)?;
    } else {
        ensure!(
            matches!(
                filename.as_str(),
                "private-server-import.json" | "snapshot.json"
            ),
            "choose snapshot.json or its backup ZIP"
        );
        file.take(SNAPSHOT_LIMIT + 1).read_to_end(&mut bytes)?;
    }
    ensure!(
        bytes.len() as u64 <= SNAPSHOT_LIMIT,
        "snapshot.json exceeds 16 MiB"
    );
    Ok(serde_json::from_slice(
        bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes),
    )?)
}

const KINDS: [(&str, &str, &str); 3] = [
    ("weapon", "weapons", "GetWeaponRsp"),
    ("armor", "armors", "GetArmorRsp"),
    ("poster", "posters", "GetPosterRsp"),
];

pub(super) fn export(source: &Path, catalog: &Catalog) -> Result<Proof> {
    let snapshot = snapshot(source)?;
    ensure!(
        snapshot.format == "overfield-snapshot/1",
        "unsupported snapshot format"
    );
    let mains: Vec<_> = documents(&snapshot, "PlayerMainDataRsp").collect();
    let main = *mains.first().context("no decoded main role")?;
    let owners: BTreeSet<_> = mains
        .iter()
        .map(|v| integer(&v["player_id"]))
        .filter(|v| *v != 0)
        .collect();
    ensure!(owners.len() <= 1, "multiple source roles");
    let labels: BTreeSet<_> = std::iter::once(&snapshot.account["playerLabel"])
        .chain(mains.iter().map(|v| &v["player_label"]))
        .filter(|v| !v.is_null())
        .map(integer)
        .collect();
    ensure!(
        labels.len() == 1 && !labels.contains(&0),
        "backup has no confirmed public UID"
    );
    let uid = *labels.first().unwrap();
    let mut items = BTreeMap::new();
    let mut wear = BTreeMap::new();
    let mut collect = |kind: usize, part: &Value, complete: bool| {
        let template = bounded(&part[format!("{}_id", KINDS[kind].0)]);
        let iid = instance(&part["instance_id"]);
        if template == 0 || iid == 0 {
            return;
        }
        if kind == 0 && (complete || part.get("durability").is_some()) {
            wear.insert(iid, integer(&part["durability"]));
        }
        let mut row = vec![kind as u32 + 1, template];
        if kind != 2 {
            row.push(bounded(&part["level"]));
        }
        row.push(bounded(
            &part[if kind == 1 { "strength_level" } else { "star" }],
        ));
        items.insert((kind, iid), row);
    };
    for msg in [
        "PackNotice",
        "GetAllCharacterEquipRsp",
        "GetWeaponRsp",
        "GetArmorRsp",
        "GetPosterRsp",
        "GetPetRsp",
    ] {
        for doc in documents(&snapshot, msg) {
            for entry in list(&doc["items"]) {
                for (k, (field, _, _)) in KINDS.iter().enumerate() {
                    collect(k, &entry["main_item"][field], msg == "GetWeaponRsp");
                }
            }
            for (k, (_, field, rsp)) in KINDS.iter().enumerate() {
                if msg == *rsp {
                    for part in list(&doc[field]) {
                        collect(k, part, true);
                    }
                }
            }
        }
    }
    let mut ordered: Vec<_> = items.into_iter().collect();
    ordered.sort_by(|(ka, a), (kb, b)| a.cmp(b).then_with(|| ka.cmp(kb)));
    let refs: BTreeMap<_, _> = ordered
        .iter()
        .enumerate()
        .map(|(i, (k, _))| (*k, i + 1))
        .collect();
    let mut raw = vec![];
    let mut bound = BTreeSet::new();
    let mut heroes = vec![];
    for actor in list(&main["characters"]) {
        let id = bounded(&actor["character_id"]);
        if catalog
            .row("Character", "character", id)
            .is_some_and(|row| integer(&row["default_weapon_i_d"]) > 0)
        {
            heroes.push([id]);
        }
        let iid = instance(&actor["character_appearance"]["fishing_rod_instance_id"]);
        if let (Some(&index), Some(&wear)) = (refs.get(&(0, iid)), wear.get(&iid)) {
            raw.push(json!([id, index, wear]));
            bound.insert(index);
        }
    }
    for (i, ((kind, iid), row)) in ordered.iter().enumerate() {
        if *kind == 0 && (1006001..=1006010).contains(&row[1]) && !bound.contains(&(i + 1)) {
            if let Some(wear) = wear.get(iid) {
                raw.push(json!([0, i + 1, wear]));
            }
        }
    }
    let mut data = json!({"gear":ordered.into_iter().map(|(_,row)|row).collect::<Vec<_>>(),"fishing_rods":raw});
    if !bound.is_empty() {
        data["appearance"] = json!({});
    }
    let mut plan = json!({"heroes":heroes});
    // The historical proof exporter ran without realm entitlements, including
    // the complete catalogue of starter-grade equipment in its fingerprint.
    assets::equipment(catalog, &data, &mut plan, &mut json!({}), false)
        .map_err(|e| anyhow::anyhow!("{}", e.1))?;
    let gear = &plan["gear"];
    let templates: Vec<u32> = list(gear).map(|v| integer(&v[1])).collect();
    let durability: BTreeMap<u32, u32> = list(&plan["fishing_rods"])
        .map(|v| (integer(&v[1]), integer(&v[2])))
        .collect();
    let rods = durability
        .into_iter()
        .map(|(i, wear)| {
            let g = &gear[(i - 1) as usize];
            [i, integer(&g[1]), integer(&g[2]), integer(&g[3]), wear]
        })
        .collect();
    let proof = Proof {
        format: FORMAT.into(),
        uid,
        count: templates.len(),
        digest: digest(&templates),
        rods,
    };
    proof.validate(catalog)?;
    Ok(proof)
}
