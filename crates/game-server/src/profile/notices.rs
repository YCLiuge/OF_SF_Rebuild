use super::*;
use prost::bytes::Buf;
use std::sync::LazyLock;

type Notices = Vec<(u32, Bytes)>;
pub(super) enum Phase {
    BeforeScene,
    AfterChat(u32),
}
fn parse(mut data: Bytes, verify: bool) -> io::Result<Notices> {
    let mut out = Vec::new();
    while data.has_remaining() {
        if data.len() < 8 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let id = data.get_u32();
        let len = data.get_u32() as usize;
        if len > crate::wire::MAX_BODY
            || len > data.len()
            || !matches!(id, 1400 | 2584 | 2010 | 1720 | 1940 | 4538)
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let body = data.split_to(len);
        if verify {
            match id {
                1400 => {
                    let pack = pb::PackNotice::decode(body.clone()).map_err(io::Error::other)?;
                    if !pack.is_clear_temp_pack && pack.temp_pack_max_size == 0 {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                }
                2584 => {
                    pb::BlessTreeNotice::decode(body.clone()).map_err(io::Error::other)?;
                }
                2010 => {
                    pb::AchieveActionUnLockNotice::decode(body.clone())
                        .map_err(io::Error::other)?;
                }
                1720 => {
                    pb::AchieveNotice::decode(body.clone()).map_err(io::Error::other)?;
                }
                1940 => {
                    pb::ChatUnLockExpressionNotice::decode(body.clone())
                        .map_err(io::Error::other)?;
                }
                _ => {
                    pb::PetWarehouseLimitNotice::decode(body.clone()).map_err(io::Error::other)?;
                }
            }
        }
        out.push((id, body))
    }
    Ok(out)
}
pub fn validate_notices(data: &[u8]) -> io::Result<()> {
    parse(Bytes::copy_from_slice(data), true).map(drop)
}
pub(super) fn load(saved: Option<Vec<u8>>, native: bool) -> io::Result<Notices> {
    static START: LazyLock<Notices> = LazyLock::new(|| {
        parse(
            Bytes::from_static(include_bytes!("../../content/starter-login.bin")),
            true,
        )
        .expect("authored starter notifications")
    });
    match saved {
        Some(s) => parse(s.into(), false),
        None if native => Ok(START.clone()),
        None => Ok(Vec::new()),
    }
}
pub(super) fn publish(frames: &Notices, peer: &Peer, packet: u32, phase: Phase) -> io::Result<()> {
    for (id, body) in frames {
        if match phase {
            Phase::BeforeScene => *id == 2584,
            Phase::AfterChat(_) => matches!(id, 2010 | 1720 | 1940),
        } {
            peer.send(*id, if *id == 4538 { packet } else { 0 }, body.clone())?;
        }
    }
    if let Phase::AfterChat(warehouse_limit) = phase {
        send(
            peer,
            4538,
            packet,
            pb::PetWarehouseLimitNotice {
                status: 1,
                warehouse_limit,
            },
        )?;
    }
    Ok(())
}
