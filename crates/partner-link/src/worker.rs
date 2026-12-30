//! Process boundary: a connected ephemeral UDP socket and two bounded pipes.
//! Network discovery only reads topology data. Never dial an advertised IP.
use crate::{
    ipc::{self, Down, Fault, Item, Start, Up, MAX_BATCH},
    kcp::Session,
    policy::{split_room, valid_ignored, MAX_PAIRS, MAX_WORLD_CHANNEL},
    protocol::{pack, Bridge},
    wire::Packet,
};
use prost::Message;
use std::{
    collections::HashSet,
    io,
    net::UdpSocket,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Fault>;
const LEASE_MS: u64 = 6000;
const LINK_TIMEOUT: u64 = 9000;
const SYNC_MS: u64 = 3000;
const FLUSH_MS: u64 = 40;
const SUBSCRIPTION_MS: u64 = 200;

fn link_timeout(now: u64, accepted: bool, last_beat: Option<u64>) -> Option<Fault> {
    if now.saturating_sub(last_beat.unwrap_or(0)) <= LINK_TIMEOUT {
        return None;
    }
    Some(if last_beat.is_some() {
        Fault::Timeout
    } else if accepted {
        Fault::HeartbeatTimeout
    } else {
        Fault::NegotiationTimeout
    })
}

#[derive(Default)]
struct Heartbeats {
    sent: Vec<u32>,
    periodic: u64,
    earliest: u64,
}
impl Heartbeats {
    // Called once after draining a batch of parent frames. A send advertises
    // only the last occupancy, with at most five state changes per second.
    fn due(&mut self, now: u64, mesh: bool, occupied: &[u32]) -> bool {
        if now < self.periodic && (!mesh || now < self.earliest || self.sent == occupied) {
            return false;
        }
        self.sent.clear();
        self.sent.extend_from_slice(occupied);
        self.periodic = now + SYNC_MS;
        self.earliest = now + SUBSCRIPTION_MS;
        true
    }
}

pub fn run() {
    let (tx, rx) = mpsc::sync_channel(8);
    std::thread::spawn(move || {
        let mut r = io::stdin().lock();
        while let Ok(d) = ipc::read::<Down>(&mut r) {
            if tx.send(d).is_err() {
                break;
            }
        }
    });
    if let Err(e) = serve(&rx, ipc::write) {
        let _ = ipc::write(&Up::End(e));
    }
}
fn send(socket: &UdpSocket, p: &[u8]) -> Result<()> {
    socket.send(p).map_err(|_| Fault::Transport)?;
    Ok(())
}
fn send_kcp(socket: &UdpSocket, conv: u32, kcp_data: Vec<u8>) -> Result<()> {
    let mut p = vec![2];
    Packet { conv, kcp_data }.encode(&mut p).unwrap();
    send(socket, &p)
}
fn serve(rx: &Receiver<Down>, mut up: impl FnMut(&Up) -> io::Result<()>) -> Result<()> {
    let Ok(Down::Start(start)) = rx.recv_timeout(Duration::from_secs(4)) else {
        return Err(Fault::Worker);
    };
    validate(&start)?;
    let socket = UdpSocket::bind("0.0.0.0:0").map_err(|_| Fault::Transport)?;
    socket
        .connect(start.target.socket())
        .map_err(|_| Fault::Transport)?;
    let timeout = Some(Duration::from_millis(10));
    socket
        .set_read_timeout(timeout)
        .map_err(|_| Fault::Transport)?;
    socket
        .set_write_timeout(timeout)
        .map_err(|_| Fault::Transport)?;
    let mut bridge = Bridge::new(start);
    let mut session = Session::new(bridge.conv);
    let mut buf = [0; 1600];
    let epoch = Instant::now();
    let (mut lease, mut retry, mut flush, mut window) = (0, 0, 0, 0);
    let mut heartbeats = Heartbeats::default();
    let (mut packets, mut messages, mut volume) = (0, 0, 0);
    let mut occupied = vec![];
    let mut items: Vec<Item> = vec![];
    let mut previous_nodes = None;
    loop {
        let now = epoch.elapsed().as_millis() as u64;
        if now > lease + LEASE_MS {
            return Err(Fault::Worker);
        }
        if let Some(fault) = link_timeout(now, bridge.accepted, bridge.last_beat) {
            return Err(fault);
        }
        if now >= window {
            window = now + 1000;
            packets = 0;
            messages = 0;
            volume = 0;
        }
        for _ in 0..8 {
            match rx.try_recv() {
                Ok(Down::Frame {
                    occupied: new,
                    items: tx,
                }) => {
                    if new.len() > MAX_PAIRS || tx.len() > MAX_BATCH {
                        return Err(Fault::Capacity);
                    }
                    lease = now;
                    occupied = new;
                    if bridge.start.mesh {
                        occupied.retain(|ch| bridge.start.rooms.contains(ch));
                        occupied.sort_unstable();
                        occupied.dedup();
                    }
                    if !tx.is_empty() {
                        for msg in bridge.transmit(tx)? {
                            session.queue(&pack(&msg)?)?;
                        }
                    }
                }
                Ok(_) => return Err(Fault::Worker),
                Err(TryRecvError::Disconnected) => return Ok(()),
                Err(TryRecvError::Empty) => break,
            }
        }
        if !bridge.accepted {
            if now >= retry {
                send(&socket, &bridge.propose())?;
                retry = now + 2000;
            }
        } else {
            if heartbeats.due(now, bridge.start.mesh, &occupied) {
                session.queue(&pack(&bridge.heartbeat(&occupied))?)?;
            }
            for k in session.poll(now)? {
                send_kcp(&socket, bridge.conv, k)?
            }
        }
        let (nodes, resync) = bridge.maintain(now, &mut items);
        if let Some(nodes) = nodes {
            if previous_nodes.as_ref() != Some(&nodes) {
                up(&Up::Nodes(nodes.clone())).map_err(|_| Fault::Worker)?;
                previous_nodes = Some(nodes);
            }
        }
        if resync {
            session.queue(&pack(&bridge.refresh())?)?;
        }
        if now >= flush || items.len() >= MAX_BATCH / 2 {
            while items.len() > MAX_BATCH {
                let part = items.drain(..MAX_BATCH).collect();
                up(&Up::Frame {
                    items: part,
                    filtered: 0,
                })
                .map_err(|_| Fault::Worker)?;
            }
            if !items.is_empty() || bridge.filtered > 0 {
                let frame = Up::Frame {
                    items: std::mem::take(&mut items),
                    filtered: std::mem::take(&mut bridge.filtered),
                };
                up(&frame).map_err(|_| Fault::Worker)?;
            }
            flush = now + FLUSH_MS;
        }
        let n = match socket.recv(&mut buf) {
            Ok(n) => n,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue
            }
            _ => return Err(Fault::Transport),
        };
        packets += 1;
        if packets > 1600 || !(2..=1550).contains(&n) {
            return Err(Fault::Capacity);
        }
        match buf[0] {
            1 => {
                if let Some(answer) = bridge.negotiate(&buf[1..n])? {
                    send(&socket, &answer)?;
                    retry = now + 1500;
                }
            }
            2 if bridge.accepted => {
                let Packet { conv, kcp_data } =
                    Packet::decode(&buf[1..n]).map_err(|_| Fault::PacketFormat)?;
                if conv != bridge.conv {
                    continue;
                }
                let (mut replies, mut frames) = (vec![], vec![]);
                session.input(&kcp_data, &mut replies, &mut frames)?;
                for k in replies {
                    send_kcp(&socket, conv, k)?
                }
                for raw in frames {
                    messages += 1;
                    volume = usize::saturating_add(
                        volume,
                        snap::raw::decompress_len(&raw).map_err(|_| Fault::Compression)?,
                    );
                    if messages > 1200 || volume > 4 * 1024 * 1024 {
                        return Err(Fault::Capacity);
                    }
                    let mut events = vec![];
                    bridge.receive(&raw, now, &mut events, &mut items)?;
                    for event in events {
                        if matches!(event, Up::Ready(_)) {
                            session.queue(&pack(&bridge.refresh())?)?
                        }
                        up(&event).map_err(|_| Fault::Worker)?;
                    }
                }
            }
            _ => {}
        }
    }
}
fn validate(start: &Start) -> Result<()> {
    let mut rooms = HashSet::new();
    let mut channels = HashSet::new();
    if start.rooms.len() > MAX_PAIRS
        || start.channels.len() > MAX_PAIRS
        || start
            .rooms
            .iter()
            .any(|&key| split_room(key).is_none() || !rooms.insert(key))
        || start
            .channels
            .iter()
            .any(|&ch| !(1..=MAX_WORLD_CHANNEL).contains(&ch) || !channels.insert(ch))
        || start.expected_prefix.len() > 64
        || !valid_ignored(&start.ignored)
        || (!start.site.is_empty()
            && (start.site.len() != 16 || !start.site.bytes().all(|b| b.is_ascii_hexdigit())))
        || start.target.port < 1024
        || start.target.ip.is_unspecified()
        || start.target.ip.is_multicast()
        || start.target.ip.is_broadcast()
    {
        return Err(Fault::Worker);
    }
    Ok(())
}

