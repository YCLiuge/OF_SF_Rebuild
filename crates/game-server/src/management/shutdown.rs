//! Shared game protocol countdown for manager stop, process signals and release warnings.
use super::banners;
use crate::{
    network::{Broadcast, Peer},
    scene::Scene,
};
use std::{
    io,
    sync::atomic::{AtomicBool, AtomicI64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const NOTICE_MS: i64 = 120_000;
static WARNING: AtomicI64 = AtomicI64::new(0);
static STOP: AtomicI64 = AtomicI64::new(0);
static STOPPING: AtomicBool = AtomicBool::new(false);

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub(super) fn stopping() -> bool {
    STOPPING.load(Ordering::Acquire)
}

fn frame(deadline: i64, stopping: bool) -> Option<Broadcast> {
    let seconds = (deadline - now_ms() + 999) / 1000;
    if seconds <= 0 {
        return None;
    }
    let time = if seconds >= 120 {
        "2 分钟".to_owned()
    } else {
        format!("{seconds} 秒")
    };
    let action = if stopping {
        "关闭"
    } else {
        "更新并短暂重启"
    };
    let text = format!("服务器将在约 {time}后{action}，请提前结束当前操作。");
    Some(Broadcast::from_wire_ids(1722, banners::packet(&text)))
}

fn offer(peer: &Peer, deadline: i64, frame: &Broadcast) -> io::Result<()> {
    let previous = peer.update_warning.fetch_max(deadline, Ordering::AcqRel);
    if previous >= deadline {
        return Ok(());
    }
    let queued = frame.try_offer(peer);
    if !matches!(queued, Ok(true)) {
        let _ = peer.update_warning.compare_exchange(
            deadline,
            previous,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }
    queued.map(|_| ())
}

async fn broadcast(scene: &Scene, deadline: i64, stopping: bool) {
    if let Some(frame) = frame(deadline, stopping) {
        for batch in scene.active_peers().chunks(128) {
            for peer in batch {
                let _ = offer(peer, deadline, &frame);
            }
            tokio::task::yield_now().await;
        }
    }
}

pub(super) async fn issue_warning(scene: &Scene, deadline: i64) {
    WARNING.store(deadline, Ordering::Release);
    if STOP.load(Ordering::Acquire) == 0 {
        broadcast(scene, deadline, false).await;
    }
}

pub(crate) fn update_notice(peer: &Peer) -> io::Result<()> {
    let stop = STOP.load(Ordering::Acquire);
    let deadline = if stop > 0 {
        stop
    } else {
        WARNING.load(Ordering::Acquire)
    };
    if deadline > peer.update_warning.load(Ordering::Acquire) {
        if let Some(frame) = frame(deadline, stop > 0) {
            offer(peer, deadline, &frame)?;
        }
    }
    Ok(())
}

pub(crate) async fn announce_shutdown(scene: &Scene) {
    STOPPING.store(true, Ordering::Release);
    let peers = scene.active_peers();
    if peers.is_empty() {
        return;
    }
    let now = now_ms();
    let warning = WARNING.load(Ordering::Acquire);
    // A just-completed release warning satisfies the countdown only for the
    // connections still present that were successfully queued that same warning.
    if (0..=NOTICE_MS).contains(&(now - warning))
        && peers
            .iter()
            .all(|p| p.update_warning.load(Ordering::Acquire) >= warning)
    {
        return;
    }
    drop(peers);
    let deadline = if warning > now {
        warning
    } else {
        let end = now + NOTICE_MS;
        STOP.store(end, Ordering::Release);
        end
    };
    broadcast(scene, deadline, deadline != warning).await;
    tokio::time::sleep(Duration::from_millis((deadline - now_ms()).max(0) as u64)).await;
}
