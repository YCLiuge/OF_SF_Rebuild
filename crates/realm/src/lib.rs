//! Authenticated public-room hot path embedded in the existing authority process.
//! The authority owns membership and the sole sequence counter for each player.
//! This library has no socket listener and no path that accepts a client-supplied UID.
use std::collections::HashSet;
use std::sync::{Condvar, Mutex};

const MAX_BODY: usize = 2 * 1024 * 1024;

#[derive(Default)]
struct State {
    active_rooms: HashSet<u64>,
    waiting_writers: usize,
    waiting_rooms: usize,
    writer: bool,
}

/// The mutex protects admission only. Independent rooms execute concurrently.
/// Giving a waiting writer priority lets transfers and snapshots make progress.
#[derive(Default)]
pub struct SceneGate {
    state: Mutex<State>,
    rooms_changed: Condvar,
    writers_changed: Condvar,
}

impl SceneGate {
    fn try_room(&self, room: u64) -> bool {
        let Ok(mut state) = self.state.try_lock() else {
            return false;
        };
        !state.writer && state.waiting_writers == 0 && state.active_rooms.insert(room)
    }

    fn enter_room(&self, room: u64) {
        let mut state = self.state.lock().unwrap();
        state.waiting_rooms += 1;
        let mut state = self
            .rooms_changed
            .wait_while(state, |s| {
                s.writer || s.waiting_writers != 0 || s.active_rooms.contains(&room)
            })
            .unwrap();
        state.waiting_rooms -= 1;
        state.active_rooms.insert(room);
    }

    fn exit_room(&self, room: u64) {
        let mut state = self.state.lock().unwrap();
        state.active_rooms.remove(&room);
        if state.waiting_writers > 0 {
            if state.active_rooms.is_empty() {
                self.writers_changed.notify_one();
            }
        } else if state.waiting_rooms > 0 {
            self.rooms_changed.notify_all();
        }
    }

    fn enter_writer(&self, blocking: bool) -> bool {
        let mut state = self.state.lock().unwrap();
        if !blocking && (state.writer || !state.active_rooms.is_empty()) {
            return false;
        }
        state.waiting_writers += 1;
        let mut state = self
            .writers_changed
            .wait_while(state, |s| s.writer || !s.active_rooms.is_empty())
            .unwrap();
        state.waiting_writers -= 1;
        state.writer = true;
        true
    }

    fn exit_writer(&self) {
        let mut state = self.state.lock().unwrap();
        state.writer = false;
        if state.waiting_writers > 0 {
            self.writers_changed.notify_one();
        } else if state.waiting_rooms > 0 {
            self.rooms_changed.notify_all();
        }
    }
}

#[no_mangle]
pub extern "C" fn of_realm_abi() -> u32 {
    1
}

#[no_mangle]
pub extern "C" fn of_scene_new() -> *mut SceneGate {
    Box::into_raw(Box::default())
}

/// # Safety
/// Pass a live handle from of_scene_new exactly once after its users have stopped.
#[no_mangle]
pub unsafe extern "C" fn of_scene_free(gate: *mut SceneGate) {
    if !gate.is_null() {
        drop(Box::from_raw(gate));
    }
}

/// # Safety
/// Pass a live handle. The adapter takes care of recursive writer ownership.
#[no_mangle]
pub unsafe extern "C" fn of_scene_write(gate: *const SceneGate, blocking: bool) -> bool {
    (*gate).enter_writer(blocking)
}

/// # Safety
/// Release a matching writer admission on the same live handle.
#[no_mangle]
pub unsafe extern "C" fn of_scene_end_write(gate: *const SceneGate) {
    (*gate).exit_writer();
}

/// # Safety
/// Pass a live handle. Acquire at most one room per calling thread.
#[no_mangle]
pub unsafe extern "C" fn of_scene_enter(gate: *const SceneGate, room: u64) {
    (*gate).enter_room(room);
}

/// # Safety
/// Pass a live handle. Does not block or retain the mutex on return.
#[no_mangle]
pub unsafe extern "C" fn of_scene_try_enter(gate: *const SceneGate, room: u64) -> bool {
    (*gate).try_room(room)
}