#[test]
fn mesh_coalesces_subscription_changes_without_delaying_periodic_heartbeats() {
    let mut clock = Heartbeats::default();
    assert!(clock.due(0, true, &[]));
    assert!(!clock.due(20, true, &[1]));
    assert!(!clock.due(50, true, &[1, 2]));
    assert!(clock.due(SUBSCRIPTION_MS, true, &[2]));
    assert!(!clock.due(400, true, &[2]));
    assert!(clock.due(401, true, &[]));
    assert!(!clock.due(400 + SYNC_MS, true, &[]));
    assert!(clock.due(401 + SYNC_MS, true, &[]));
    let mut direct = Heartbeats::default();
    assert!(direct.due(0, false, &[]));
    assert!(!direct.due(500, false, &[1]));
    assert!(direct.due(SYNC_MS, false, &[1]));
}

#[test]
fn startup_validates_the_two_ipc_number_spaces_before_opening_a_socket() {
    use crate::policy::{room_key, Address};
    let stage = room_key(1000, 1).unwrap();
    let valid = Start {
        target: Address {
            ip: "192.0.2.4".parse().unwrap(),
            port: 11000,
        },
        expected_prefix: String::new(),
        rooms: vec![1, stage],
        channels: vec![1, 9999],
        mesh: false,
        ignored: vec![],
        site: String::new(),
    };
    assert_eq!(validate(&valid), Ok(()));
    for key in [0, 1, stage, 100_000, (1004 << 20) | 1] {
        let mut bad = valid.clone();
        bad.rooms.push(key);
        assert_eq!(validate(&bad), Err(Fault::Worker));
    }
    for channel in [0, 1, 10_000, stage] {
        let mut bad = valid.clone();
        bad.channels.push(channel);
        assert_eq!(validate(&bad), Err(Fault::Worker));
    }
}

#[test]
fn timeout_reason_tracks_the_last_completed_handshake_step() {
    let deadline = LINK_TIMEOUT;
    for (accepted, last_beat, fault, name) in [
        (
            false,
            None,
            Fault::NegotiationTimeout,
            "negotiation_timeout",
        ),
        (true, None, Fault::HeartbeatTimeout, "heartbeat_timeout"),
        (true, Some(101), Fault::Timeout, "timeout"),
    ] {
        let at = deadline + last_beat.unwrap_or(0);
        assert_eq!(link_timeout(at, accepted, last_beat), None);
        assert_eq!(link_timeout(at + 1, accepted, last_beat), Some(fault));
        assert_eq!(serde_json::to_value(fault).unwrap(), name);
        let bytes = ipc::encode(&Up::End(fault)).unwrap();
        assert!(matches!(ipc::read(&mut bytes.as_slice()).unwrap(), Up::End(f) if f == fault));
    }
}
