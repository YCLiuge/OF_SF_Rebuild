//! One supervised process per explicitly enabled neighbour. Retry transport
//! errors with backoff; a policy error requires an explicit operator action.
use super::{mesh, projection::Projection, Control, Failure, Slot, Status};
use crate::scene::{self, Scene};
use of_partner_link::{
    ipc::{self, Down, Fault, Start, Up, MAX_BATCH, MAX_IPC},
    policy::{self, Settings},
};
use std::{process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{ChildStdin, ChildStdout, Command},
    sync::{broadcast::error::TryRecvError, mpsc, watch},
    time::{self, Instant},
};

/// Ordinary transport failures back off as before. A known v2 collision is a
/// separate retry budget. Two fresh attempts at most before operator review.
/// Transport errors in between cannot replenish that budget.
#[derive(Default)]
struct Retry {
    attempts: u32,
    conflicts: u8,
}

impl Retry {
    fn delay(&mut self, reason: Fault) -> Option<u64> {
        match reason {
            Fault::NegotiationConflict if self.conflicts < 2 => self.conflicts += 1,
            Fault::NegotiationTimeout
            | Fault::HeartbeatTimeout
            | Fault::Timeout
            | Fault::Transport
            | Fault::AliasRotation
            | Fault::Worker => {}
            _ => return None,
        }
        let delay = 12u64 << self.attempts.min(4);
        self.attempts = self.attempts.saturating_add(1);
        Some(delay)
    }
}

