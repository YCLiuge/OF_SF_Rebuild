//! Length-bound, typed stdio messages. No raw game frames, credentials or callbacks.
use crate::policy::Address;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io::{self, Read, Write};

pub const MAX_IPC: usize = 128 * 1024;
pub const MAX_BATCH: usize = 256;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {
    pub target: Address,
    pub expected_prefix: String,
    /// Partner room keys. World channels are always raw numbers.
    pub rooms: Vec<u32>,
    pub channels: Vec<u32>,
    #[serde(default)]
    pub mesh: bool,
    #[serde(default)]
    pub ignored: Vec<String>,
    #[serde(default)]
    pub site: String,
}

/// v2 does not bind node names to public addresses.
#[derive(Debug, PartialEq, Eq, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub origin: String,
    pub hops: u16,
    pub confirmed: bool,
    pub ignored: bool,
    pub visitors: u16,
    pub dropped: u64,
}

// Internal identity bit, never a real player ID. A projected visitor already
// bridged between networks must not be bridged a second time.
pub const TRANSIT_BIT: u32 = 1 << 30;
pub const TRANSIT_BASE: u32 = 900_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Pose {
    pub pos: [i32; 4],
    pub rot: [i32; 4],
}
impl Pose {
    pub fn valid(&self) -> bool {
        [self.pos, self.rot].iter().all(|a| {
            (0..=9).contains(&a[3])
                && a[..3]
                    .iter()
                    .all(|x| i64::from(*x).abs() <= 100_000 * 10i64.pow(a[3] as u32))
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Avatar {
    pub id: u32,
    pub name: String,
    pub channel: u32, // room key
    pub hero: u32,
    pub pose: Pose,
    pub issued: [u32; 3],
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Text {
    pub id: u32,
    pub name: String,
    pub world: bool,
    pub channel: u32, // raw world channel or nearby room key
    pub body: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Item {
    Enter(Avatar),
    Leave(u32),
    Move {
        id: u32,
        channel: u32,
        hero: u32,
        pose: Pose,
    },
    Say(Text),
}
#[derive(Debug, Serialize, Deserialize)]
pub enum Down {
    Start(Start),
    /// Also acts as a parent lease. Worker terminates when the parent disappears.
    Frame {
        occupied: Vec<u32>,
        items: Vec<Item>,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fault {
    NegotiationTimeout,
    HeartbeatTimeout,
    Timeout,
    Transport,
    AliasRotation,
    // Stable, payload-free diagnostics for the operator console. Never include
    // addresses, challenge values, raw packets, or player content here.
    NegotiationConflict,
    NegotiationFormat,
    NegotiationType,
    VersionRejected,
    VersionMismatch,
    PacketFormat,
    KcpSegment,
    KcpSequence,
    Compression,
    EnvelopeFormat,
    MessageId,
    OutboundFrame,
    WorkerFrame,
    Topology,
    Identity,
    Capacity,
    Worker,
    Suppressed,
}
/// Closed set of socket diagnostics. Never pass the system error text or
/// datagram bytes across the process boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UdpOp {
    Open,
    Send,
    Receive,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UdpCause {
    Busy,
    Reset,
    Unreachable,
    Oversize,
    Other,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatagramIssue {
    pub op: UdpOp,
    pub cause: UdpCause,
    pub os_code: Option<i32>,
    pub kept: bool,
}
#[derive(Debug, Serialize, Deserialize)]
pub enum Up {
    DatagramIssue(DatagramIssue),
    Ready(String),
    Nodes(Vec<Node>),
    /// Untrusted, unassociated public addresses. Never used for dialing.
    Suggestions(Vec<Address>),
    Refresh,
    Frame {
        items: Vec<Item>,
        filtered: u32,
        // Index 0 = declared neighbour, 1 = other origin. No remote IDs.
        #[serde(default)]
        id_drops: [u32; 2],
    },
    End(Fault),
}
pub fn encode<T: Serialize>(msg: &T) -> io::Result<Vec<u8>> {
    let mut data = vec![0; 4];
    serde_json::to_writer(&mut data, msg)?;
    let n = data.len() - 4;
    if n > MAX_IPC {
        return Err(io::ErrorKind::InvalidData.into());
    }
    data[..4].copy_from_slice(&(n as u32).to_be_bytes());
    Ok(data)
}
pub fn read<T: DeserializeOwned>(r: &mut impl Read) -> io::Result<T> {
    let mut length = [0; 4];
    r.read_exact(&mut length)?;
    let n = u32::from_be_bytes(length) as usize;
    if n == 0 || n > MAX_IPC {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut buf = vec![0; n];
    r.read_exact(&mut buf)?;
    Ok(serde_json::from_slice(&buf)?)
}
pub(crate) fn write(msg: &Up) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(&encode(msg)?)?;
    stdout.flush()
}
