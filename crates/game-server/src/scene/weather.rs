use super::*;
use sha2::{Digest, Sha512};
use std::cell::Cell;

// OF 1.1.12 uses Python Random("weather:" + day).randrange(23).
// The string seed is a big integer built from UTF-8 and SHA-512. MT19937 then
// consumes its least significant word first. This reproduces the same daily forecast.
fn rain_start(day: i64) -> u32 {
    let mut seed = format!("weather:{day}").into_bytes();
    seed.extend_from_slice(&Sha512::digest(&seed));
    let key: Vec<u32> = seed
        .rchunks(4)
        .map(|p| p.iter().fold(0u32, |v, &b| (v << 8) | u32::from(b)))
        .collect();
    let mut mt = [0u32; 624];
    mt[0] = 19650218;
    for i in 1..624 {
        mt[i] = 1812433253u32
            .wrapping_mul(mt[i - 1] ^ (mt[i - 1] >> 30))
            .wrapping_add(i as u32);
    }
    let mut i = 1;
    let mut j = 0;
    for _ in 0..624 {
        mt[i] = (mt[i] ^ (mt[i - 1] ^ (mt[i - 1] >> 30)).wrapping_mul(1664525))
            .wrapping_add(key[j])
            .wrapping_add(j as u32);
        i += 1;
        if i == 624 {
            mt[0] = mt[623];
            i = 1
        }
        j = (j + 1) % key.len();
    }
    for _ in 1..624 {
        mt[i] = (mt[i] ^ (mt[i - 1] ^ (mt[i - 1] >> 30)).wrapping_mul(1566083941))
            .wrapping_sub(i as u32);
        i += 1;
        if i == 624 {
            mt[0] = mt[623];
            i = 1
        }
    }
    mt[0] = 0x80000000;
    loop {
        for i in 0..624 {
            let y = (mt[i] & 0x80000000) | (mt[(i + 1) % 624] & 0x7fffffff);
            mt[i] = mt[(i + 397) % 624] ^ (y >> 1) ^ if y & 1 == 1 { 0x9908b0df } else { 0 };
        }
        for mut y in mt {
            y ^= y >> 11;
            y ^= (y << 7) & 0x9d2c5680;
            y ^= (y << 15) & 0xefc60000;
            y ^= y >> 18;
            let value = y >> 27;
            if value < 23 {
                return value;
            }
        }
    }
}

pub(super) fn at(hour: i64) -> i32 {
    thread_local! {static LAST:Cell<(i64,u32)>=const{Cell::new((-1,0))};}
    let day = hour / 24;
    let start = LAST.with(|last| {
        let (cached, start) = last.get();
        if day == cached {
            return start;
        }
        let start = rain_start(day);
        last.set((day, start));
        start
    });
    i32::from((start..start + 2).contains(&((hour % 24) as u32)))
}

pub(super) fn forecast(peer: &Peer, packet: &Packet) -> io::Result<()> {
    let req = pb::GenericSceneBReq::decode(packet.body.clone()).map_err(bad)?;
    let mut rsp = pb::GenericSceneBRsp {
        generic_msg_id: req.generic_msg_id,
        status: 3,
        ..Default::default()
    };
    if req.generic_msg_id == 4 {
        let first = game_time() / 3600;
        rsp.status = 1;
        rsp.params = (first..first + 12)
            .map(|h| pb::CommonParam {
                int_value: h % 24,
                string_value: at(h).to_string(),
                ..Default::default()
            })
            .collect();
    }
    peer.send(2308, packet.packet_id, wire(rsp))
}

#[cfg(test)]
mod tests {
    #[test]
    fn daily_forecast_matches_native_python() {
        for (day, start) in [
            (0, 4),
            (1, 17),
            (2, 5),
            (19, 10),
            (500, 19),
            (728123, 9),
            (1000000, 22),
        ] {
            assert_eq!(super::rain_start(day), start);
            for hour in 0..24 {
                assert_eq!(
                    super::at(day * 24 + hour),
                    i32::from((start..start + 2).contains(&(hour as u32)))
                )
            }
        }
    }
}
