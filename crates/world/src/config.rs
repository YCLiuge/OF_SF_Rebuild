use crate::frame;
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::{BufReader, Read},
    path::{Path, PathBuf},
};
use tokio_rustls::rustls::pki_types::CertificateDer;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    world: String,
    node: String,
    bind: String,
    key: PathBuf,
    nodes: BTreeMap<String, NodeConfig>,
    scenes: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeConfig {
    host: String,
    port: u16,
    cert: PathBuf,
    uids: (u32, u32),
}

pub(crate) struct Node {
    pub host: String,
    pub port: u16,
    pub cert: CertificateDer<'static>,
}

pub struct Topology {
    pub world: String,
    pub node_id: String,
    pub digest: String,
    pub owners: BTreeMap<u32, Vec<String>>,
    pub uid_ranges: BTreeMap<String, (u32, u32)>,
    pub(crate) bind: String,
    pub(crate) key: PathBuf,
    pub(crate) nodes: BTreeMap<String, Node>,
    pub(crate) pins: HashMap<[u8; 32], String>,
    pub(crate) scenes: BTreeMap<String, Value>,
}

fn valid_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

impl Topology {
    pub fn load(path: &Path) -> Result<Self> {
        let mut bytes = Vec::new();
        fs::File::open(path)?
            .take(128 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= 128 * 1024,
            "world configuration exceeds 128 KiB"
        );
        let value = frame::object(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))?;
        let c: Config = serde_json::from_value(value)?;
        ensure!(
            valid_name(&c.world) && valid_name(&c.node) && !c.bind.is_empty(),
            "invalid world identity or bind address"
        );
        ensure!(
            (1..=32).contains(&c.nodes.len()) && c.nodes.contains_key(&c.node),
            "world requires 1..32 nodes including this node"
        );
        let base = path.parent().unwrap_or(Path::new("."));
        let mut nodes = BTreeMap::new();
        let mut uid_ranges = BTreeMap::new();
        let mut identities = BTreeMap::new();
        let mut pins = HashMap::new();
        for (name, node) in c.nodes {
            let (first, last) = node.uids;
            ensure!(
                valid_name(&name)
                    && (1..=253).contains(&node.host.chars().count())
                    && node.port != 0,
                "invalid world node"
            );
            ensure!(
                first > 0 && first <= last && last < u32::MAX,
                "invalid world UID range"
            );
            ensure!(
                uid_ranges.values().all(|&(a, b)| b < first || last < a),
                "world UID ranges overlap"
            );
            let mut reader = BufReader::new(fs::File::open(base.join(node.cert))?);
            let certs = rustls_pemfile::certs(&mut reader).collect::<std::io::Result<Vec<_>>>()?;
            ensure!(
                certs.len() == 1,
                "world node {name} requires one leaf certificate"
            );
            let cert = certs.into_iter().next().expect("one certificate");
            let pin: [u8; 32] = Sha256::digest(cert.as_ref()).into();
            ensure!(
                pins.insert(pin, name.clone()).is_none(),
                "world certificate reused by multiple nodes"
            );
            identities.insert(name.clone(), json!([hex::encode(pin), first, last]));
            uid_ranges.insert(name.clone(), node.uids);
            nodes.insert(
                name,
                Node {
                    host: node.host,
                    port: node.port,
                    cert,
                },
            );
        }
        ensure!(
            (1..=4096).contains(&c.scenes.len()),
            "world requires 1..4096 scene assignments"
        );
        let mut owners = BTreeMap::new();
        for (key, assignment) in &c.scenes {
            let id: u32 = key.parse()?;
            ensure!(
                id > 0 && id <= i32::MAX as u32 && id.to_string() == *key,
                "invalid scene ID"
            );
            let names: Vec<String> = match assignment {
                Value::String(name) => vec![name.clone()],
                Value::Array(names) => names
                    .iter()
                    .map(|v| v.as_str().map(str::to_owned).context("invalid scene owner"))
                    .collect::<Result<_>>()?,
                _ => anyhow::bail!("invalid scene assignment"),
            };
            let mut seen = HashSet::new();
            ensure!(
                !names.is_empty()
                    && names
                        .iter()
                        .all(|n| nodes.contains_key(n) && seen.insert(n)),
                "expected distinct known scene owners"
            );
            owners.insert(id, names);
        }
        let canonical = serde_json::to_vec(&(&c.world, identities, &c.scenes))?;
        Ok(Self {
            world: c.world,
            node_id: c.node,
            digest: hex::encode(Sha256::digest(canonical)),
            owners,
            uid_ranges,
            bind: c.bind,
            key: base.join(c.key),
            nodes,
            pins,
            scenes: c.scenes,
        })
    }

    pub fn owner(&self, scene: u32, channel: u32) -> Option<&str> {
        let owners = self.owners.get(&scene)?;
        Some(&owners[channel.checked_sub(1)? as usize % owners.len()])
    }
}
