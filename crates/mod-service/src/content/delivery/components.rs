//! One immutable Windows runtime pack. Only the launcher knows its file layout.
use super::{launcher, Artifact, Version, BLOCK};
use anyhow::{ensure, Result};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::HashMap, path::Path};

const MAX_PACK: u64 = 384 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u32,
    channel: String,
    product: String,
    sequence: u64,
    block: u64,
    pack: launcher::Binary,
}

pub(super) fn index(
    store: &Path,
    payload: &[u8],
    scope: &str,
    old: Option<&Version>,
) -> Result<(u64, HashMap<String, Artifact>)> {
    // A derived Serde struct also accepts positional arrays. Require both JSON
    // objects, then deserialize the original bytes so duplicate fields are rejected.
    ensure!(
        serde_json::from_slice::<Value>(payload)?
            .get("pack")
            .is_some_and(Value::is_object),
        "expected Windows components pack object"
    );
    let doc: Manifest = serde_json::from_slice(payload)?;
    ensure!(
        doc.schema == 1
            && doc.channel == scope
            && doc.product == "OFLauncher-components-win-x64"
            && doc.block == BLOCK,
        "invalid Windows components manifest"
    );
    launcher::verified(store, doc.pack, MAX_PACK, doc.sequence, old)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::digest::{digest, SHA256};
    use serde_json::json;
    use std::{env, fs, path::PathBuf};

    const SCOPE: &str = "ofsf.windows.components.v1";

    struct Store(PathBuf);

    impl Store {
        fn new() -> Self {
            let root = env::temp_dir().join(format!("of-components-{:x}", rand::random::<u128>()));
            fs::create_dir(&root).unwrap();
            fs::create_dir(root.join("objects")).unwrap();
            Self(root.canonicalize().unwrap())
        }

        fn publish(&self, data: &[u8]) -> Value {
            let hash = |part: &[u8]| hex::encode(digest(&SHA256, part));
            let sha = hash(data);
            fs::write(self.0.join("objects").join(&sha), data).unwrap();
            json!({
                "schema": 1, "channel": SCOPE, "product": "OFLauncher-components-win-x64",
                "sequence": 1, "block": BLOCK,
                "pack": { "sha256": sha, "size": data.len(),
                          "chunks": data.chunks(BLOCK as usize).map(hash).collect::<Vec<_>>() }
            })
        }

        fn accepts(&self, doc: &Value) -> bool {
            index(&self.0, &serde_json::to_vec(doc).unwrap(), SCOPE, None).is_ok()
        }
    }

    impl Drop for Store {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn exact_schema_and_independent_revision() {
        let store = Store::new();
        let doc = store.publish(b"component pack");
        assert!(store.accepts(&doc));
        for (field, value) in [
            ("schema", json!(2)),
            ("channel", json!("ofsf.windows.launcher.v1")),
            ("product", json!("OFLauncher-win-x64")),
            ("block", json!(BLOCK - 1)),
            ("sequence", json!(0)),
            ("sequence", json!(1_u64 << 53)),
            ("version", json!("0.7.31")),
            ("index", json!(null)),
            ("launcher", doc["pack"].clone()),
        ] {
            let mut changed = doc.clone();
            changed[field] = value;
            assert!(!store.accepts(&changed), "{field}");
        }
        let pack = &doc["pack"];
        let mut changed = doc.clone();
        changed["pack"]["filename"] = json!("local.bin");
        assert!(!store.accepts(&changed));
        changed["pack"] = json!([pack["sha256"], pack["size"], pack["chunks"]]);
        assert!(!store.accepts(&changed));
        assert!(!store.accepts(&json!([1, SCOPE, doc["product"], 1, BLOCK, pack])));
        for field in ["schema", "size"] {
            let key = format!("\"{field}\":");
            let repeated = doc.to_string().replace(&key, &format!("{key}1,{key}"));
            assert!(index(&store.0, repeated.as_bytes(), SCOPE, None).is_err());
        }
        let old = Version {
            sequence: 1,
            bytes: vec![],
            files: HashMap::new(),
        };
        assert!(index(&store.0, doc.to_string().as_bytes(), SCOPE, Some(&old)).is_err());
        let mut newer = doc;
        newer["sequence"] = json!(2);
        assert!(index(&store.0, newer.to_string().as_bytes(), SCOPE, Some(&old)).is_ok());
    }

    #[test]
    fn component_limit_and_resume_map() {
        for (size, count, valid) in [
            (0, 0, false),
            (1, 1, true),
            (BLOCK, 1, true),
            (BLOCK + 1, 1, false),
            (BLOCK + 1, 2, true),
            (384 << 20, 48, true),
            ((384 << 20) + 1, 49, false),
        ] {
            let item: launcher::Binary = serde_json::from_value(json!({
                "size": size, "sha256": "a".repeat(64), "chunks": vec!["1".repeat(64); count]
            }))
            .unwrap();
            assert_eq!(item.valid(MAX_PACK), valid, "{size} bytes, {count} chunks");
        }
    }

    #[test]
    fn verifies_each_chunk_and_the_complete_object() {
        let store = Store::new();
        let data = vec![7; BLOCK as usize + 3];
        let original = store.publish(&data);
        assert!(store.accepts(&original));
        let mut bad = original.clone();
        bad["pack"]["chunks"][1] = json!("a".repeat(64));
        assert!(!store.accepts(&bad));
        let mut bad = original.clone();
        bad["pack"]["size"] = json!(data.len() - 1);
        assert!(!store.accepts(&bad));
        let mut bad = original;
        let wrong = "b".repeat(64);
        bad["pack"]["sha256"] = json!(wrong);
        assert!(!store.accepts(&bad)); // missing
        fs::write(store.0.join("objects").join(wrong), data).unwrap();
        assert!(!store.accepts(&bad)); // valid chunk map, wrong full digest
    }
}
