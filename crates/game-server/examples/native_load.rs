//! Native game load client. tests/rust_native_load.py owns the disposable DB.
#[allow(dead_code)]
#[path = "../src/proto.rs"]
mod pb;
#[path = "native_load/accounting.rs"]
mod accounting;

use anyhow::{bail, ensure, Context, Result};
use prost::Message;
use serde_json::{json, Value};
use std::{
    env,
    net::{IpAddr, SocketAddr},
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpSocket,
    sync::{mpsc, watch, Semaphore},
    task::JoinSet,
    time::{sleep_until, timeout, Instant},
};

const KEY: &str = "native-load-setting";
const CAMPAIGN: &str = "LOAD-CAMPAIGN";
const MAX_BODY: usize = 2 * 1024 * 1024;
const BASE: u32 = 1_000_001;
static TLS:OnceLock<tokio_rustls::TlsConnector>=OnceLock::new();

async fn send(
    w: &mut (impl AsyncWrite + Unpin),
    kind: u32,
    id: u32,
    msg: impl Message,
) -> Result<()> {
    let body = msg.encode_to_vec();
    let h = pb::PacketHead {
        msg_id: kind,
        packet_id: id,
        body_len: body.len() as u32,
        ..Default::default()
    };
    let mut frame = Vec::with_capacity(2 + h.encoded_len() + body.len());
    frame.extend_from_slice(&(h.encoded_len() as u16).to_be_bytes());
    h.encode(&mut frame)?;
    frame.extend_from_slice(&body);
    w.write_all(&frame).await?;
    Ok(())
}

// The frame count is not the number of actors. One 1208 can carry many
// ENTER rows, and first movement can repair the roster after a slow load.
struct Presence {
    viewer: usize,
    seen: Vec<bool>,
    frames: usize,
    repeats: usize,
}
impl Presence {
    fn record(&mut self, raw: &[u8]) -> Result<()> {
        let notice = pb::ServerSceneSyncDataNotice::decode(raw)?;
        ensure!(notice.status == 1, "rejected presence notice");
        self.frames += 1;
        for row in notice.data {
            for op in row.server_data {
                if op.action_type != pb::SceneActionType::Enter as i32 {
                    continue;
                }
                let actor = row.player_id.checked_sub(BASE).context("foreign presence")? as usize;
                let n = self.seen.len();
                ensure!(actor / n == self.viewer / n,
                        "cross-room ENTER, sender index {actor} viewer {} frame {}", self.viewer, self.frames);
                // finish_login sends one self ENTER after the initial snapshot.
                ensure!(actor != self.viewer || !self.seen[actor % n], "repeated self ENTER");
                ensure!(op.player.map(|p| p.player_id) == Some(row.player_id), "wrong ENTER actor");
                self.repeats += usize::from(std::mem::replace(&mut self.seen[actor % n], true));
            }
        }
        Ok(())
    }
}

struct Input<R> {
    presence: Option<Presence>,
    reader: BufReader<R>,
    next_seq: u32,
}
impl<R: AsyncRead + Unpin> Input<R> {
    async fn frame(&mut self) -> Result<(pb::PacketHead, Vec<u8>)> {
        let n = self.reader.read_u16().await? as usize;
        ensure!((1..=128).contains(&n), "unexpected header length");
        let mut head = [0u8; 128];
        self.reader.read_exact(&mut head[..n]).await?;
        let h = pb::PacketHead::decode(&head[..n])?;
        ensure!(
            h.body_len as usize <= MAX_BODY && h.flag == 0,
            "unexpected server framing"
        );
        if matches!(h.msg_id, 1002 | 1004 | 1006 | 1008) {
            ensure!(h.seq_id == 0, "numbered control reply");
        } else {
            ensure!(
                h.seq_id == self.next_seq,
                "sequence mismatch: expected {}, received {}",
                self.next_seq,
                h.seq_id
            );
            self.next_seq = self.next_seq.wrapping_add(1).max(1);
        }
        let mut body = vec![0; h.body_len as usize];
        self.reader.read_exact(&mut body).await?;
        if h.msg_id == 1208 {
            if let Some(check) = &mut self.presence {
                check.record(&body)?;
            }
        }
        Ok((h, body))
    }
    async fn reply(&mut self, kind: u32, id: u32) -> Result<Vec<u8>> {
        loop {
            let (h, body) = self.frame().await?;
            if h.msg_id == kind && h.packet_id == id {
                return Ok(body);
            }
            if h.msg_id==4538 && h.packet_id==3 {
                let cap=pb::PetWarehouseLimitNotice::decode(body.as_slice())?;
                ensure!(cap.status==1 && cap.warehouse_limit>0,"invalid login pet warehouse");
                continue;
            }
            ensure!(
                h.packet_id == 0 || h.msg_id == 1008 || (h.msg_id == 1931 && h.packet_id == 3),
                "unexpected reply {} id {}",
                h.msg_id,
                h.packet_id
            );
        }
    }
}