pub(super) async fn supervise(
    scene: Arc<Scene>,
    control: Arc<Control>,
    slot: Arc<Slot>,
    mut desired: watch::Receiver<Option<Settings>>,
    mut stop: watch::Receiver<bool>,
) {
    let mut retry = Retry::default();
    let mut last_failure = None;
    let mut last_udp = None;
    let mut cooldown = Instant::now();
    loop {
        if *stop.borrow() {
            break;
        }
        let next = desired.borrow_and_update().clone();
        let Some(settings) = next else {
            slot.set(Status::new("off"));
            retry = Retry::default();
            last_failure = None;
            last_udp = None;
            tokio::select! {_=stop.changed()=>break,_=desired.changed()=>continue}
        };
        if cooldown > Instant::now() {
            let mut st = Status::new("cooldown");
            st.retry_at = st.since
                + cooldown
                    .saturating_duration_since(Instant::now())
                    .as_millis() as i64;
            slot.set(st);
            tokio::select! {_=stop.changed()=>break,_=desired.changed()=>continue,_=time::sleep_until(cooldown)=>{}}
        }
        let mut state = Status::new("connecting");
        state.last_failure = last_failure;
        state.last_udp = last_udp;
        let mut projection = Projection::new(settings.clone(), slot.index);
        slot.set(state.clone());
        let fault = tokio::select! {
            biased;
            _=stop.changed()=>None,
            _=desired.changed()=>None,
            e=connect(&scene,&control,&slot,&settings,&mut projection,&mut state)=>Some(e),
        };
        control
            .board
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(slot.index);
        // The old worker has been dropped and killed. The counterpart expires
        // its previous direct neighbour after nine seconds. Do not overlap.
        cooldown = Instant::now() + Duration::from_secs(12);
        slot.set(Status::new("closing"));
        for _ in 0..12 {
            if projection.clear(&scene) || *stop.borrow() {
                break;
            }
            time::sleep(Duration::from_millis(100)).await;
        }
        let Some(reason) = fault else {
            retry = Retry::default();
            continue;
        };
        last_udp = state.last_udp;
        let failed_at = scene::millis();
        let was_online = state.state == "online";
        last_failure = Some(Failure {
            at: failed_at,
            fault: reason,
            was_online,
        });
        state.last_failure = last_failure;
        state.fault = Some(reason);
        state.visitors = 0;
        state.local = 0;
        state.nodes.clear();
        state.suggestions.clear();
        state.standby = false;
        state.relayed = 0;
        if was_online && failed_at - state.since > 60_000 {
            retry = Retry::default();
        }
        state.since = failed_at;
        if let Some(delay) = retry.delay(reason) {
            state.state = "retry";
            state.retry_at = state.since + (delay * 1000) as i64;
            slot.set(state);
            tokio::select! {
                _=stop.changed()=>break,
                _=desired.changed()=>retry=Retry::default(),
                _=time::sleep(Duration::from_secs(delay))=>{}
            }
        } else {
            state.state = "blocked";
            slot.set(state);
            tokio::select! {_=stop.changed()=>break,_=desired.changed()=>retry=Retry::default()}
        }
    }
    slot.set(Status::new("off"));
}
async fn send(w: &mut ChildStdin, msg: &Down) -> Result<(), Fault> {
    let bytes = ipc::encode(msg).map_err(|_| Fault::Capacity)?;
    time::timeout(Duration::from_millis(600), w.write_all(&bytes))
        .await
        .map_err(|_| Fault::Worker)?
        .map_err(|_| Fault::Worker)
}
async fn listen(mut r: ChildStdout, tx: mpsc::Sender<Up>) {
    // read_exact is not cancellation safe. This dedicated reader lives and
    // dies with the child, and cannot build an unbounded host queue.
    while let Ok(len) = r.read_u32().await {
        if len == 0 || len as usize > MAX_IPC {
            break;
        }
        let mut data = vec![0; len as usize];
        if r.read_exact(&mut data).await.is_err() {
            break;
        }
        let Ok(up) = serde_json::from_slice::<Up>(&data) else {
            break;
        };
        if tx.send(up).await.is_err() {
            break;
        }
    }
}
struct Reader(tokio::task::JoinHandle<()>);
impl Drop for Reader {
    fn drop(&mut self) {
        self.0.abort()
    }
}
fn valid_nodes(nodes: &[ipc::Node], ignored: &[String]) -> bool {
    let mut seen = std::collections::HashSet::new();
    !nodes.is_empty()
        && nodes.len() <= policy::MAX_NODES
        && nodes.iter().enumerate().all(|(i, n)| {
            let name = policy::server_name(&n.origin).to_lowercase();
            policy::valid_origin(&n.origin)
                && seen.insert(&n.origin)
                && (if i == 0 {
                    n.hops == 1 && n.confirmed
                } else {
                    (2..=policy::MAX_NODES + 1).contains(&(n.hops as usize))
                })
                && ignored.iter().any(|s| s.to_lowercase() == name) == n.ignored
        })
}
async fn connect(
    scene: &Scene,
    c: &Control,
    slot: &Slot,
    settings: &Settings,
    p: &mut Projection,
    state: &mut Status,
) -> Fault {
    let Ok(exe) = std::env::current_exe() else {
        return Fault::Worker;
    };
    let mut cmd = Command::new(exe);
    cmd.arg("partner-worker")
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        if let Some(root) = std::env::var_os("SystemRoot") {
            cmd.env("SystemRoot", root);
        }
        cmd.creation_flags(0x08000000);
    }
    let Ok(mut child) = cmd.spawn() else {
        return Fault::Worker;
    };
    let Some(mut w) = child.stdin.take() else {
        return Fault::Worker;
    };
    let Some(r) = child.stdout.take() else {
        return Fault::Worker;
    };
    let (tx, mut rx) = mpsc::channel(16);
    let _reader = Reader(tokio::spawn(listen(r, tx)));
    let current = c.snapshot();
    let plan = current.plan;
    if !plan.enabled || plan.partners.get(slot.index) != Some(settings) {
        return Fault::Suppressed;
    }
    let multi = plan.mesh && plan.partners.iter().filter(|p| p.enabled).count() > 1;
    if multi {
        p.enable_transit();
    }
    let start = Start {
        mesh: plan.mesh,
        ignored: plan.ignored.clone(),
        site: c.site.clone(),
        target: settings.address.clone(),
        expected_prefix: current.registry[slot.index].prefix.clone(),
        rooms: settings
            .rooms
            .iter()
            .filter(|_| settings.presence)
            .map(|a| a.peer_key())
            .collect(),
        channels: settings
            .channels
            .iter()
            .filter(|_| settings.world)
            .map(|a| a.peer)
            .collect(),
    };
    if let Err(e) = send(&mut w, &Down::Start(start)).await {
        return e;
    }
    let epoch = Instant::now();
    let mut tick = time::interval(Duration::from_millis(
        1000 / u64::from(settings.limits.movement),
    ));
    tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut chat = None;
    let result:Result<(),Fault>=async{
        loop{
            tokio::select!{
                biased;
                _=tick.tick()=>{
                    let now=epoch.elapsed().as_millis() as u64;
                    let (scene_limits,world_limits)=super::bounds();
                    let revision={
                        let current=c.current.read().unwrap_or_else(|e|e.into_inner());
                        if !current.plan.enabled || current.plan.mesh!=plan.mesh || current.plan.ignored!=plan.ignored
                            || current.plan.partners.get(slot.index)!=Some(settings)
                            || current.plan.validate(&current.registry,scene_limits,world_limits).is_err(){
                            return Err(Fault::Suppressed)
                        }
                        current.revision
                    };
                    let (occupied,mut items)=if let Some(ch)=chat.as_mut(){
                        let mut batch=if multi {
                            let (actors,messages)=p.offer();
                            if now<3000 {
                                mesh::Batch{standby:true,..Default::default()}
                            } else {
                                c.board.lock().unwrap_or_else(|e|e.into_inner()).exchange(slot.index,actors,messages)
                            }
                        } else {mesh::Batch::default()};
                        let (occupied,mut items)=if multi {p.routed_tick(scene,state,&batch)?} else {p.tick(scene,state)?};
                        let ch:&mut tokio::sync::broadcast::Receiver<super::Chat>=ch;
                        for _ in 0..64{
                            if items.len()>=MAX_BATCH{break}
                            match ch.try_recv(){
                                Ok(e) if e.revision==revision=>match p.forward(scene,e,now)?{
                                    Some(text)=>items.push(text),None=>state.filtered+=1
                                },
                                Ok(_)=>state.filtered+=1,
                                Err(TryRecvError::Lagged(n))=>state.pressure+=n,
                                Err(_)=>break,
                            }
                        }
                        if multi {p.transit_chat(std::mem::take(&mut batch.chat),&mut items,now,state);}
                        (occupied,items)
                    }else{(vec![],vec![])};
                    state.sent+=items.len() as u64;
                    send(&mut w,&Down::Frame{occupied,items:std::mem::take(&mut items)}).await?;
                    slot.set(state.clone());
                },
                message=rx.recv()=>{
                    match message.ok_or(Fault::Worker)?{
                        Up::Ready(name) if chat.is_none() && name.chars().count()<=14=>{
                            state.state="online";state.since=scene::millis();state.remote=name;
                            chat=Some(c.chat.subscribe());
                            slot.set(state.clone());
                        }
                        Up::Nodes(nodes) if chat.is_some() && plan.mesh && valid_nodes(&nodes,&plan.ignored)=>{
                            if multi {
                                c.board.lock().unwrap_or_else(|e|e.into_inner()).update(slot.index,&nodes);
                            }
                            state.nodes=nodes;
                        }
                        Up::Suggestions(addrs) if chat.is_some() && plan.mesh
                            && addrs.len() <= policy::MAX_SUGGESTIONS
                            && addrs.iter().all(|a|a.public_partner() && a != &settings.address)=>{
                            state.suggestions=addrs;
                        }
                        Up::Refresh if chat.is_some()=>p.refresh(),
                        Up::Frame{items,filtered,id_drops}=>{
                            state.filtered+=u64::from(filtered);
                            for (total, add) in state.id_drops.iter_mut().zip(id_drops) {
                                *total = total.saturating_add(u64::from(add));
                            }
                            if !items.is_empty(){
                                if chat.is_none(){return Err(Fault::WorkerFrame)}
                                p.ingest(scene,items,epoch.elapsed().as_millis() as u64,state)?
                            }
                        }
                        Up::DatagramIssue(issue) if !issue.kept || chat.is_some()=>{
                            state.record_udp(issue);
                        }
                        Up::End(e)=>return Err(e),
                        _=>return Err(Fault::WorkerFrame)
                    }
                }
            }
        }
    }.await;
    result.err().unwrap_or(Fault::Worker)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collisions_retry_twice_but_other_rejections_never_retry() {
        let mut retry = Retry::default();
        assert_eq!(retry.delay(Fault::NegotiationConflict), Some(12));
        assert_eq!(retry.delay(Fault::NegotiationConflict), Some(24));
        assert_eq!(retry.delay(Fault::NegotiationConflict), None);
        assert_eq!(Retry::default().delay(Fault::AliasRotation), Some(12));
        let mut mixed = Retry::default();
        assert!(mixed.delay(Fault::NegotiationConflict).is_some());
        assert!(mixed.delay(Fault::NegotiationTimeout).is_some());
        assert!(mixed.delay(Fault::NegotiationConflict).is_some());
        assert_eq!(mixed.delay(Fault::NegotiationConflict), None);
        for fault in [
            Fault::NegotiationFormat,
            Fault::NegotiationType,
            Fault::VersionRejected,
            Fault::VersionMismatch,
            Fault::Identity,
            Fault::Topology,
            Fault::Capacity,
            Fault::PacketFormat,
            Fault::KcpSegment,
            Fault::KcpSequence,
            Fault::Compression,
            Fault::EnvelopeFormat,
            Fault::MessageId,
            Fault::WorkerFrame,
            Fault::OutboundFrame,
            Fault::Suppressed,
        ] {
            assert_eq!(Retry::default().delay(fault), None);
        }
        for _ in 0..9 {
            assert!(retry.delay(Fault::Transport).unwrap() <= 192);
        }
    }

    #[test]
    fn datagram_reports_keep_only_the_last_numeric_error_across_retries() {
        use ipc::{DatagramIssue, UdpCause, UdpOp};
        let mut status = Status::new("online");
        let first = DatagramIssue {
            op: UdpOp::Receive,
            cause: UdpCause::Reset,
            os_code: Some(10054),
            kept: true,
        };
        status.record_udp(first);
        assert!(status.last_failure.is_none());
        assert_eq!(status.state, "online");
        let mut next = Status::new("connecting");
        next.last_udp = status.last_udp;
        next.record_udp(DatagramIssue {
            op: UdpOp::Send,
            cause: UdpCause::Busy,
            os_code: None,
            kept: false,
        });
        let v = serde_json::to_value(&next).unwrap();
        assert_eq!(v["last_udp"]["events"], 2);
        assert_eq!(
            v["last_udp"]["issue"],
            serde_json::json!({"op":"send","cause":"busy","os_code":null,"kept":false})
        );
        assert!(serde_json::to_value(Status::new("off"))
            .unwrap()
            .get("last_udp")
            .is_none());
    }

    #[test]
    fn recovered_summary_is_bounded_and_has_no_peer_or_payload_fields() {
        let mut status = Status::new("online");
        status.last_failure = Some(Failure {
            at: 1200,
            fault: Fault::NegotiationConflict,
            was_online: false,
        });
        let value = serde_json::to_value(status).unwrap();
        assert!(value["fault"].is_null());
        assert_eq!(
            value["last_failure"],
            serde_json::json!({"at":1200, "fault":"negotiation_conflict", "was_online":false})
        );
    }
}
