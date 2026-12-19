use super::*;
use crate::management::mod_publish::{parse, uploads::Uploads};

fn files() -> Vec<Object> {
    let mut files = Vec::new();
    for (kind, path) in [
        ("host", "Mods/mod.dll"),
        ("module", "ManagedModules/Logic.dll"),
        ("data", "UserLibs/Chat.Client.dll"),
        ("media", "Resources/emoji/face.png"),
    ] {
        files.push(Object {
            kind: kind.into(),
            path: path.into(),
            sha256: sha(path.as_bytes()),
            size: path.len(),
            module_id: (kind == "module").then(|| "logic_main".into()),
            priority: (kind == "module").then_some(10),
        });
    }
    files
}

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Fixture {
    fn store(&self) -> Store {
        Store::load(
            &self.0.join("mod-publishing.json"),
            &self.0.join("discovery.json"),
        )
        .unwrap()
    }
    fn new() -> Self {
        let fixture = Fixture(env::temp_dir().join(format!(
            "mod-publish-{}",
            hex::encode(rand::random::<[u8; 16]>())
        )));
        let root = &fixture.0;
        fs::create_dir(root).unwrap();
        let rng = SystemRandom::new();
        let alg = &signature::ECDSA_P256_SHA256_FIXED_SIGNING;
        let key = EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(alg, key.as_ref(), &rng).unwrap();
        let public = hex::encode(pair.public_key().as_ref());
        let keyfile = root.join("test.der");
        let dir = root.join("store");
        fs::create_dir_all(dir.join("generations")).unwrap();
        write_new(&keyfile, key.as_ref()).unwrap();
        fs::write(
            root.join("mod-publishing.json"),
            json!({"realm":"ofsf","channel":"stable",
            "public_key":public,"private_key":keyfile,"store":dir})
            .to_string(),
        )
        .unwrap();
        fs::write(
            root.join("discovery.json"),
            json!({"realm":"ofsf","channel":"stable","publicKey":public}).to_string(),
        )
        .unwrap();
        let store = fixture.store();
        let generation = store.generation(4);
        let directory = store.documents(&generation);
        fs::create_dir_all(&directory).unwrap();
        fs::create_dir(generation.join("objects")).unwrap();
        for file in files() {
            write_new(
                &generation.join("objects").join(file.sha256),
                file.path.as_bytes(),
            )
            .unwrap();
        }
        let raw=json!({"realm":"ofsf","channel":"stable","schema":1,"sequence":4,"release_id":"taptap-4",
            "host_abi":ABI,"issued_at":now(),"expires_at":now()+60,"objects":files()}).to_string();
        write_new(&directory.join("current.json"), raw.as_bytes()).unwrap();
        write_new(
            &directory.join("current.sig"),
            store.sign(raw.as_bytes()).unwrap().as_bytes(),
        )
        .unwrap();
        fs::write(
            dir.join("active.json"),
            json!({"sequence":4,"digest":sha(raw.as_bytes())}).to_string(),
        )
        .unwrap();
        fixture
    }
}

#[test]
fn managed_content_matches_launcher_and_protects_server_paths() {
    let mut table = files();
    validate(&table).unwrap();
    let mut add = table[1].clone();
    add.module_id = Some("author.Extra-2".into());
    add.path = "ManagedModules/Extra.dll".into();
    table.push(add);
    validate(&table).unwrap();
    table[4].module_id = Some("LOGIC_MAIN".into());
    assert!(validate(&table).is_err());
    table.pop();
    for path in [
        "../a.png",
        "Resources/../a.png",
        "Resources/x.dll.png",
        "Resources/config.json",
        "Resources/aux.jpg",
        "Resources/COM0.png",
        "Modules/user.dll",
        "Resources/app.exe",
        "Resources/A\\B.gif",
        "Resources/C:/a.png",
        "Resources//foo.png",
    ] {
        table[3].path = path.into();
        assert!(validate(&table).is_err(), "{path}");
    }
    table.pop();
    table[1].module_id = Some("other".into());
    assert!(validate(&table).is_err());
    assert!(parse(&json!({"action":"status","private_key":"x"})).is_err());
    assert!(
        parse(&json!({"action":"publish","files":files(),"base_sequence":4,"sequence":1})).is_err()
    );
}