#[derive(Clone, Copy)]
struct Config {
    motion_sample: bool,
    burst: bool,
    campaign: bool,
    actions: bool,
    single: Option<usize>,
    addr: SocketAddr,
    source: IpAddr,
    first_port: u16,
    players: usize,
    group: usize,
    rounds: usize,
    rate: usize,
}

impl Config {
    fn turn_count(self) -> usize {
        self.rounds * if self.single.is_some() { 1 } else { 3 }
    }
    fn op(self, i: usize, turn: usize) -> usize {
        // In scene mode each source's last movement fences both broadcasts
        // on all recipient streams. Read through that position for every actor.
        if self.actions {
            return [1, 2, 0][turn % 3];
        }
        self.single.unwrap_or_else(|| operation(i,turn))
    }
    fn round(self, turn: usize) -> usize {
        if self.single.is_some() {
            turn
        } else {
            turn / 3
        }
    }
}

// Vary operation order across players while a GET always follows its own SET.
fn operation(i: usize, turn: usize) -> usize {
    [[0, 1, 2], [1, 0, 2], [1, 2, 0]][i % 3][turn % 3]
}
fn due(start: Instant, c: Config, i: usize, turn: usize) -> Instant {
    start + Duration::from_nanos(((turn * c.players + i) as u64) * 1_000_000_000 / c.rate as u64)
}
fn coordinate(i: usize, round: usize) -> i32 {
    ((i + 1) * 1000 + round + 1) as i32
}

#[derive(Default)]
struct Samples {
    actual: [Vec<u64>; 3],
    planned: [Vec<u64>; 3],
    lag: Vec<u64>,
    notices: usize,
    presence_frames: usize,
    presence_replays: usize,
    scene_counts: Vec<(usize, Vec<[usize; 2]>)>,
    per_second: Vec<usize>,
}
impl Samples {
    fn append(&mut self, mut other: Self) {
        for i in 0..3 {
            self.actual[i].append(&mut other.actual[i]);
            self.planned[i].append(&mut other.planned[i]);
        }
        self.lag.append(&mut other.lag);
        self.notices += other.notices;
        self.presence_frames += other.presence_frames;
        self.presence_replays += other.presence_replays;
        self.scene_counts.append(&mut other.scene_counts);
        if other.per_second.len() > self.per_second.len() {
            self.per_second.resize(other.per_second.len(), 0);
        }
        for (sum, n) in self.per_second.iter_mut().zip(other.per_second) {
            *sum += n;
        }
    }
}
type Starts = Vec<OnceLock<Instant>>;

