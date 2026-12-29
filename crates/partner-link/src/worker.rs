//! Process boundary: a connected ephemeral UDP socket and two bounded pipes.
//! No database handle, account credentials, HTTP, listen port or peer discovery.
use crate::{
    ipc::{self, Down, Fault, Item, Start, Up, MAX_BATCH},
    kcp::Session,
    policy::MAX_PAIRS,
    protocol::{pack, Bridge},
    wire::Packet,
};
use prost::Message;
use std::{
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
    let (mut lease, mut retry, mut ping, mut flush, mut window) = (0, 0, 0, 0, 0);
    let (mut packets, mut messages, mut volume) = (0, 0, 0);
    let mut occupied = vec![];
    let mut items: Vec<Item> = vec![];
    loop {
        let now = epoch.elapsed().as_millis() as u64;
        if now > lease + LEASE_MS {
            return Err(Fault::Worker);
        }
        if now > bridge.last_beat.unwrap_or(0) + LINK_TIMEOUT {
            return Err(Fault::Timeout);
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
            if now >= ping {
                session.queue(&pack(&bridge.heartbeat(&occupied))?)?;
                ping = now + SYNC_MS;
            }
            for k in session.poll(now)? {
                send_kcp(&socket, bridge.conv, k)?
            }
        }
        if now >= flush || items.len() >= MAX_BATCH / 2 {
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
                    Packet::decode(&buf[1..n]).map_err(|_| Fault::Protocol)?;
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
                        snap::raw::decompress_len(&raw).map_err(|_| Fault::Protocol)?,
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
    if start.rooms.len() > MAX_PAIRS
        || start.channels.len() > MAX_PAIRS
        || start.expected_prefix.len() > 64
        || start.target.port < 1024
        || start.target.ip.is_unspecified()
        || start.target.ip.is_multicast()
        || start.target.ip.is_broadcast()
    {
        return Err(Fault::Worker);
    }
    Ok(())
}