#[test]
fn chunks_are_idempotent_bounded_and_revision_scoped() {
    let mut uploads = Uploads::default();
    let owner = ("author".to_owned(), 10);
    let hash = sha(b"abc");
    let first = uploads
        .append(owner.clone(), hash.clone(), 3, 0, "YQ==")
        .unwrap();
    assert_eq!(
        first,
        uploads
            .append(owner.clone(), hash.clone(), 3, 0, "YQ==")
            .unwrap()
    );
    assert!(uploads
        .append(owner.clone(), hash.clone(), 3, 0, "Yg==")
        .is_err());
    assert!(uploads
        .append(owner.clone(), hash.clone(), 3, 2, "Yw==")
        .is_err());
    assert!(uploads
        .append(owner.clone(), hash.clone(), 3, 1, "eHg=")
        .is_err());
    let complete = uploads
        .append(owner.clone(), hash.clone(), 3, 0, "YWJj")
        .unwrap();
    assert_eq!(complete["complete"], true);
    let mut table = files();
    table[1].size = 3;
    table[1].sha256 = hash.clone();
    assert_eq!(uploads.ready(&owner, &table).len(), 1);
    for who in [("author".into(), 11), ("other".into(), 10)] {
        assert!(uploads.ready(&who, &table).is_empty());
    }
    uploads.release(&owner, &table);
    assert!(uploads.ready(&owner, &table).is_empty());
    for i in 0..4 {
        uploads
            .append(owner.clone(), sha(&[i]), FILE_BYTES, 0, "YQ==")
            .unwrap();
    }
    assert!(uploads.append(owner, hash, 3, 0, "YWJj").is_err());
}

#[test]
fn signed_generation_cas_failure_isolation_and_rollback() {
    let fixture = Fixture::new();
    let before = fixture.store().status(None).unwrap();
    let mut table = files();
    let data = b"updated";
    table[1].sha256 = sha(data);
    table[1].size = data.len();
    assert!(fixture
        .store()
        .prepare(4, table.clone(), Objects::new())
        .is_err());
    let uploaded = Objects::from([(sha(data), Arc::new(data.to_vec()))]);
    let pending = fixture
        .store()
        .prepare(4, table.clone(), uploaded.clone())
        .unwrap();
    assert!(fixture.store().prepare(4, files(), Objects::new()).is_err());
    assert_eq!(before, fixture.store().status(None).unwrap());
    fs::remove_file(&pending.temporary).unwrap();
    assert!(pending.activate().is_err());
    assert_eq!(before, fixture.store().status(None).unwrap());
    let after = fixture
        .store()
        .prepare(4, table, uploaded)
        .unwrap()
        .activate()
        .unwrap();
    assert_eq!(after["sequence"], 5);
    assert_eq!(after, fixture.store().status(None).unwrap());
    assert!(fixture.store().prepare(4, files(), Objects::new()).is_err());
    let earlier = fixture.store().status(Some(4)).unwrap();
    assert_eq!(earlier["sequence"], 5);
    assert_eq!(earlier["files"], before["files"]);
    let rollback = fixture
        .store()
        .prepare(5, files(), Objects::new())
        .unwrap()
        .activate()
        .unwrap();
    assert_eq!(rollback["sequence"], 6);
    assert_eq!(rollback["files"], before["files"]);
    assert_eq!(rollback["history"].as_array().unwrap().len(), 3);
    let store = fixture.store();
    let dir = store.documents(&store.generation(6));
    let sig = fs::read_to_string(dir.join("current.sig")).unwrap();
    assert_eq!(sig.len(), 128);
    assert_eq!(sig, sig.to_ascii_lowercase());
    fs::write(dir.join("current.sig"), "0".repeat(128)).unwrap();
    assert!(store.status(None).is_err());
}

use std::sync::Arc;

#[test]
fn status_requires_the_signing_key_to_match_discovery() {
    let fixture = Fixture::new();
    let other = Fixture::new();
    let store = fixture.store();
    fs::copy(other.store().private_key, &store.private_key).unwrap();
    assert!(store.active().is_ok());
    assert!(store.status(None).is_err());
}

fn addon(name: &str, data: &[u8]) -> Object {
    Object {
        kind: "module".into(),
        path: format!("ManagedModules/OfSdk_{name}.dll"),
        sha256: sha(data),
        size: data.len(),
        module_id: Some(format!("ofsdk_{name}")),
        priority: Some(210),
    }
}

fn switch(file: &Object, enabled: bool) -> Toggle {
    Toggle {
        module_id: file.module_id.clone().unwrap(),
        sha256: file.sha256.clone(),
        enabled,
    }
}

