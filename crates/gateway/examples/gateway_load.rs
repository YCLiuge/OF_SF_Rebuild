//! A synthetic private-ticket tunnel with a length-checked handshake and byte echo.
//! Start the "echo" mode beside the gateway. Use "load" from a separate machine or loopback.
use std::error::Error;
use std::fs::File;
use std::io::{self, BufReader};
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpSocket, TcpStream};
use tokio::task::JoinSet;
use tokio::time::{sleep_until, timeout};
use tokio_rustls::rustls::{pki_types::ServerName, ClientConfig, RootCertStore};
use tokio_rustls::{client::TlsStream, TlsConnector};

type BenchError = Box<dyn Error + Send + Sync>;

// PacketHead(packet_id=1,msg_id=1001,body_len=49), VerifyLoginTokenReq(field 3).
// This synthetic ticket is never issued by a real realm.
fn login_frame() -> Vec<u8> {
    let mut frame = vec![0, 7, 8, 1, 16, 0xe9, 7, 32, 49, 26, 47];
    frame.extend_from_slice(b"oft_");
    frame.extend_from_slice(&[b'x'; 43]);
    frame
}

async fn echo_client(mut socket: TcpStream) -> io::Result<()> {
    socket.set_nodelay(true)?;
    let expected = login_frame();
    let mut frame = vec![0; expected.len()];
    timeout(Duration::from_secs(10), socket.read_exact(&mut frame)).await??;
    if frame != expected {
        return Err(io::ErrorKind::InvalidData.into());
    }
    socket.write_all(b"OK").await?;
    let (mut r, mut w) = socket.split();
    tokio::io::copy(&mut r, &mut w).await?;
    Ok(())
}

async fn echo(address: &str) -> Result<(), BenchError> {
    let bind: SocketAddr = address.parse()?;
    if !bind.ip().is_loopback() {
        return Err("Echo backend must bind to loopback".into());
    }
    let raw = benchmark_socket(bind)?;
    raw.bind(bind)?;
    let listener = raw.listen(1024)?;
    println!("Echo listening on {}", listener.local_addr()?);
    loop {
        let (sock, _) = listener.accept().await?;
        tokio::spawn(echo_client(sock));
    }
}

fn benchmark_socket(addr: SocketAddr) -> io::Result<TcpSocket> {
    let socket = if addr.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    // The synthetic workload exchanges fixed 16-byte messages. Bound the
    // buffers of load-generator and echo sockets independently of the gateway.
    socket.set_recv_buffer_size(8192)?;
    socket.set_send_buffer_size(8192)?;
    Ok(socket)
}

async fn connect(
    tls: TlsConnector,
    target: SocketAddr,
    server: ServerName<'static>,
    source: SocketAddr,
) -> Result<TlsStream<TcpStream>, BenchError> {
    let socket = benchmark_socket(source)?;
    socket.bind(source)?;
    let raw = socket.connect(target).await?;
    raw.set_nodelay(true)?;
    let mut sock = tls.connect(server, raw).await?;
    sock.write_all(b"OF-SF/1 GAME\n").await?;
    sock.write_all(&login_frame()).await?;
    sock.flush().await?;
    let mut ok = [0; 2];
    sock.read_exact(&mut ok).await?;
    if &ok != b"OK" {
        return Err("Handshake echo differs".into());
    }
    Ok(sock)
}

struct Samples {
    actual: Vec<u64>,
    scheduled: Vec<u64>,
    lateness: Vec<u64>,
}

async fn probe(
    mut socket: TlsStream<TcpStream>,
    index: usize,
    online: usize,
    rounds: u32,
    rate: usize,
    start: Instant,
) -> (Samples, bool, TlsStream<TcpStream>) {
    let mut samples = Samples {
        actual: vec![],
        scheduled: vec![],
        lateness: vec![],
    };
    for seq in 0..rounds {
        let slot = seq as usize * online + index;
        let at = start + Duration::from_secs_f64(slot as f64 / rate as f64);
        sleep_until(at.into()).await;
        let sent = Instant::now();
        let payload = [(index as u64).to_be_bytes(), (seq as u64).to_be_bytes()].concat();
        let reply = timeout(Duration::from_secs(5), async {
            socket.write_all(&payload).await?;
            socket.flush().await?;
            let mut out = [0; 16];
            socket.read_exact(&mut out).await?;
            Ok::<_, io::Error>(payload == out)
        })
        .await;
        if !matches!(reply, Ok(Ok(true))) {
            return (samples, false, socket);
        }
        let received = Instant::now();
        samples.actual.push((received - sent).as_micros() as u64);
        samples
            .scheduled
            .push(received.saturating_duration_since(at).as_micros() as u64);
        samples
            .lateness
            .push(sent.saturating_duration_since(at).as_micros() as u64);
    }
    (samples, true, socket)
}

