use prost::encoding::{decode_key, skip_field, DecodeContext};
use prost::Message;
use std::io;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio::time::timeout;

use crate::transport::{connect, transfer};

const MAX_VERIFY: u32 = 2 * 1024 * 1024;
// Allocation admission is shared across in-flight login envelopes. Established
// connections release their share immediately after the first backend write.
static LOGIN_MEMORY: Semaphore = Semaphore::const_new(64 * 1024 * 1024);

#[derive(Clone, PartialEq, Message)]
struct PacketHead {
    #[prost(uint32, tag = "1")]
    packet_id: u32,
    #[prost(uint32, tag = "2")]
    msg_id: u32,
    #[prost(uint32, tag = "3")]
    flag: u32,
    #[prost(uint32, tag = "4")]
    body_len: u32,
    #[prost(uint32, tag = "5")]
    total_pack_count: u32,
}

#[derive(Clone, PartialEq, Message)]
struct Ticket {
    #[prost(string, tag = "3")]
    login_token: String,
}

async fn envelope<R: AsyncRead + Unpin>(
    client: &mut R,
) -> io::Result<(PacketHead, Vec<u8>, Ticket, SemaphorePermit<'static>)> {
    let size = client.read_u16().await? as usize;
    if !(1..=128).contains(&size) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut buffer = [0; 128];
    client.read_exact(&mut buffer[..size]).await?;
    let header = PacketHead::decode(&buffer[..size])?;
    if header.msg_id != 1001
        || header.flag != 0
        || header.total_pack_count > 1
        || !(1..=MAX_VERIFY).contains(&header.body_len)
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let memory = LOGIN_MEMORY
        .acquire_many(header.body_len * 4 + 512)
        .await
        .expect("permanent login semaphore");
    let mut body = vec![0; header.body_len as usize];
    client.read_exact(&mut body).await?;
    let ticket = Ticket::decode(body.as_slice())?;
    let token = ticket.login_token.as_bytes();
    if token.len() != 47
        || !token.starts_with(b"oft_")
        || !token[4..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok((header, body, ticket, memory))
}

/// The embedded realm consumes the ticket itself. Its buffered reader continues
/// at the next native frame, including any pipelined bytes from the TLS record.
pub async fn native_ticket<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<(u32, String)> {
    let (header, _, ticket, _) = timeout(Duration::from_secs(7), envelope(reader)).await??;
    Ok((header.packet_id, ticket.login_token))
}

async fn read_ticket<R: AsyncRead + Unpin>(
    client: &mut R,
) -> io::Result<(Vec<u8>, SemaphorePermit<'static>)> {
    let (header, body, ticket, memory) = envelope(client).await?;
    // Only the realm-issued ticket determines identity. Discard known alternate
    // SDK identities, device IDs and credentials (legacy tags 1..10). Preserve
    // language and future/mod extension fields, including their original bytes.
    let mut forwarded = Vec::with_capacity(body.len());
    ticket.encode(&mut forwarded).expect("Vec is growable");
    let mut remaining = body.as_slice();
    while !remaining.is_empty() {
        let field = remaining;
        let (tag, wire) = decode_key(&mut remaining)?;
        skip_field(wire, tag, &mut remaining, DecodeContext::default())?;
        if tag >= 11 {
            forwarded.extend_from_slice(&field[..field.len() - remaining.len()]);
        }
    }
    let head = PacketHead {
        packet_id: header.packet_id,
        msg_id: header.msg_id,
        body_len: forwarded.len() as u32,
        ..Default::default()
    };
    let mut frame = Vec::with_capacity(2 + head.encoded_len() + forwarded.len());
    frame.extend_from_slice(&(head.encoded_len() as u16).to_be_bytes());
    head.encode(&mut frame).expect("Vec is growable");
    frame.extend_from_slice(&forwarded);
    Ok((frame, memory))
}

pub async fn serve<R, W>(reader: &mut R, writer: &mut W, address: SocketAddr) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut backend = {
        let (frame, _memory) = timeout(Duration::from_secs(7), read_ticket(reader)).await??;
        let mut backend = connect(address).await?;
        timeout(Duration::from_secs(7), backend.write_all(&frame)).await??;
        backend
    };
    let (mut from_game, mut to_game) = backend.split();
    let idle = Duration::from_secs(150);
    tokio::select! {
        result = transfer(reader, &mut to_game, idle) => result,
        result = transfer(&mut from_game, writer, idle) => result,
    }
}