#[test]
fn switch_one_module_past_history_window_and_keep_the_other_upgrade() {
    let fixture = Fixture::new();
    let first = addon("alpha", b"one");
    let second = addon("beta", b"two");
    let revised = addon("beta", b"three");
    let mut both = files();
    both.extend([first.clone(), second.clone()]);
    let data = [b"one".as_slice(), b"two"]
        .into_iter()
        .map(|bytes| (sha(bytes), Arc::new(bytes.to_vec())))
        .collect();
    let add = fixture.store().prepare(4, both, data).unwrap();
    assert_eq!(add.changes["enabled"], json!(["ofsdk_alpha", "ofsdk_beta"]));
    add.activate().unwrap();
    let store = fixture.store();
    assert!(store.toggle_files(4, vec![switch(&first, false)]).is_err());
    assert!(store
        .toggle_files(5, vec![switch(&files()[1], false)])
        .is_err());
    assert!(store.toggle_files(5, vec![switch(&first, true)]).is_err());
    assert!(store
        .toggle_files(5, vec![switch(&first, false); 2])
        .is_err());
    assert!(store
        .toggle_files(5, vec![switch(&revised, false)])
        .is_err());
    let left = store.toggle_files(5, vec![switch(&first, false)]).unwrap();
    let pending = store.prepare(5, left, Objects::new()).unwrap();
    assert_eq!(pending.changes["disabled"], json!(["ofsdk_alpha"]));
    let off = pending.activate().unwrap();
    assert_eq!(off["inactive_modules"][0]["sequence"], 5);
    let mut latest = files();
    latest.push(revised.clone());
    let uploads = Objects::from([(revised.sha256.clone(), Arc::new(b"three".to_vec()))]);
    let update = fixture.store().prepare(6, latest.clone(), uploads).unwrap();
    assert_eq!(update.changes["updated"], json!(["ofsdk_beta"]));
    update.activate().unwrap();
    let end = 7 + HISTORY as u64;
    for base in 7..end {
        fixture
            .store()
            .prepare(base, latest.clone(), Objects::new())
            .unwrap()
            .activate()
            .unwrap();
    }
    let fresh = fixture.store();
    let state = fresh.status(None).unwrap();
    assert_eq!(state["history"].as_array().unwrap().len(), HISTORY);
    assert_eq!(state["inactive_modules"].as_array().unwrap().len(), 1);
    assert_eq!(state["inactive_modules"][0]["file"], json!(first));
    let back = fresh.toggle_files(end, vec![switch(&first, true)]).unwrap();
    let on = fresh
        .prepare(end, back, Objects::new())
        .unwrap()
        .activate()
        .unwrap();
    latest.push(first.clone());
    assert_eq!(on["files"], json!(latest));
    assert_eq!(on["inactive_modules"], json!([]));
    let store = fixture.store();
    let dir = store.generation(end + 1).join("objects");
    assert_eq!(fs::read(dir.join(first.sha256)).unwrap(), b"one");
    assert_eq!(fs::read(dir.join(revised.sha256)).unwrap(), b"three");
    assert!(store.status(Some(5)).is_ok());
}

#[test]
fn reserved_sdk_id_cannot_move_to_another_slot() {
    let mut table = files();
    table.push(addon("pack_1", b"x"));
    validate(&table).unwrap();
    table[4].module_id = Some("ofsdk_other".into());
    assert!(validate(&table).is_err());
    table[4].module_id = Some("author".into());
    assert!(validate(&table).is_err());
    for bad in ["a", "_a", "012", "with-dash", "AAAA", "abcdefghijklmnopq"] {
        table[4] = addon(bad, b"x");
        assert!(validate(&table).is_err());
    }
}

#[test]
fn disabled_module_metadata_never_substitutes_for_signed_bytes() {
    let fixture = Fixture::new();
    let pack = addon("trail", b"v1");
    let mut both = files();
    both.push(pack.clone());
    let data = Objects::from([(pack.sha256.clone(), Arc::new(b"v1".to_vec()))]);
    fixture
        .store()
        .prepare(4, both, data)
        .unwrap()
        .activate()
        .unwrap();
    fixture
        .store()
        .prepare(5, files(), Objects::new())
        .unwrap()
        .activate()
        .unwrap();

    let store = fixture.store();
    let selected = store.toggle_files(6, vec![switch(&pack, true)]).unwrap();
    let previous = store.generation(5);
    let object = previous.join("objects").join(&pack.sha256);
    fs::write(&object, b"v2").unwrap();
    assert!(fixture
        .store()
        .prepare(6, selected.clone(), Objects::new())
        .is_err());
    fs::write(object, b"v1").unwrap();
    fs::write(store.documents(&previous).join("current.sig"), b"invalid").unwrap();
    assert!(fixture
        .store()
        .prepare(6, selected, Objects::new())
        .is_err());
    assert_eq!(store.active().unwrap().0.sequence, 6);
    assert!(!store.generation(7).exists());
}
