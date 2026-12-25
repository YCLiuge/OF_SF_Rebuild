use super::*;
use crate::content::{index_legacy, Server};
use ring::{
    rand::SystemRandom,
    signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING},
};
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

const CURRENT: &str = "/mod/v1/realms/fixture/channels/stable/current";
const DEADLINE: Duration = Duration::from_secs(10);

struct Fixture {
    root: PathBuf,
    store: PathBuf,
    key: EcdsaKeyPair,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

impl Fixture {
    fn new() -> Result<Self> {
        let random = SystemRandom::new();
        let algorithm = &ECDSA_P256_SHA256_FIXED_SIGNING;
        let key = EcdsaKeyPair::generate_pkcs8(algorithm, &random).unwrap();
        let key = EcdsaKeyPair::from_pkcs8(algorithm, key.as_ref(), &random).unwrap();
        let root =
            std::env::temp_dir().join(format!("ofsf-content-{:032x}", rand::random::<u128>()));
        fs::create_dir(&root)?;
        let root = root.canonicalize()?;
        let store = root.join("store");
        fs::create_dir(&store)?;
        let fixture = Self { root, store, key };
        fixture.configure(&fixture.store)?;
        Ok(fixture)
    }

    fn configure(&self, path: &Path) -> Result<()> {
        let config = json!({
            "store": path, "public_key": hex::encode(self.key.public_key().as_ref()),
            "realm": "fixture", "channel": "stable"
        });
        fs::write(self.root.join(CONFIG), config.to_string())?;
        Ok(())
    }

    fn generation(&self, sequence: u64) -> PathBuf {
        self.store.join("generations").join(sequence.to_string())
    }

    fn manifest(&self, sequence: u64, bytes: &[u8]) -> Result<Value> {
        let objects = self.generation(sequence).join("objects");
        fs::create_dir_all(&objects)?;
        let hash = digest(bytes);
        fs::write(objects.join(&hash), bytes)?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        Ok(json!({
            "schema": 1, "realm": "fixture", "channel": "stable", "sequence": sequence,
            "release_id": format!("test-{sequence}"), "host_abi": "overfield-melon-net6-1ff9d52-ofsf-v1",
            "issued_at": now, "expires_at": now + 3600,
            "objects": [
                {"type":"host", "path":"Mods/mod.dll", "sha256":hash, "size":bytes.len()},
                {"type":"data", "path":"UserLibs/Chat.Client.dll", "sha256":hash, "size":bytes.len()},
                {"type":"module", "path":"ManagedModules/Logic.dll", "module_id":"logic_main",
                 "priority":-1, "sha256":hash, "size":bytes.len()}
            ]
        }))
    }

    fn sign(&self, sequence: u64, manifest: &Value) -> Result<Pointer> {
        let channel = self.generation(sequence).join("manifests/fixture/stable");
        fs::create_dir_all(&channel)?;
        let raw = serde_json::to_vec(manifest)?;
        let signature = self.key.sign(&SystemRandom::new(), &raw).unwrap();
        fs::write(channel.join("current.json"), &raw)?;
        fs::write(channel.join("current.sig"), hex::encode(signature))?;
        Ok(Pointer {
            sequence,
            digest: digest(&raw),
        })
    }

    fn activate(&self, pointer: &Pointer) -> Result<()> {
        let stage = self.store.join("next.tmp");
        fs::write(
            &stage,
            json!({"sequence":pointer.sequence, "digest":pointer.digest}).to_string(),
        )?;
        fs::rename(stage, self.store.join("active.json"))?;
        Ok(())
    }

    fn publish(&self, sequence: u64, bytes: &[u8]) -> Result<Pointer> {
        let pointer = self.sign(sequence, &self.manifest(sequence, bytes)?)?;
        self.activate(&pointer)?;
        Ok(pointer)
    }
}

#[test]
fn live_config_fails_closed_and_legacy_stays_independent() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = &fixture.root;
    let legacy = root.join("legacy");
    fs::create_dir(&legacy)?;
    fs::write(legacy.join("version.txt"), b"unchanged")?;
    index_legacy(root)?;
    assert!(Server::load(root, false, true, DEADLINE, 0).is_err());
    fixture.configure(Path::new("relative"))?;
    assert!(Config::load(root).is_err());
    fs::write(root.join(CONFIG), b"not JSON")?;
    assert!(Server::load(root, false, true, DEADLINE, 0).is_err());
    let legacy = Server::load(root, true, false, DEADLINE, 0)?;
    assert_eq!(legacy.legacy["version.txt"].size, 9);
    fixture.publish(1, b"static")?;
    let fixed = Server::load(&fixture.generation(1), false, true, DEADLINE, 0)?;
    assert!(fixed.catalogs.borrow().object(&digest(b"static")).is_some());
    Ok(())
}

