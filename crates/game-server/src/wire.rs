//! Native PacketHead frames shared with the original OF client.
use crate::proto::PacketHead as Header;
use prost::bytes::Bytes;
use prost::Message;
use std::io;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub const MAX_BODY: usize = 2 * 1024 * 1024;
const MAX_HEADER: usize = 128;

#[derive(Clone, Debug)]
pub struct Packet {
    pub msg_id: u32,
    pub packet_id: u32,
    pub body: Bytes,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid native game frame")
}

fn take<'a>(src: &mut &'a [u8], n: usize) -> io::Result<&'a [u8]> {
    let (first, rest) = src.split_at_checked(n).ok_or_else(invalid)?;
    *src = rest;
    Ok(first)
}

fn little(src: &mut &[u8], n: usize) -> io::Result<usize> {
    let mut bytes = [0; 4];
    bytes[..n].copy_from_slice(take(src, n)?);
    Ok(u32::from_le_bytes(bytes) as usize)
}

// OF uses raw Snappy blocks, without a stream identifier or block checksum.
// Reject the expanded length before allocating. Copy tags can overlap within
// a block, including offset 1, so copying uses already produced output.
fn snappy(mut src: &[u8]) -> io::Result<Vec<u8>> {
    let size = prost::decode_length_delimiter(&mut src).map_err(|_| invalid())?;
    if size > MAX_BODY {
        return Err(invalid());
    }
    let mut out = Vec::with_capacity(size);
    while let Some((&tag, rest)) = src.split_first() {
        src = rest;
        let kind = tag & 3;
        let tag_len = usize::from(tag >> 2);
        if kind == 0 {
            let n = if tag_len < 60 {
                tag_len
            } else {
                little(&mut src, tag_len - 59)?
            };
            let n = n.checked_add(1).ok_or_else(invalid)?;
            if n > size - out.len() {
                return Err(invalid());
            }
            out.extend_from_slice(take(&mut src, n)?);
        } else {
            let (offset, n) = match kind {
                1 => (
                    little(&mut src, 1)? | (usize::from(tag & 224) << 3),
                    (tag_len & 7) + 4,
                ),
                2 => (little(&mut src, 2)?, tag_len + 1),
                _ => (little(&mut src, 4)?, tag_len + 1),
            };
            if offset == 0 || offset > out.len() || n > size - out.len() {
                return Err(invalid());
            }
            let first = out.len() - offset;
            let mut left = n;
            while left > 0 {
                let copied = left.min(out.len() - first);
                out.extend_from_within(first..first + copied);
                left -= copied;
            }
        }
    }
    if out.len() != size {
        return Err(invalid());
    }
    Ok(out)
}

pub(crate) async fn read<R: AsyncRead + Unpin>(
    reader: &mut R,
    budget: &Arc<Semaphore>,
) -> io::Result<(Packet, OwnedSemaphorePermit)> {
    let n = reader.read_u16().await? as usize;
    if !(1..=MAX_HEADER).contains(&n) {
        return Err(invalid());
    }
    let mut raw = [0u8; MAX_HEADER];
    reader.read_exact(&mut raw[..n]).await?;
    let head = Header::decode(&raw[..n]).map_err(|_| invalid())?;
    if head.msg_id == 0
        || head.flag > 1
        || head.total_pack_count > 1
        || head.body_len as usize > MAX_BODY
    {
        return Err(invalid());
    }
    let weight = head.body_len + if head.flag == 1 { MAX_BODY as u32 } else { 0 } + 64;
    let permit = Arc::clone(budget)
        .acquire_many_owned(weight)
        .await
        .map_err(|_| io::ErrorKind::BrokenPipe)?;
    let mut body = vec![0u8; head.body_len as usize];
    reader.read_exact(&mut body).await?;
    if head.flag == 1 {
        body = snappy(&body)?;
    }
    Ok((
        Packet {
            msg_id: head.msg_id,
            packet_id: head.packet_id,
            body: body.into(),
        },
        permit,
    ))
}

pub(crate) fn header(packet: &Packet, sequence: u32) -> Vec<u8> {
    let mut out=Vec::with_capacity(26);
    append_header(&mut out,packet,sequence);
    out
}

pub(crate) fn append_header(out:&mut Vec<u8>,packet:&Packet,sequence:u32) {
    let head = Header {
        msg_id: packet.msg_id,
        packet_id: packet.packet_id,
        body_len: packet.body.len() as u32,
        seq_id: sequence,
        ..Header::default()
    };
    let n = head.encoded_len();
    out.extend_from_slice(&(n as u16).to_be_bytes());
    head.encode(out).expect("header output is growable");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snappy_literal_overlapping_copies_and_declared_limits() {
        assert_eq!(snappy(&[9, 4, b'a', b'b', 0x0d, 2]).unwrap(), b"ababababa");
        assert_eq!(snappy(&[3, 0, b'x', 0x06, 1, 0]).unwrap(), b"xxx");
        assert_eq!(snappy(&[3, 0, b'x', 0x07, 1, 0, 0, 0]).unwrap(), b"xxx");
        for bad in [
            &[0x81, 0x80, 0x80, 1][..],
            &[3, 0, b'x', 6, 0, 0],
            &[3, 8, b'x'],
            &[4, 0, b'x'],
        ] {
            assert!(snappy(bad).is_err());
        }
    }
}