/// # Safety
/// Release the matching admission for this live handle and room.
#[no_mangle]
pub unsafe extern "C" fn of_scene_leave(gate: *const SceneGate, room: u64) {
    (*gate).exit_room(room);
}

fn varint(mut n: u64, dst: &mut Vec<u8>) {
    while n >= 128 {
        dst.push((n as u8) | 128);
        n >>= 7;
    }
    dst.push(n as u8);
}

fn number(tag: u8, n: u64, dst: &mut Vec<u8>) {
    if n != 0 {
        dst.push(tag);
        varint(n, dst);
    }
}

/// OF-SF 1.1.12 PlayerPingRsp, including native frame prefix. Ping has seq_id 0.
fn ping_frame(packet: u32, client_ms: i64, server_ms: i64) -> Vec<u8> {
    let mut body = vec![8, 1];
    number(16, client_ms as u64, &mut body);
    number(24, server_ms as u64, &mut body);
    let mut frame = vec![0, 0];
    number(8, u64::from(packet), &mut frame);
    number(16, 1008, &mut frame);
    number(32, body.len() as u64, &mut frame);
    frame[1] = (frame.len() - 2) as u8;
    frame.extend(body);
    frame
}

/// # Safety
/// out must be writable for cap bytes. Zero means the frame did not fit.
#[no_mangle]
pub unsafe extern "C" fn of_ping_frame(
    packet: u32,
    client_ms: i64,
    server_ms: i64,
    out: *mut u8,
    cap: usize,
) -> usize {
    let frame = ping_frame(packet, client_ms, server_ms);
    if cap < frame.len() || out.is_null() {
        return 0;
    }
    std::ptr::copy_nonoverlapping(frame.as_ptr(), out, frame.len());
    frame.len()
}

/// Produce a notice prefix followed by the original PlayerRecorderData bytes.
/// The caller has validated that message with the complete native schema. Keeping
/// its original contents preserves all frame, pet, action and unknown fields.
fn movement_prefix(uid: u32, record_len: usize) -> Option<Vec<u8>> {
    if record_len > MAX_BODY || uid == 0 {
        return None;
    }
    let mut actor = Vec::with_capacity(16);
    number(8, u64::from(uid), &mut actor);
    actor.push(18);
    varint(record_len as u64, &mut actor);
    let mut notice = vec![8, 1, 18];
    varint((actor.len() + record_len) as u64, &mut notice);
    notice.extend(actor);
    (notice.len() + record_len <= MAX_BODY).then_some(notice)
}

/// # Safety
/// out must be writable for cap bytes. The return is the prefix length.
#[no_mangle]
pub unsafe extern "C" fn of_move_prefix(uid: u32, len: usize, out: *mut u8, cap: usize) -> usize {
    let Some(prefix) = movement_prefix(uid, len) else {
        return 0;
    };
    if cap < prefix.len() || out.is_null() {
        return 0;
    }
    std::ptr::copy_nonoverlapping(prefix.as_ptr(), out, prefix.len());
    prefix.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Arc, thread};

    #[test]
    fn independent_rooms_progress_and_writer_waits() {
        let gate = Arc::new(SceneGate::default());
        gate.enter_room(10);
        let other = gate.clone();
        thread::spawn(move || {
            other.enter_room(11);
            other.exit_room(11);
        })
        .join()
        .unwrap();
        assert!(!gate.enter_writer(false));
        gate.exit_room(10);
        assert!(gate.enter_writer(false));
        assert!(!gate.enter_writer(false));
        gate.exit_writer();
    }

    #[test]
    fn native_envelopes() {
        assert_eq!(
            ping_frame(7, 42, 100),
            [0, 7, 8, 7, 16, 240, 7, 32, 6, 8, 1, 16, 42, 24, 100]
        );
        assert_eq!(
            movement_prefix(42, 0),
            Some(vec![8, 1, 18, 4, 8, 42, 18, 0])
        );
        assert!(movement_prefix(42, MAX_BODY).is_none());
    }
}
