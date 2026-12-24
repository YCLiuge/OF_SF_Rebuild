use super::calendar::{self, DATA};
use crate::{economy::calendar::parse, network::Peer, proto as pb};
use prost::Message;
use serde_json::{json, Value};
use std::{
    io,
    sync::atomic::{AtomicU64, Ordering},
};
// A single load must identify both the sampled second and its result. A show
// lasts at most 600s, so elapsed and duration each fit in ten bits.
static SHOW: AtomicU64 = AtomicU64::new(u64::MAX);
static REFRESH: std::sync::Mutex<()> = std::sync::Mutex::new(());
pub(super) fn changed() {
    let _guard = REFRESH.lock().unwrap();
    SHOW.store(u64::MAX, Ordering::Release);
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
fn schedule(config: &Value, t: i64) -> Option<(i64, i64)> {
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
fn sample(t: i64, window: Option<(i64, i64)>) -> u64 {
    let (start, end) = window.unwrap_or((t, t));
    ((t as u64) << 20) | (((t - start) as u64) << 10) | (end - start) as u64
}

fn info(sample: u64) -> Option<pb::FireworksInfo> {
    let duration = (sample & 1023) as u32;
    let elapsed = ((sample >> 10) & 1023) as i64;
    (duration != 0).then_some(pb::FireworksInfo {
        fireworks_id: 10000,
        fireworks_start_time: (sample >> 20) as i64 - elapsed - 28800,
        fireworks_duration_time: duration,
    })
}

fn current(t: i64) -> Option<pb::FireworksInfo> {
    let mut cached = SHOW.load(Ordering::Acquire);
    if cached >> 20 != t as u64 {
        let _guard = REFRESH.lock().unwrap();
        cached = SHOW.load(Ordering::Acquire);
        if cached >> 20 != t as u64 {
            cached = sample(t, schedule(&calendar::policy(), t));
            SHOW.store(cached, Ordering::Release);
        }
    }
    info(cached)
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
    if peer.fireworks_show.load(Ordering::Relaxed) == 0 && current(calendar::now()).is_none() {
        return Ok(());
    }
    scene.with_location(peer, |key, instance| {
        // A concurrent transfer may have sent a newer 1016 while we waited
        // for the cursor. Resolve both eligibility and time under that cursor.
        let now = calendar::now();
        let active = eligible(key, instance || peer.room_team() != 0)
            .then(|| current(now))
            .flatten();
        publish(peer, key.1, active, now)
    })
}

fn publish(peer: &Peer, channel: u32, info: Option<pb::FireworksInfo>, now: i64) -> io::Result<()> {
    let next = signature(channel, info);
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_daily_and_disabled_keep_their_own_windows() {
        let t = parse("2026-12-20 20:00:00").unwrap();
        let plaza = json!({"theme":1,"activities":[],
            "opens_at":"2026-12-20 19:00:00","closes_at":"2026-12-20 20:59:59"});
        let mut themed = plaza.clone();
        themed["theme"] = json!(4);
        let mut selected = plaza.clone();
        selected["activities"] = json!([4001]);
        // The stock calendar has no active cherry-blossom event or theme on this date.
        for (policy, plays) in [
            (json!({}), false),
            (json!({"mode":"permanent"}), true),
            (json!({"mode":"permanent","plaza":plaza}), false),
            (json!({"plaza":selected}), true),
            (json!({"plaza":themed}), true),
            (
                json!({"mode":"permanent","fireworks":{"mode":"disabled"}}),
                false,
            ),
            (
                json!({"mode":"permanent","fireworks":{"mode":"daily","start":"21:00","minutes":1}}),
                false,
            ),
            (
                json!({"fireworks":{"mode":"daily","start":"20:00","minutes":10}}),
                true,
            ),
        ] {
            let window = plays.then_some((t, t + 600));
            assert_eq!(schedule(&policy, t - 1), None);
            assert_eq!(schedule(&policy, t), window);
            assert_eq!(schedule(&policy, t + 599), window);
            assert_eq!(schedule(&policy, t + 600), None);
        }
        for date in ["2025-04-05 20:00:00", "2026-08-19 20:00:00"] {
            let start = parse(date).unwrap();
            assert_eq!(schedule(&json!({}), start), Some((start, start + 600)));
        }
    }

    #[test]
    fn explicit_event_dates_clip_to_the_last_inclusive_second() {
        let t = parse("2026-12-20 20:00:00").unwrap();
        let policy = json!({"events":[{"id":4001,"enabled":true,
            "opens_at":"2026-12-20 20:02:00","closes_at":"2026-12-20 20:06:59"}]});
        assert_eq!(schedule(&policy, t + 119), None);
        assert_eq!(schedule(&policy, t + 120), Some((t + 120, t + 420)));
        assert_eq!(schedule(&policy, t + 419), Some((t + 120, t + 420)));
        assert_eq!(schedule(&policy, t + 420), None);
    }

    #[test]
    fn clock_and_identity_are_stable_for_late_arrivals() {
        let t = parse("2026-12-20 20:00:00").unwrap();
        let first = info(sample(t, Some((t, t + 600)))).unwrap();
        assert_eq!(
            (
                first.fireworks_id,
                first.fireworks_start_time,
                first.fireworks_duration_time
            ),
            (10000, t - 28800, 600)
        );
        for elapsed in [0, 1, 287, 288, 599] {
            let packed = sample(t + elapsed, Some((t, t + 600)));
            assert_eq!(packed >> 20, (t + elapsed) as u64);
            assert_eq!(info(packed), Some(first));
            assert_eq!(
                scene_time(info(packed), t + elapsed, 0),
                ((72000 + elapsed * 50) % 86400) as u32
            );
        }
        assert_eq!(info(sample(t + 600, None)), None);
        assert_eq!(scene_time(None, t + 600, 123), 123);
        assert!(eligible((9999, 1), false));
        assert!(!eligible((9999, 1), true));
        assert!(!eligible((9999, 1000001), false));
        assert!(!eligible((100, 1), false));
    }

    #[test]
    fn snapshot_or_heartbeat_announces_a_show_once_per_connection() {
        let t = parse("2026-12-20 20:00:00").unwrap();
        let live = info(sample(t, Some((t, t + 600))));
        for generation in [1, 2] {
            let (peer, mut output) = Peer::for_test(
                crate::auth::Player {
                    uid: 1000001,
                    slot: "test".into(),
                    name: "test".into(),
                    registered_at: 1,
                    epoch: 1,
                    explorer: false,
                    timezone: 0,
                    scene: 9999,
                    channel: 1,
                },
                generation,
            );
            // An established connection crosses the start on a heartbeat.
            // A reconnect in the middle already got the show in its 1016.
            if generation == 2 {
                snapshot_sent(&peer, 1, live);
            }
            for elapsed in [2, 2, 17, 19, 119] {
                publish(&peer, 1, live, t + elapsed).unwrap();
            }
            if generation == 1 {
                let clock = output.try_recv().unwrap();
                assert_eq!(clock.msg_id, 1208);
                let event = pb::ServerSceneSyncDataNotice::decode(clock.body).unwrap();
                let row = &event.data[0].server_data[0];
                assert_eq!((row.action_type, row.tod_time), (20, 72100));
                let frame = output.try_recv().unwrap();
                assert_eq!(frame.msg_id, 2160);
                let start = pb::FireworksStartNotice::decode(frame.body).unwrap();
                assert_eq!((start.status, start.fireworks_info), (1, live));
            }
            assert!(output.try_recv().is_err());
            snapshot_sent(&peer, 2, live);
            publish(&peer, 2, live, t + 120).unwrap();
            assert!(output.try_recv().is_err());
            let edited = info(sample(t + 121, Some((t + 60, t + 600))));
            publish(&peer, 2, edited, t + 121).unwrap();
            publish(&peer, 2, edited, t + 122).unwrap();
            publish(&peer, 2, None, t + 123).unwrap();
            publish(&peer, 2, None, t + 124).unwrap();
            assert_eq!(output.try_recv().unwrap().msg_id, 1208);
            assert_eq!(output.try_recv().unwrap().msg_id, 2160);
            assert_eq!(output.try_recv().unwrap().msg_id, 1208);
            assert!(output.try_recv().is_err());
        }
    }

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