async fn emit<W: AsyncWrite + Unpin>(
    w: &mut W,
    i: usize,
    c: Config,
    start: Instant,
    issued: &Starts,
) -> Result<()> {
    let mut progress = accounting::Progress::begin();
    for (turn, stamp) in issued.iter().enumerate() {
        let when = due(start, c, i, turn);
        if when > Instant::now() {
            sleep_until(when).await;
        }
        let round = c.round(turn);
        let id = (100 + turn) as u32;
        let kind = c.op(i, turn);
        stamp.set(Instant::now()).expect("new sample");
        progress.attempted += 1;
        match kind {
            0 => {
                send(
                    w,
                    1203,
                    id,
                    pb::PlayerSceneRecordReq {
                        data: Some(pb::PlayerRecorderData {
                            char_recorder_data_lst: vec![pb::CharacterRecorderData {
                                char_id: 101001,
                                // The optional fixture exercises a normal 1203 recorder sample,
                                // unlike the older position-only throughput benchmark.
                                data_lst: if c.motion_sample {
                                    vec![pb::SyncRecorderProperty {
                                        sync_type: 1,
                                        framestamp: round as i32,
                                        anime_is_grounded: true,
                                        ..Default::default()
                                    }]
                                } else {
                                    Vec::new()
                                },
                                pos: Some(pb::Vector3 {
                                    x: coordinate(i, round),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            }],
                            ..Default::default()
                        }),
                    },
                )
                .await?
            }
            1 if c.actions => send(w, 1967, id, pb::SendActionReq { action_id: 3385 }).await?,
            2 if c.actions => {
                send(w, 1919, id, pb::SceneInterActionPlayStatusReq {
                    action_status: Some(pb::ScenePlayerActionStatus { id: 39, ..Default::default() }),
                    push_type: 1,
                }).await?
            }
            1 => {
                send(
                    w,
                    1211,
                    id,
                    pb::SetArchiveInfoReq {
                        key: KEY.into(),
                        value: format!("{i}-{round}"),
                    },
                )
                .await?
            }
            _ => send(w, 1213, id, pb::GetArchiveInfoReq { key: KEY.into() }).await?,
        }
        progress.written += 1;
    }
    Ok(())
}

async fn observe<R: AsyncRead + Unpin>(
    r: &mut Input<R>,
    i: usize,
    c: Config,
    start: Instant,
    issued: &Starts,
) -> Result<Samples> {
    let mut out = Samples::default();
    let mut progress = accounting::Progress::begin();
    let movement=c.single.is_none_or(|op|op==0);
    let mut counts = vec![[0_usize; 2]; if c.actions { c.group } else { 0 }];
    let mut notices = vec![false; if movement { c.group * c.rounds } else { 0 }];
    let mut replies = vec![false; c.turn_count()];
    let mut acknowledged = 0;
    while acknowledged < replies.len() || out.notices < notices.len() {
        let (h, bytes) = r.frame().await?;
        let received = Instant::now();
        let turn = match h.msg_id {
            1206 => {
                ensure!(
                    movement,
                    "unexpected movement in archive-only workload"
                );
                let notice = pb::PlayerSceneSyncDataNotice::decode(bytes.as_slice())?;
                ensure!(
                    notice.status == 1 && notice.data.len() == 1 && h.packet_id == 0,
                    "invalid move notice"
                );
                let source = &notice.data[0];
                let j = source
                    .player_id
                    .checked_sub(BASE)
                    .context("invalid source UID")? as usize;
                ensure!(
                    j / c.group == i / c.group && source.data.len() == 1,
                    "movement leaked outside room"
                );
                let chars = &source.data[0].char_recorder_data_lst;
                ensure!(
                    chars.len() == 1 && chars[0].char_id == 101001,
                    "incorrect movement actor"
                );
                let x = chars[0].pos.context("missing movement position")?.x;
                let round = usize::try_from(x - coordinate(j, 0)).context("unexpected position")?;
                ensure!(round < c.rounds, "unexpected movement round");
                if c.motion_sample {
                    ensure!(chars[0].data_lst.as_slice() == [pb::SyncRecorderProperty {
                        sync_type: 1, framestamp: round as i32, anime_is_grounded: true,
                        ..Default::default()
                    }], "changed movement frame");
                }
                let item = &mut notices[(j % c.group) * c.rounds + round];
                ensure!(!*item, "duplicate movement delivery");
                *item = true;
                out.notices += 1;
                progress.deliveries += 1;
                if j != i {
                    continue;
                }
                if c.single.is_some(){round}else{round * 3 + (0..3).find(|&phase| c.op(i, phase) == 0).unwrap()}
            }
            1970 | 1922 if c.actions => {
                ensure!(h.packet_id == 0, "numbered action notice");
                let (source, kind) = if h.msg_id == 1970 {
                    let value = pb::SendActionNotice::decode(bytes.as_slice())?;
                    ensure!(value.status == 1 && value.action_id == 3385, "invalid action");
                    (value.from_player_id, 0)
                } else {
                    let value = pb::SceneInterActionPlayStatusNotice::decode(bytes.as_slice())?;
                    ensure!(value.status == 1 && value.push_type == 1
                        && value.action_status.is_some_and(|v| v.id == 39), "invalid pose");
                    (value.player_id, 1)
                };
                let j = source.checked_sub(BASE).context("unexpected scene actor")? as usize;
                ensure!(j / c.group == i / c.group, "action leaked outside room");
                counts[j % c.group][kind] += 1;
                continue;
            }
            1968 | 1920 if c.actions => {
                let turn = h.packet_id.checked_sub(100).context("unexpected scene reply ID")? as usize;
                ensure!(turn < replies.len() && c.op(i, turn) == if h.msg_id == 1968 { 1 } else { 2 },
                    "incorrect scene reply");
                let status = if h.msg_id == 1968 {
                    pb::SendActionRsp::decode(bytes.as_slice())?.status
                } else {
                    pb::SceneInterActionPlayStatusRsp::decode(bytes.as_slice())?.status
                };
                progress.rejected += usize::from(status != 1);
                ensure!(status == 1, "action rejected, status {status}");
                turn
            }
            1212 | 1214 if !c.actions => {
                let turn = h
                    .packet_id
                    .checked_sub(100)
                    .context("unexpected reply ID")? as usize;
                ensure!(
                    turn < replies.len()
                        && ((h.msg_id == 1212 && c.op(i, turn) == 1)
                            || (h.msg_id == 1214 && c.op(i, turn) == 2)),
                    "wrong reply"
                );
                // SetArchiveInfoRsp and GetArchiveInfoRsp have the same wire schema.
                let reply = pb::GetArchiveInfoRsp::decode(bytes.as_slice())?;
                ensure!(
                    reply.status == 1
                        && reply.key == KEY
                        && reply.value == format!("{i}-{}", if c.single==Some(2){0}else{c.round(turn)}),
                    "setting mismatch on message {} turn {} round {} role {}: status {}, key {:?}, value {:?}",
                    h.msg_id, turn, c.round(turn), i, reply.status, reply.key, reply.value
                );
                turn
            }
            _ => {
                ensure!(
                    h.packet_id == 0 || h.msg_id == 1008,
                    "unexpected game reply {}",
                    h.msg_id
                );
                continue;
            }
        };
        ensure!(!replies[turn], "duplicate gameplay reply");
        replies[turn] = true;
        acknowledged += 1;
        let sent = *issued[turn].get().context("reply received before issue")?;
        let planned = due(start, c, i, turn);
        let op = c.op(i, turn);
        progress.confirm(received - sent, received - planned, sent - planned);
        out.actual[op].push((received - sent).as_micros() as u64);
        out.planned[op].push((received - planned).as_micros() as u64);
        out.lag.push((sent - planned).as_micros() as u64);
        if c.single==Some(1) {
            let bucket = (received - start).as_secs() as usize;
            if out.per_second.len() <= bucket {
                out.per_second.resize(bucket + 1, 0);
            }
            out.per_second[bucket] += 1;
        }
    }
    if c.actions {
        ensure!(counts.iter().flatten().all(|n| (1..=c.rounds).contains(n)), "missing or extra scene notice");
        out.scene_counts.push((i / c.group, counts));
    }
    Ok(out)
}

struct Control {
    room_ready: mpsc::UnboundedSender<usize>,
    fenced: mpsc::UnboundedSender<usize>,
    fence: watch::Receiver<bool>,
    begin: watch::Receiver<Option<Instant>>,
    release: watch::Receiver<bool>,
    admissions: Arc<Semaphore>,
}
async fn client(
    i: usize,
    token: String,
    c: Config,
    ctl: Control,
    done: mpsc::UnboundedSender<Samples>,
) -> Result<()> {
    let permit = ctl.admissions.clone().acquire_owned().await?;
    let socket = TcpSocket::new_v4()?;
    socket.set_nodelay(true)?;
    socket.set_send_buffer_size(16384)?;
    socket.set_recv_buffer_size(32768)?;
    socket.bind(SocketAddr::new(
        c.source,
        if c.first_port == 0 {
            0
        } else {
            c.first_port + i as u16
        },
    ))?;
    let stream = socket.connect(c.addr).await?;
    if let Some(connector)=TLS.get(){
        let mut tls=connector.connect("localhost".try_into()?,stream).await?;
        tls.write_all(b"OF-SF/1 GAME\n").await?;
        let (r,w)=tokio::io::split(tls);
        protocol(i,token,c,ctl,done,permit,r,w).await
    }else{
        let (r,w)=stream.into_split();
        protocol(i,token,c,ctl,done,permit,r,w).await
    }
}
#[allow(clippy::too_many_arguments)]
async fn protocol<R:AsyncRead+Unpin,W:AsyncWrite+Unpin>(i:usize,token:String,c:Config,mut ctl:Control,
    done:mpsc::UnboundedSender<Samples>,permit:tokio::sync::OwnedSemaphorePermit,r:R,mut w:W)->Result<()>{
    let mut r = Input {
        presence: c.motion_sample.then(|| Presence {
            viewer: i, seen: vec![false; c.group], frames: 0, repeats: 0,
        }),
        reader: BufReader::with_capacity(4096, r),
        next_seq: 1,
    };
    let uid = BASE + i as u32;
    send(
        &mut w,
        1001,
        1,
        pb::VerifyLoginTokenReq {
            login_token: token,
            ..Default::default()
        },
    )
    .await?;
    let auth = pb::VerifyLoginTokenRsp::decode(r.reply(1002, 1).await?.as_slice())?;
    ensure!(
        auth.status == 1 && auth.user_id == uid,
        "ticket verification failed"
    );
    send(
        &mut w,
        1003,
        2,
        pb::PlayerLoginReq {
            client_version: "native-load".into(),
            // An empty OS name activates the Android loading grace period.
            // The probe needs a deterministic readiness boundary even for short runs.
            os_name: if c.motion_sample { "Windows".into() } else { Default::default() },
            is_reconnect: true,
            ..Default::default()
        },
    )
    .await?;
    let login = pb::PlayerLoginRsp::decode(r.reply(1004, 2).await?.as_slice())?;
    ensure!(
        login.status == 1 && login.scene_id == 9999 && login.channel_id == 1 + (i / c.group) as u32,
        "incorrect login location"
    );
    send(&mut w, 1005, 3, pb::PlayerMainDataReq {}).await?;
    let main = pb::PlayerMainDataRsp::decode(r.reply(1006, 3).await?.as_slice())?;
    ensure!(
        main.status == 1 && main.player_id == uid && !main.characters.is_empty(),
        "missing main character"
    );
    let scene = pb::SceneDataNotice::decode(r.reply(1016, 0).await?.as_slice())?;
    let view = scene.data.context("missing scene")?;
    ensure!(
        view.scene_id == 9999 && view.channel_id == login.channel_id,
        "wrong room"
    );
    if c.motion_sample {
        ensure!(view.players.first().map(|p| p.player_id) == Some(uid), "snapshot not self first");
        let mut members = vec![false; c.group];
        for actor in view.players {
            let j = actor.player_id.checked_sub(BASE).context("foreign snapshot")? as usize;
            ensure!(j / c.group == i / c.group && !std::mem::replace(&mut members[j % c.group], true),
                    "leaked or duplicate snapshot actor");
        }
    }
    drop(permit);
    ctl.room_ready.send(i)?;
    loop {
        let ready = timeout(Duration::from_secs(15), async {
            ctl.fence.wait_for(|go| *go).await.map(|_| ())
        })
        .await;
        if let Ok(result) = ready {
            result?;
            break;
        }
        send(&mut w, 1007, 9000, pb::PlayerPingReq::default()).await?;
    }
    send(&mut w, 1007, 9001, pb::PlayerPingReq::default()).await?;
    r.reply(1008, 9001).await?;
    if let Some(presence) = &r.presence {
        ensure!(presence.seen.iter().all(|&seen| seen),
                "incomplete roster before first movement");
    }
    ctl.fenced.send(i)?;
    let start = ctl.begin.wait_for(|v| v.is_some()).await?.expect("start");
    let mut samples = if c.burst {
        sleep_until(start).await;
        let sent = Instant::now();
        if c.campaign {
            send(&mut w, 2151, 100, pb::UseRedemptionCodeReq { code: CAMPAIGN.into() }).await?;
            let body = r.reply(2152, 100).await?;
            let reply = pb::UseRedemptionCodeRsp::decode(body.as_slice())?;
            ensure!(reply.status == 1 && reply.code == CAMPAIGN && reply.rewards.len() == 1,
                    "invalid campaign claim status {} rewards {}", reply.status, reply.rewards.len());
            let item = reply.rewards[0].main_item.as_ref().context("missing awarded item")?;
            ensure!(item.item_id == 101 && matches!(&item.item, Some(pb::item_info::Item::BaseItem(v)) if v.num==3),
                    "incorrect campaign award");
        } else {
            let request = pb::SetArchiveInfoReq { key: KEY.into(), value: format!("{i}-0") };
            send(&mut w, 1211, 100, request).await?;
            let body = r.reply(1212, 100).await?;
            let reply = pb::SetArchiveInfoRsp::decode(body.as_slice())?;
            ensure!(reply.status == 1 && reply.key == KEY && reply.value == format!("{i}-0"),
                    "invalid burst commit reply");
        }
        let received = Instant::now();
        let mut sample = Samples::default();
        sample.lag.push((sent - start).as_micros() as u64);
        sample.actual[1].push((received - sent).as_micros() as u64);
        sample.planned[1].push((received - start).as_micros() as u64);
        sample
    } else {
        let issued = (0..c.turn_count()).map(|_| OnceLock::new()).collect();
        tokio::try_join!(
            emit(&mut w, i, c, start, &issued),
            observe(&mut r, i, c, start, &issued)
        )?
        .1
    };
    if let Some(presence) = r.presence {
        samples.presence_frames = presence.frames;
        samples.presence_replays = presence.repeats;
    }
    done.send(samples)
        .map_err(|_| anyhow::anyhow!("sample receiver closed"))?;
    ctl.release.wait_for(|go| *go).await?;
    Ok(())
}

fn percentiles(data: &mut [u64]) -> Value {
    data.sort_unstable();
    let q = |n: usize| data[(n * data.len()).div_ceil(100) - 1] as f64 / 1000.;
    json!({"p50":q(50),"p95":q(95),"p99":q(99),"max":*data.last().unwrap() as f64/1000.})
}

async fn run() -> Result<Value> {
    if let Some(path)=env::var_os("OFSF_BENCH_CA"){
        let mut pem=std::io::BufReader::new(std::fs::File::open(path)?);
        let mut roots=tokio_rustls::rustls::RootCertStore::empty();
        for entry in rustls_pemfile::certs(&mut pem){roots.add(entry?)?;}
        let cfg=tokio_rustls::rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
        TLS.set(tokio_rustls::TlsConnector::from(Arc::new(cfg))).ok().context("TLS already configured")?;
    }
    let a: Vec<String> = env::args().skip(1).collect();
    ensure!(
        a.len() == 8 || (a.len()==9 && matches!(a[8].as_str(),"burst"|"campaign"|"writes"|"reads"|"movement"|"actions"|"counted-actions")),
        "native_load GAME_ADDR TICKETS_FILE GROUP ROUNDS RATE ADMISSIONS SOURCE_IP FIRST_PORT [burst|campaign|writes|reads|movement|actions|counted-actions]"
    );
    let tickets = std::fs::read_to_string(&a[1])?;
    let tokens = tickets.lines().map(str::to_owned).collect::<Vec<_>>();
    let c = Config {
        motion_sample: std::env::var_os("OFSF_TEST_MOTION_SAMPLE").as_deref() == Some("1".as_ref()),
        burst: a.get(8).is_some_and(|s| matches!(s.as_str(),"burst"|"campaign")),
        campaign: a.get(8).is_some_and(|s| s == "campaign"),
        actions: a.get(8).is_some_and(|s| s == "actions" || s == "counted-actions"),
        single: a.get(8).and_then(|s|["movement","writes","reads"].iter().position(|v|*v==s)),
        addr: a[0].parse()?,
        players: tokens.len(),
        group: a[2].parse()?,
        rounds: a[3].parse()?,
        rate: a[4].parse()?,
        source: a[6].parse()?,
        first_port: a[7].parse()?,
    };
    let batch: usize = a[5].parse()?;
    ensure!(
        c.group >= 1
            && c.players.is_multiple_of(c.group)
            && c.players > 0
            && c.players <= 30000
            && c.rounds > 0
            && c.rounds <= 500
            && c.rate > 0
            && batch > 0,
        "invalid benchmark dimensions"
    );
    if a.get(8).is_some_and(|s| s == "counted-actions") {
        accounting::enable(c.players * c.turn_count(), c.players * c.rounds * c.group);
    }
    ensure!(
        usize::from(c.first_port) + c.players <= 65536,
        "source ports exceed available range"
    );
    let (ready_tx, mut ready) = mpsc::unbounded_channel();
    let (fenced_tx, mut fenced) = mpsc::unbounded_channel();
    let (done_tx, mut done) = mpsc::unbounded_channel();
    let (fence, fence_rx) = watch::channel(false);
    let (begin, begin_rx) = watch::channel(None);
    let (release, release_rx) = watch::channel(false);
    let admissions = Arc::new(Semaphore::new(batch));
    let mut clients = JoinSet::new();
    let boot = Instant::now();
    for (i, token) in tokens.into_iter().enumerate() {
        let ctl = Control {
            room_ready: ready_tx.clone(),
            fenced: fenced_tx.clone(),
            fence: fence_rx.clone(),
            begin: begin_rx.clone(),
            release: release_rx.clone(),
            admissions: admissions.clone(),
        };
        let tx = done_tx.clone();
        clients.spawn(async move {
            client(i, token, c, ctl, tx)
                .await
                .with_context(|| format!("role {i}"))
        });
    }
    let mut admitted = 0;
    let result = tokio::select! {
        answer=async {
            for _ in 0..c.players {
                ready.recv().await.context("login reports closed")?; admitted+=1;
                if admitted%1000==0 {eprintln!("native roles in scene: {admitted}/{}",c.players);}
            }
            let admission=boot.elapsed();
            fence.send(true)?;
            for _ in 0..c.players {fenced.recv().await.context("fence missing")?;}
            let start=Instant::now()+Duration::from_millis(50);
            if accounting::active() {
                eprintln!("native_load: ready");
            }
            begin.send(Some(start))?;
            let mut all=Samples::default();
            for _ in 0..c.players {all.append(done.recv().await.context("reports missing")?);}
            let elapsed=start.elapsed().as_secs_f64();
            if c.burst {
                ensure!(all.planned[1].len()==c.players,"missing burst ACKs");
                let within_second=all.planned[1].iter().filter(|&&us|us<=1_000_000).count();
                let label=if c.campaign {"campaign_claim"} else {"set"};
                return Ok(json!({"mode":if c.campaign {"simultaneous-campaign"}else{"simultaneous-set"},"players":admitted,"room_size":c.group,
                                 "completed_requests":c.players,"verified_movement_deliveries":0,
                                 "steady_seconds":elapsed,"actual_rps":(c.players as f64/elapsed).round(),
                                 "admission_seconds":admission.as_secs_f64(),"committed_within_one_second":within_second,
                                 "latency":{(label):{"actual_ms":percentiles(&mut all.actual[1]),"scheduled_ms":percentiles(&mut all.planned[1])}},
                                 "send_lag_ms":percentiles(&mut all.lag)}));
            }
            let ops=c.players*c.turn_count();
            let names=if c.actions {["movement","action","pose"]} else {["movement","set","get"]};
            let mut measured=json!({});
            for (j,name) in names.iter().enumerate() {
                if c.single.is_some_and(|op|op!=j) {continue;}
                ensure!(all.actual[j].len()==c.players*c.rounds,"missing acknowledgments");
                measured[*name]=json!({"actual_ms":percentiles(&mut all.actual[j]),"scheduled_ms":percentiles(&mut all.planned[j])});
            }
            ensure!(all.notices==if c.single.is_none_or(|op|op==0) {c.group*c.players*c.rounds} else {0},"incomplete movement broadcasts");
            let mut summary=json!({"players":admitted,"room_size":c.group,"rounds":c.rounds,"target_rps":c.rate,
                      "completed_requests":ops,"actual_rps":(ops as f64/elapsed).round(),"steady_seconds":elapsed,
                      "admission_seconds":admission.as_secs_f64(),"verified_movement_deliveries":all.notices,
                      "send_lag_ms":percentiles(&mut all.lag),"latency":measured});
            if c.motion_sample {
                summary["verified_presence_frames"] = json!(all.presence_frames);
                summary["verified_self_enters"] = json!(c.players);
                summary["verified_visible_pairs"] = json!(c.players * (c.group - 1));
                summary["replayed_presence_rows"] = json!(all.presence_replays);
            }
            if c.actions {
                ensure!(all.scene_counts.len()==c.players, "missing action observers");
                all.scene_counts.sort_unstable_by_key(|v| v.0);
                for (index, room) in all.scene_counts.chunks_exact(c.group).enumerate() {
                    ensure!(room[0].0 == index && room.iter().all(|v| v == &room[0]),
                        "recipients disagree on actions in room {index}");
                }
                summary["mode"]=json!("scene-actions");
                for (kind, key) in ["verified_action_deliveries", "verified_pose_deliveries"].iter().enumerate() {
                    let count = all.scene_counts.iter().flat_map(|v| &v.1).map(|n| n[kind]).sum::<usize>();
                    summary[*key]=json!(count);
                }
            }
            if let Some(op)=c.single {
                summary["mode"]=json!(["paced-movement","paced-sets","database-reads"][op]);
                if op==1 {summary["commit_ack_per_second"]=json!(all.per_second);}
            }
            Ok(summary)
        } => answer,
        joined=clients.join_next()=> {
            if accounting::active() {
                // Wait for every producer/receiver to release its current
                // counters before reporting a partial run.
                clients.shutdown().await;
            }
            joined.context("no clients")???;
            bail!("client exited before receiving release");
        }
    };
    // Keep synthetic viewers connected until the test has read the live
    // delivery counters. Simultaneous EOF also publishes 1208 departures;
    // those are a different population from admission and steady play.
    if result.is_ok() {
        if let Some(dir) = env::var_os("OFSF_TEST_MOTION_FENCE") {
            let dir = std::path::PathBuf::from(dir);
            let signal = dir.join("release");
            std::fs::File::create_new(dir.join("ready"))?;
            timeout(Duration::from_secs(15), async {
                while !signal.is_file() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.context("timed out waiting for test observations")?;
        }
    }
    release.send_replace(true);
    while let Some(completion) = clients.join_next().await {
        completion??;
    }
    result
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() -> Result<()> {
    let result = timeout(Duration::from_secs(900), run()).await?;
    if accounting::active() {
        let mut report = result.as_ref().cloned().unwrap_or_else(|_| json!({}));
        report["partial"] = json!(result.is_err());
        report["accounting"] = accounting::report();
        println!("{}", serde_json::to_string_pretty(&report)?);
        result?;
    } else {
        println!("{}", serde_json::to_string_pretty(&result?)?);
    }
    Ok(())
}