#[tokio::test]
async fn delivery_only_requires_settings_and_never_masks_broken_mod_catalogs() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = &fixture.root;
    let load = || Server::load(root, false, true, DEADLINE, 0);
    fs::remove_file(root.join(CONFIG))?;
    assert!(load().is_err());
    fs::write(root.join("delivery.json"), b"{")?;
    assert!(load().is_err());
    let delivery = json!({
        "store": fixture.store, "public_key": "AA==", "bytes_per_second": 1 << 20, "parallel": 1
    });
    fs::write(root.join("delivery.json"), delivery.to_string())?;
    let service = load()?;
    assert!(service.delivery.is_some());
    assert!(service.catalogs.borrow().current.manifests.is_empty());
    drop(service);

    fs::write(root.join(CONFIG), b"{")?;
    assert!(load().is_err());
    fs::remove_file(root.join(CONFIG))?;
    fs::create_dir(root.join("manifests"))?;
    assert!(load().is_err());
    // A valid managed catalog still takes precedence over the static directory.
    fixture.configure(&fixture.store)?;
    fixture.publish(1, b"with game delivery")?;
    let service = load()?;
    assert!(service.delivery.is_some());
    assert_eq!(service.catalogs.borrow().current.manifests.len(), 1);
    Ok(())
}

#[test]
fn signed_manifest_scope_paths_and_limits() -> Result<()> {
    let f = Fixture::new()?;
    let config = Config::load(&f.root)?.unwrap();
    let valid = f.manifest(1, b"abc")?;
    for (field, value) in [
        ("/realm", json!("other")),
        ("/channel", json!("test")),
        ("/sequence", json!(2)),
        ("/release_id", json!("../path")),
        ("/expires_at", json!(1)),
        ("/objects/2/module_id", json!("other")),
        ("/objects/2/priority", Value::Null),
        ("/objects/2/size", json!(4)),
        ("/objects/2/size", json!(536870913)),
        ("/objects/2/path", json!("ManagedModules/../Logic.dll")),
        ("/objects/2/path", json!("ManagedModules/CON.dll")),
        ("/objects/1/path", json!("Resources/Config.json")),
        ("/objects/1/path", json!("Resources/Test.exe.png")),
    ] {
        let mut changed = valid.clone();
        *changed.pointer_mut(field).unwrap() = value;
        let pointer = f.sign(1, &changed)?;
        f.activate(&pointer)?;
        assert!(config.verify(&pointer).is_err(), "accepted {field}");
    }
    let pointer = f.sign(1, &valid)?;
    f.activate(&pointer)?;
    assert_eq!(config.verify(&pointer)?.objects.len(), 1);
    let object = f.generation(1).join("objects").join(digest(b"abc"));
    fs::write(&object, b"xyz")?;
    assert!(config.verify(&pointer).is_err());
    fs::write(object, b"abc")?;
    fs::write(
        f.generation(1).join("manifests/fixture/stable/current.sig"),
        "0".repeat(128),
    )?;
    assert!(config.verify(&pointer).is_err());
    assert!(Server::load(&f.root, false, true, DEADLINE, 0).is_err());
    Ok(())
}

#[test]
fn rejects_replays_stale_candidates_and_malformed_pointers() -> Result<()> {
    let f = Fixture::new()?;
    let config = Config::load(&f.root)?.unwrap();
    let previous = f.publish(1, b"first")?;
    let active = f.publish(2, b"active")?;
    assert!(config.update(&active)?.is_none());
    assert!(config.verify(&previous).is_err()); // pointer changed during verification
    f.activate(&previous)?;
    assert!(config.update(&active).is_err());
    let conflicting = Pointer {
        sequence: 2,
        digest: previous.digest,
    };
    f.activate(&conflicting)?;
    assert!(config.update(&active).is_err());
    let mut next = f.publish(3, b"next")?;
    next.digest = active.digest.clone();
    f.activate(&next)?;
    assert!(config.update(&active).is_err());
    for text in [
        json!({"sequence": 2.5, "digest": active.digest}).to_string(),
        json!({"sequence": 0, "digest": active.digest}).to_string(),
        json!({"sequence": 2, "digest": active.digest.to_uppercase()}).to_string(),
        format!(
            r#"{{"sequence":2,"sequence":3,"digest":"{}"}}"#,
            active.digest
        ),
        " ".repeat(4097),
    ] {
        fs::write(f.store.join("active.json"), text)?;
        assert!(config.update(&active).is_err());
    }
    Ok(())
}

async fn request(server: &Arc<Server>, path: &str, headers: &str) -> Result<(String, TcpStream)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut client = TcpStream::connect(listener.local_addr()?).await?;
    let peer = listener.accept().await?.0;
    let server = server.clone();
    tokio::spawn(async move { server.http(peer).await.unwrap() });
    client
        .write_all(format!("GET {path} HTTP/1.1\r\n{headers}\r\n").as_bytes())
        .await?;
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(client.read_u8().await?);
    }
    Ok((String::from_utf8(head)?, client))
}

async fn body(mut stream: TcpStream) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).await?;
    Ok(bytes)
}