fn print_latency(label: &str, values: &mut [u64]) {
    if values.is_empty() {
        return;
    }
    values.sort_unstable();
    let at = |pct: usize| values[(values.len() * pct).div_ceil(100) - 1] as f64 / 1000.;
    println!(
        "{label}_ms p50={:.3} p95={:.3} p99={:.3} max={:.3}",
        at(50),
        at(95),
        at(99),
        at(100)
    );
}

async fn load(args: &[String]) -> Result<(), BenchError> {
    let [addr, dns, ca, source, port, n, rps, rounds, stop] = args else {
        return Err("load ADDR SERVER_NAME CA_PEM SOURCE_IP FIRST_SOURCE_PORT CLIENTS RPS ROUNDS STOP_ADMISSION_FILE".into());
    };
    let target: SocketAddr = addr.parse()?;
    let source: IpAddr = source.parse()?;
    let port: u16 = port.parse()?;
    let n: usize = n.parse()?;
    let rps: usize = rps.parse()?;
    let rounds: u32 = rounds.parse()?;
    if n == 0
        || n > 50000
        || rps == 0
        || rounds == 0
        || rounds > 1000
        || (port != 0 && port as usize + n > 65536)
    {
        return Err("Invalid client count, rate, ports or rounds".into());
    }
    let mut roots = RootCertStore::empty();
    for cert in rustls_pemfile::certs(&mut BufReader::new(File::open(ca)?)) {
        roots.add(cert?)?;
    }
    let tls = TlsConnector::from(Arc::new(
        ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    ));
    let name = ServerName::try_from(dns.clone())?;
    let mut sessions = Vec::with_capacity(n);
    let mut attempted = 0;
    let admission_start = Instant::now();
    for begin in (0..n).step_by(32) {
        if Path::new(stop).exists() {
            eprintln!("Stopped admission at host memory threshold");
            break;
        }
        let mut batch = JoinSet::new();
        for i in begin..(begin + 32).min(n) {
            let src = SocketAddr::new(source, if port == 0 { 0 } else { port + i as u16 });
            batch.spawn(timeout(
                Duration::from_secs(10),
                connect(tls.clone(), target, name.clone(), src),
            ));
            attempted += 1;
        }
        while let Some(done) = batch.join_next().await {
            match done? {
                Ok(Ok(sock)) => sessions.push(sock),
                Ok(Err(e)) => {
                    if attempted - sessions.len() <= 32 {
                        eprintln!("Admission failed: {e}");
                    }
                }
                Err(_) => eprintln!("Admission timeout"),
            }
        }
        if (begin + 32) % 1024 == 0 {
            eprintln!("Admitted {}/{}", sessions.len(), n);
        }
        if attempted - sessions.len() > 64 {
            break;
        }
    }
    let online = sessions.len();
    let admission_secs = admission_start.elapsed().as_secs_f64();
    println!("requested={n} attempted={attempted} online={online} admission_failures={} admission_s={admission_secs:.3}",attempted-online);
    if online == 0 {
        return Err("No admitted sessions".into());
    }
    // Give the generators time to register their individual timers. An
    // oversubscribed load host must report the delay instead of resetting it.
    let install = Instant::now();
    let start = install + Duration::from_secs(3);
    let mut jobs = JoinSet::new();
    for (index, sock) in sessions.into_iter().enumerate() {
        jobs.spawn(probe(sock, index, online, rounds, rps, start));
    }
    println!(
        "client_task_install_ms={:.1}",
        install.elapsed().as_secs_f64() * 1000.
    );
    let mut all = Samples {
        actual: vec![],
        scheduled: vec![],
        lateness: vec![],
    };
    let mut failures = 0;
    let mut held = Vec::with_capacity(online);
    while let Some(outcome) = jobs.join_next().await {
        let (sample, ok, socket) = outcome?;
        held.push(socket);
        all.actual.extend(sample.actual);
        all.scheduled.extend(sample.scheduled);
        all.lateness.extend(sample.lateness);
        if !ok {
            failures += 1;
        }
    }
    let elapsed = Instant::now()
        .saturating_duration_since(start)
        .as_secs_f64();
    println!("planned={} completed={} failed_sessions={failures} elapsed_s={elapsed:.3} completed_per_s={:.1}",online*rounds as usize,all.actual.len(),all.actual.len() as f64/elapsed);
    print_latency("actual_rtt", &mut all.actual);
    print_latency("scheduled_rtt", &mut all.scheduled);
    print_latency("send_lag", &mut all.lateness);
    if online != n || failures != 0 {
        return Err("Target load was not fully completed".into());
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), BenchError> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.split_first() {
        Some((mode,rest)) if mode=="echo" && rest.len()==1 => echo(&rest[0]).await,
        Some((mode,rest)) if mode=="load" => load(rest).await,
        _ => Err("Use echo ADDR or load ADDR SERVER_NAME CA_PEM SOURCE_IP FIRST_SOURCE_PORT CLIENTS RPS ROUNDS STOP_ADMISSION_FILE".into())
    }
}
