use super::calendar::{self, DATA};
use crate::{economy::calendar::parse, network::Peer, proto as pb};
use prost::Message;
use serde_json::{json, Value};
use std::{
    io,
    sync::atomic::{AtomicI64, Ordering},
};
static STAMP: AtomicI64 = AtomicI64::new(i64::MIN);
static REFRESH: std::sync::Mutex<()> = std::sync::Mutex::new(());
// A single atomic publishes both ends of the window. Only an active show needs an
// epoch time, which is within the client's uint32 calendar (through 2099).
static SHOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(super) fn changed() {
    let _guard = REFRESH.lock().unwrap();
    STAMP.store(i64::MIN, Ordering::Release);
}

// The calendar uses Beijing wall time. One row still has the stock client's
// maximum duration. Adjacent shows each receive their own start notice.
fn interval(row: &Value) -> Option<(i64, i64)> {
    let time = row["start"].as_str()?.as_bytes();
    if time.len() != 5 || time[2] != b':' {
        return None;
    }
    let pair = |s: &[u8]| -> Option<i64> {
        s.iter()
            .all(u8::is_ascii_digit)
            .then(|| i64::from(s[0] - b'0') * 10 + i64::from(s[1] - b'0'))
    };
    let (hour, minute) = (pair(&time[..2])?, pair(&time[3..])?);
    let length = row["minutes"].as_i64()?;
    (hour < 24 && minute < 60 && (1..=10).contains(&length)).then_some((hour * 60 + minute, length))
}

pub(super) fn normalize(data: &Value) -> Result<Value, super::Fault> {
    use super::{actions::only, Fault};
    if data == &json!({}) || data == &json!({"mode":"disabled"}) {
        return Ok(data.clone());
    }
    if data["mode"] != "daily" {
        return Err(Fault::bad());
    }
    let Some(windows) = data.get("windows") else {
        only(data, &["mode", "start", "minutes"])?;
        interval(data).ok_or(Fault::bad())?;
        return Ok(data.clone());
    };
    only(data, &["mode", "windows"])?;
    let rows = windows
        .as_array()
        .filter(|r| !r.is_empty() && r.len() <= 1440)
        .ok_or(Fault::bad())?;
    let mut sorted = Vec::with_capacity(rows.len());
    for row in rows {
        only(row, &["start", "minutes"])?;
        let (start, length) = interval(row).ok_or(Fault::bad())?;
        sorted.push((start, length, row));
    }
    sorted.sort_unstable_by_key(|row| row.0);
    for (i, &(start, length, _)) in sorted.iter().enumerate() {
        let next = sorted.get(i + 1).map_or(sorted[0].0 + 1440, |row| row.0);
        if start + length > next {
            return Err(Fault(400, "fireworks_overlap"));
        }
    }
    Ok(json!({"mode":"daily","windows":sorted.into_iter().map(|row| row.2).collect::<Vec<_>>()}))
}

fn daily_window(custom: &Value, t: i64) -> Option<(i64, i64)> {
    let today = t.div_euclid(86400) * 86400;
    let rows = custom["windows"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(custom));
    rows.iter().find_map(|row| {
        let (minute, length) = interval(row)?;
        let mut start = today + minute * 60;
        if start > t {
            start -= 86400;
        }
        let end = start + length * 60;
        (t < end).then_some((start, end))
    })
}
fn schedule(t: i64) -> Option<(i64, i64)> {
    let config = calendar::policy();
    let custom = &config["fireworks"];
    if custom["mode"] == "disabled" {
        return None;
    }
    let day = t.div_euclid(86400) * 86400;
    if custom["mode"] == "daily" {
        return daily_window(custom, t);
    }
    let start = day + DATA["fireworks_hours"][0].as_i64()? * 3600;
    if !(start..start + 600).contains(&t) {
        return None;
    }
    let dates = |v: &Value| {
        let s = parse(v["opens_at"].as_str()?)?;
        let e = parse(v["closes_at"].as_str()?)?;
        (s <= t && t <= e).then_some((s, e))
    };
    let mut window = None;
    let plaza = &config["plaza"];
    let live_plaza = dates(plaza);
    let stock = calendar::entries(&super::configuration::STATS["events.catalog"]["events"]);
    for id in calendar::entries(&DATA["sakura"]) {
        let Some(model) = stock.iter().find(|v| v["id"] == *id) else {
            continue;
        };
        let custom = calendar::entries(&config["events"])
            .iter()
            .find(|v| v["id"] == *id);
        let interval = if let Some(r) = custom {
            if r["enabled"] != true {
                None
            } else {
                let mut row = model.clone();
                for k in ["opens_at", "closes_at"] {
                    if !r[k].is_null() {
                        row[k] = r[k].clone();
                    }
                }
                dates(&row)
            }
        } else if live_plaza.is_some() {
            live_plaza.filter(|_| calendar::entries(&plaza["activities"]).contains(id))
        } else if config["mode"] == "permanent" {
            Some((start, start + 600))
        } else {
            calendar::series(&DATA["activity_series"]["sakura"], t)
                .into_iter()
                .find(|(key, s, e)| Some(u64::from(*key)) == id.as_u64() && *s <= t && t <= *e)
                .map(|(_, s, e)| (s, e))
                .or_else(|| dates(model))
        };
        if interval.is_some() {
            window = interval;
            break;
        }
    }
    let (s, e) = window.or_else(|| {
        if let Some(w) = live_plaza {
            return calendar::entries(&DATA["sakura_themes"])
                .contains(&plaza["theme"])
                .then_some(w);
        }
        calendar::series(&DATA["themes"], t)
            .into_iter()
            .find(|(id, s, e)| {
                calendar::entries(&DATA["sakura_themes"])
                    .iter()
                    .any(|v| v.as_u64() == Some(u64::from(*id)))
                    && *s <= t
                    && t <= *e
            })
            .map(|(_, s, e)| (s, e))
    })?;
    let first = start.max(s);
    let last = (start + 600).min(e + 1);
    (first < last).then_some((first, last))
}
fn current(t: i64) -> Option<pb::FireworksInfo> {
    if STAMP.load(Ordering::Acquire) != t {
        let _guard = REFRESH.lock().unwrap();
        if STAMP.load(Ordering::Acquire) != t {
            let (start, end) = schedule(t).unwrap_or((0, 0));
            SHOW.store(
                ((start as u64) << 32) | ((end - start) as u64),
                Ordering::Release,
            );
            STAMP.store(t, Ordering::Release);
        }
    }
    let window = SHOW.load(Ordering::Acquire);
    let start = (window >> 32) as i64;
    let end = start + i64::from(window as u32);
    (start <= t && t < end).then_some(pb::FireworksInfo {
        fireworks_id: 10000,
        fireworks_start_time: start - 28800,
        fireworks_duration_time: (end - start) as u32,
    })
}
// Fishing also reads scene time. A read must never acknowledge a notification.
pub(crate) fn snapshot(
    peer: &Peer,
    key: (u32, u32),
    instance: bool,
    time: u32,
) -> (Option<pb::FireworksInfo>, u32) {
    let instance = instance || peer.room_team() != 0;
    let now = calendar::now();
    let info = eligible(key, instance).then(|| current(now)).flatten();
    (info, scene_time(info, now, time))
}

