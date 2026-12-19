use anyhow::{ensure, Context, Result};
use rebuild_world::World;
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
struct Peer(Child);
impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Python, OpenSSL and the original server package"]
async fn exchange_with_original_world() -> Result<()> {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let legacy = std::env::var_os("OFSF_WORLD_TEST_LEGACY")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate_dir.join("../../../OverField-Server"));
    let root = Fixture(std::env::temp_dir().join(format!(
        "world-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    )));
    fs::create_dir(&root.0)?;
    let mut python = Peer(
        Command::new(std::env::var_os("OFSF_TEST_PYTHON").unwrap_or_else(|| "python".into()))
            .args(["-B", "-u"])
            .arg(crate_dir.join("tests/legacy_peer.py"))
            .arg(&root.0)
            .arg(legacy)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?,
    );
    let mut replies = BufReader::new(python.0.stdout.take().unwrap()).lines();
    let first: Value =
        serde_json::from_str(&replies.next().context("legacy peer did not start")??)?;
    let world = World::load(&root.0.join("a.json"))?;
    ensure!(first["manifest"] == world.topology.digest);
    ensure!(world.topology.owner(10, 1) == Some("b") && world.topology.owner(10, 2) == Some("a"));
    let (close, watch) = tokio::sync::watch::channel(false);
    let service = world
        .listen(
            Arc::new(|peer, request| Ok(json!({"source":peer,"data":request}))),
            watch,
        )
        .await?;
    let health_args = || {
        [
            std::ffi::OsString::from("--config"),
            root.0.join("a.json").into_os_string(),
            std::ffi::OsString::from("--peers"),
        ]
        .into_iter()
    };
    rebuild_world::check(health_args()).await?;
    world.probe("b").await?;
    for i in 0..12 {
        let request = json!({"sequence":i,"label":"公开频道"});
        let reply = world.call("b", request.clone()).await?;
        ensure!(reply == json!({"source":"a","data":request}));
        writeln!(python.0.stdin.as_mut().unwrap(), "{}", request)?;
        let reply: Value = serde_json::from_str(&replies.next().context("legacy RPC lost")??)?;
        ensure!(reply == json!({"source":"b","data":request}));
    }
    let mut other: Value = serde_json::from_slice(&fs::read(root.0.join("a.json"))?)?;
    let port = other["nodes"]["a"]["port"].as_u64().unwrap() as u16;
    let mut wrong_name = other.clone();
    wrong_name["nodes"]["b"]["host"] = json!("localhost");
    fs::write(
        root.0.join("wrong-name.json"),
        serde_json::to_vec(&wrong_name)?,
    )?;
    let wrong_name = World::load(&root.0.join("wrong-name.json"))?;
    ensure!(wrong_name.topology.digest == world.topology.digest);
    ensure!(wrong_name.probe("b").await.is_err());
    other["scenes"]["10"] = json!(["a", "b"]);
    fs::write(root.0.join("mismatch.json"), serde_json::to_vec(&other)?)?;
    let mismatched = World::load(&root.0.join("mismatch.json"))?;
    ensure!(mismatched.probe("b").await.is_err());
    writeln!(python.0.stdin.as_mut().unwrap(), "\"offline\"")?;
    ensure!(replies.next().context("legacy shutdown lost")?? == "true");
    ensure!(rebuild_world::check(health_args()).await.is_err());
    ensure!(
        world.call("c", json!({"alive":true})).await?
            == json!({"source":"a","data":{"alive":true}})
    );
    ensure!(
        tokio::time::timeout(Duration::from_secs(8), world.call("b", json!({})))
            .await?
            .is_err()
    );
    writeln!(python.0.stdin.as_mut().unwrap(), "\"online\"")?;
    ensure!(replies.next().context("legacy restart lost")?? == "true");
    ensure!(world.call("b", json!({"next":1})).await? == json!({"source":"a","data":{"next":1}}));
    // Shutdown wakes unauthenticated handshakes as well as idle pooled RPCs.
    let _handshake = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
    tokio::time::sleep(Duration::from_millis(20)).await;
    close.send_replace(true);
    tokio::time::timeout(Duration::from_secs(1), service).await???;
    ensure!(world.call("b", json!({})).await.is_err());
    writeln!(python.0.stdin.as_mut().unwrap(), "\"stop\"")?;
    ensure!(python.0.wait()?.success());
    Ok(())
}