#[tokio::test]
async fn opaque_entry_is_single_volatile_and_cannot_fall_through_to_mods() -> Result<()> {
    let f = Fixture::new()?;
    fs::remove_file(f.root.join(CONFIG))?;
    let first = "a".repeat(32);
    let second = "b".repeat(32);
    let channel = |id: &str| format!("/mod/v1/realms/ofsf/channels/entry-{id}/current");
    // Even a static Mod with an identical channel name cannot masquerade as a directory.
    let name = format!("entry-{first}");
    let path = f.root.join("manifests/ofsf").join(&name);
    fs::create_dir_all(&path)?;
    fs::write(
        path.join("current.json"),
        json!({
            "schema":1, "realm":"ofsf", "channel":name, "sequence":1, "release_id":"t",
            "host_abi":"t", "issued_at":1, "expires_at":2, "objects":[]
        })
        .to_string(),
    )?;
    fs::write(path.join("current.sig"), "00".repeat(64))?;
    let open = || Server::load(&f.root, false, true, DEADLINE, 0).map(Arc::new);
    assert!(request(&open()?, &channel(&first), "")
        .await?
        .0
        .starts_with("HTTP/1.1 404"));
    fs::write(
        f.root.join("delivery.json"),
        json!({
            "store": f.store, "public_key":"AA==", "parallel":1, "bytes_per_second":1 << 20
        })
        .to_string(),
    )?;
    let server = open()?;
    let file = f.store.join("entry.json");
    let pending = f.store.join("next.tmp");
    let replace = |id: &str, token: &str| -> Result<()> {
        fs::write(&pending, json!({"directory":id, "entry":token}).to_string())?;
        fs::rename(&pending, &file)?;
        Ok(())
    };
    let token = format!("OFE1.{}", "A".repeat(400));
    let next = format!("OFE1.{}", "B".repeat(400));
    let absent = |id: String| {
        let server = server.clone();
        async move {
            let (head, stream) = request(&server, &channel(&id), "").await?;
            assert!(head.starts_with("HTTP/1.1 404") && head.contains("Cache-Control: no-store"));
            assert!(body(stream).await?.is_empty());
            Ok::<_, anyhow::Error>(())
        }
    };
    absent(first.clone()).await?;
    replace(&first, &token)?;
    let (head, stream) = request(&server, &channel(&first), "").await?;
    assert!(head.starts_with("HTTP/1.1 200") && head.contains("Cache-Control: no-store"));
    assert!(head.contains("text/plain") && body(stream).await? == token.as_bytes());
    absent(second.clone()).await?;
    absent(first.to_uppercase()).await?;
    replace(&first, &next)?;
    assert!(body(request(&server, &channel(&first), "").await?.1).await? == next.as_bytes());
    replace(&second, &token)?;
    absent(first.clone()).await?;
    assert!(body(request(&open()?, &channel(&second), "").await?.1).await? == token.as_bytes());
    fs::write(&file, b"{")?;
    absent(second.clone()).await?;
    fs::write(&file, " ".repeat(8193))?;
    absent(second.clone()).await?;
    replace(&second, &next)?;
    fs::remove_file(file)?;
    absent(second).await?;
    Ok(())
}

#[tokio::test]
async fn live_http_switch_preserves_ranges_and_in_flight_downloads() -> Result<()> {
    timeout(DEADLINE, async {
        let f = Fixture::new()?;
        let original = vec![42; 4 * 65536];
        let first = f.publish(1, &original)?;
        let path = format!("/mod/v1/objects/{}", digest(&original));
        let server = Arc::new(Server::load(&f.root, false, true, DEADLINE, 65536)?);
        let mut changes = server.catalogs.clone();
        f.publish(2, b"bad")?;
        fs::write(f.generation(2).join("objects").join(digest(b"bad")), b"BAD")?;
        tokio::time::sleep(Duration::from_millis(1300)).await;
        let (head, stream) = request(&server, CURRENT, "").await?;
        assert!(head.contains(&first.digest));
        assert_eq!(digest(&body(stream).await?), first.digest);
        let (head, pending) = request(&server, &path, "").await?;
        assert!(head.starts_with("HTTP/1.1 200"));
        let next = f.publish(3, b"next")?;
        changes.changed().await?;
        let (head, stream) = request(&server, CURRENT, "").await?;
        assert!(head.contains(&next.digest));
        assert_eq!(digest(&body(stream).await?), next.digest);
        let (head, stream) = request(&server, &path, "Range: bytes=2-5\r\n").await?;
        assert!(head.starts_with("HTTP/1.1 206"));
        assert_eq!(body(stream).await?, vec![42; 4]);
        f.publish(4, b"final")?;
        changes.changed().await?;
        let (head, _) = request(&server, &path, "").await?;
        assert!(head.starts_with("HTTP/1.1 404"));
        assert_eq!(body(pending).await?, original);
        Ok::<_, anyhow::Error>(())
    })
    .await?
}