fn eligible(key: (u32, u32), instance: bool) -> bool {
    !instance && key.0 == 9999 && crate::scene::public_channel(key.1)
}

fn signature(channel: u32, info: Option<pb::FireworksInfo>) -> u64 {
    info.map_or(0, |i| {
        // Keep both start and duration: a live edit can move the start but keep
        // the same end. The low 22 seconds bits suffice between heartbeat ticks.
        (u64::from(channel) << 32)
            | (((i.fireworks_start_time as u64) & 0x3fffff) << 10)
            | u64::from(i.fireworks_duration_time)
    })
}

pub(crate) fn snapshot_sent(peer: &Peer, channel: u32, info: Option<pb::FireworksInfo>) {
    peer.fireworks_show
        .store(signature(channel, info), Ordering::Relaxed);
}

fn scene_time(info: Option<pb::FireworksInfo>, now: i64, time: u32) -> u32 {
    info.map_or(time, |i| {
        ((DATA["fireworks_hours"][1].as_i64().unwrap_or(20) * 3600
            + (now - 28800 - i.fireworks_start_time) * 50)
            .rem_euclid(86400)) as u32
    })
}

pub(crate) fn tick(peer: &Peer, scene: &crate::scene::Scene) -> io::Result<()> {
    let now = calendar::now();
    let active = current(now);
    if active.is_none() && peer.fireworks_show.load(Ordering::Relaxed) == 0 {
        return Ok(());
    }
    scene.with_location(peer, |key, instance| {
        let info = active.filter(|_| eligible(key, instance || peer.room_team() != 0));
        let next = signature(key.1, info);
        if next == peer.fireworks_show.load(Ordering::Relaxed) {
            return Ok(());
        }
        let tod = scene_time(info, now, crate::scene::tod());
        let event = pb::ServerSceneSyncDataNotice {
            status: 1,
            data: vec![pb::ServerSceneSyncData {
                player_id: 0,
                server_data: vec![pb::SceneServerData {
                    action_type: 20,
                    tod_time: tod,
                    ..Default::default()
                }],
            }],
        };
        peer.send(1208, 0, event.encode_to_vec().into())?;
        crate::telemetry::room_fanout(peer.player.uid, 1208, 1);
        if let Some(i) = info {
            peer.send(
                2160,
                0,
                pb::FireworksStartNotice {
                    status: 1,
                    fireworks_info: Some(i),
                }
                .encode_to_vec()
                .into(),
            )?;
            crate::telemetry::room_fanout(peer.player.uid, 2160, 1);
        }
        peer.fireworks_show.store(next, Ordering::Relaxed);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::{daily_window, normalize};
    use serde_json::json;

    #[test]
    fn midnight_tail_and_adjacent_slots_use_half_open_intervals() {
        let midnight = 86400;
        let plan = normalize(&json!({"mode":"daily","windows":[
            {"start":"23:57","minutes":8},{"start":"00:05","minutes":1}
        ]}))
        .unwrap();
        assert_eq!(plan["windows"][0]["start"], "00:05");
        for time in [midnight - 1, midnight, midnight + 1, midnight + 299] {
            assert_eq!(
                daily_window(&plan, time),
                Some((midnight - 180, midnight + 300))
            );
        }
        assert_eq!(
            daily_window(&plan, midnight + 300),
            Some((midnight + 300, midnight + 360))
        );
        assert_eq!(daily_window(&plan, midnight + 360), None);
        let legacy = json!({"mode":"daily","start":"23:57","minutes":8});
        assert_eq!(normalize(&legacy).unwrap(), legacy);
        assert_eq!(
            daily_window(&legacy, midnight),
            daily_window(&plan, midnight)
        );
    }

    #[test]
    fn rejects_overlaps_on_either_side_of_midnight() {
        for time in ["23:57", "23:59", "00:04"] {
            let plan = json!({"mode":"daily","windows":[{"start":"23:57","minutes":8},{"start":time,"minutes":1}]});
            assert_eq!(normalize(&plan).unwrap_err().1, "fireworks_overlap");
        }
        assert!(normalize(&json!({"mode":"daily","windows":[]})).is_err());
        assert!(normalize(&json!({"mode":"daily","start":"9:6","minutes":2})).is_err());
    }
}
