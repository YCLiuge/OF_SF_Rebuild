use crate::transport::{read_line, transfer};
use std::{
    collections::HashMap, fmt::Write, future::Future, io, net::SocketAddr, sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufRead, AsyncWrite, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    task::JoinSet,
    time::timeout,
};

const HEADER_LIMIT: usize = 8192;
const HEADER_TIMEOUT: Duration = Duration::from_secs(8);
const CONTENT_IDLE: Duration = Duration::from_secs(45);
const SESSION_IDLE: Duration = Duration::from_secs(90);
const PROTOCOL: &str = "ofsf.mod.player.v1";

/// Listen on a separate local port when an existing player gateway owns TLS.
pub async fn serve_loopback(listener: TcpListener, shutdown: impl Future) -> io::Result<()> {
    let address = listener.local_addr()?;
    if !address.ip().is_loopback() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Mod ingress requires a loopback listener",
        ));
    }
    let proxy = Arc::new(PublicMods::configured(&[address.port()]));
    let capacity = Arc::new(Semaphore::new(128));
    let mut clients = JoinSet::new();
    tokio::pin!(shutdown);
    println!("Mod ingress listening on {address}");
    loop {
        tokio::select! {
            biased;
            _ = &mut shutdown => break,
            Some(_) = clients.join_next(), if !clients.is_empty() => (),
            result = listener.accept() => {
                let (socket, peer) = result?;
                if !peer.ip().is_loopback() { continue }
                let Ok(slot) = capacity.clone().try_acquire_owned() else { continue };
                let proxy = proxy.clone();
                clients.spawn(async move {
                    let _slot = slot;
                    let _ = serve_local_request(&proxy, socket).await;
                });
            }
        }
    }
    clients.shutdown().await;
    Ok(())
}

async fn serve_local_request(proxy: &PublicMods, socket: TcpStream) -> io::Result<()> {
    socket.set_nodelay(true)?;
    let (reader, mut writer) = socket.into_split();
    let mut reader = BufReader::new(reader);
    let route = timeout(HEADER_TIMEOUT, read_line(&mut reader, HEADER_LIMIT)).await??;
    if let Some(request) = Request::from_line(&route) {
        proxy.serve(request, &mut reader, &mut writer).await
    } else {
        reject(&mut writer, "404 Not Found").await
    }
}

pub(super) struct PublicMods {
    content: Option<Backend>,
    realtime: Option<Backend>,
}

struct Backend {
    target: SocketAddr,
    slots: Semaphore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Content,
    Session,
}

#[derive(Clone, Copy)]
pub(super) struct Request<'a> {
    route: Route,
    method: &'a str,
    path: &'a str,
}

fn segment(value: &str) -> bool {
    !matches!(value, "" | "." | "..")
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl<'a> Request<'a> {
    pub(super) fn from_line(line: &'a [u8]) -> Option<Self> {
        let line = std::str::from_utf8(line.strip_suffix(b"\r\n")?).ok()?;
        let mut words = line.split(' ');
        let method = words.next()?;
        let path = words.next()?;
        let version = words.next()?;
        if words.next().is_some() || !matches!(version, "HTTP/1.0" | "HTTP/1.1") {
            return None;
        }
        let route = if method == "GET" && path == "/mod/v1/session" && version == "HTTP/1.1" {
            Route::Session
        } else if matches!(method, "GET" | "HEAD") && content_path(path) {
            Route::Content
        } else {
            return None;
        };
        Some(Self {
            route,
            method,
            path,
        })
    }
}

fn content_path(path: &str) -> bool {
    if let Some(hash) = path.strip_prefix("/mod/v1/objects/") {
        return digest(hash);
    }
    let Some(manifest) = path.strip_prefix("/mod/v1/realms/") else {
        return false;
    };
    let mut parts = manifest.split('/');
    matches!((parts.next(), parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(realm), Some("channels"), Some(channel), Some("current"), None)
        if segment(realm) && segment(channel))
}

fn configured_target(name: &str, reserved_ports: &[u16]) -> io::Result<Option<SocketAddr>> {
    let value = match std::env::var(name) {
        Ok(value) if !value.is_empty() => value,
        Ok(_) | Err(std::env::VarError::NotPresent) => return Ok(None),
        Err(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid {name}"),
            ))
        }
    };
    let target: SocketAddr = value.parse().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name} must be an explicit loopback socket address"),
        )
    })?;
    if !target.ip().is_loopback() || target.port() == 0 || reserved_ports.contains(&target.port()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name} must use a separate loopback port"),
        ));
    }
    Ok(Some(target))
}

impl PublicMods {
    pub(super) fn configured(reserved_ports: &[u16]) -> Self {
        let target = |name| match configured_target(name, reserved_ports) {
            Ok(address) => address,
            Err(error) => {
                eprintln!("Optional Mod public route disabled: {error}");
                None
            }
        };
        let content = target("OFSF_MOD_PUBLIC_CONTENT_TARGET");
        let realtime = target("OFSF_MOD_PUBLIC_REALTIME_TARGET");
        if content.is_some() && content == realtime {
            eprintln!("Optional Mod public routes disabled: content and realtime targets must be separate");
            return Self {
                content: None,
                realtime: None,
            };
        }
        Self {
            content: content.map(|target| Backend {
                target,
                slots: Semaphore::new(32),
            }),
            realtime: realtime.map(|target| Backend {
                target,
                slots: Semaphore::new(64),
            }),
        }
    }

    pub(super) async fn serve<R, W>(
        &self,
        request: Request<'_>,
        reader: &mut R,
        writer: &mut W,
    ) -> io::Result<()>
    where
        R: AsyncBufRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let backend = match request.route {
            Route::Content => &self.content,
            Route::Session => &self.realtime,
        };
        let Some(backend) = backend else {
            return reject(writer, "404 Not Found").await;
        };
        let Ok(_slot) = backend.slots.try_acquire() else {
            return reject(writer, "429 Too Many Requests").await;
        };
        let Ok(Ok(headers)) = timeout(HEADER_TIMEOUT, read_headers(reader, HEADER_LIMIT)).await
        else {
            return reject(writer, "400 Bad Request").await;
        };
        let Ok(head) = upstream_head(request, &headers, backend.target) else {
            return reject(writer, "400 Bad Request").await;
        };
        let Ok(Ok(mut socket)) =
            timeout(Duration::from_secs(3), TcpStream::connect(backend.target)).await
        else {
            return reject(writer, "502 Bad Gateway").await;
        };
        socket.set_nodelay(true)?;
        timeout(HEADER_TIMEOUT, socket.write_all(head.as_bytes())).await??;
        match request.route {
            Route::Content => {
                timeout(
                    Duration::from_secs(600),
                    transfer(&mut socket, writer, CONTENT_IDLE),
                )
                .await?
            }
            Route::Session => session(reader, writer, socket).await,
        }
    }
}

type Headers = HashMap<String, String>;

async fn read_headers<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    mut remaining: usize,
) -> io::Result<Headers> {
    let mut headers = Headers::new();
    loop {
        let bytes = read_line(reader, remaining).await?;
        remaining -= bytes.len();
        if bytes == b"\r\n" {
            return Ok(headers);
        }
        let line = bytes
            .strip_suffix(b"\r\n")
            .filter(|line| line.is_ascii())
            .ok_or(io::ErrorKind::InvalidData)?;
        let (name, value) = std::str::from_utf8(line)
            .ok()
            .and_then(|line| line.split_once(':'))
            .ok_or(io::ErrorKind::InvalidData)?;
        if name.is_empty()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || value.bytes().any(|b| b.is_ascii_control() && b != b'\t')
            || headers
                .insert(name.to_ascii_lowercase(), value.trim().to_owned())
                .is_some()
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
}

fn value<'a>(headers: &'a Headers, key: &str) -> Option<&'a str> {
    headers.get(key).map(String::as_str)
}

fn token(headers: &Headers, key: &str, expected: &str) -> bool {
    value(headers, key).is_some_and(|value| {
        value
            .split(',')
            .any(|part| part.trim().eq_ignore_ascii_case(expected))
    })
}

fn b64(value: &str, length: usize, padding: &str) -> bool {
    value.len() == length
        && value.strip_suffix(padding).is_some_and(|bytes| {
            bytes
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
        })
}

fn upstream_head(
    request: Request<'_>,
    headers: &Headers,
    target: SocketAddr,
) -> io::Result<String> {
    if headers.contains_key("transfer-encoding")
        || headers.contains_key("expect")
        || value(headers, "content-length").is_some_and(|value| value != "0")
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut head = format!(
        "{} {} HTTP/1.1\r\nHost: {target}\r\n",
        request.method, request.path
    );
    match request.route {
        Route::Content => {
            if headers.contains_key("upgrade") {
                return Err(io::ErrorKind::InvalidData.into());
            }
            head.push_str("Connection: close\r\n");
            for (key, field) in [
                ("range", "Range"),
                ("if-range", "If-Range"),
                ("if-none-match", "If-None-Match"),
            ] {
                if let Some(value) = value(headers, key) {
                    if value.len() > 512 {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    write!(head, "{field}: {value}\r\n").expect("String write");
                }
            }
        }
        Route::Session => {
            let key = value(headers, "sec-websocket-key")
                .filter(|key| b64(key, 24, "=="))
                .ok_or(io::ErrorKind::InvalidData)?;
            if headers.contains_key("origin")
                || !value(headers, "host").is_some_and(|host| !host.is_empty())
                || !token(headers, "connection", "upgrade")
                || !token(headers, "upgrade", "websocket")
                || value(headers, "sec-websocket-version") != Some("13")
                || !value(headers, "sec-websocket-protocol")
                    .is_some_and(|list| list.split(',').any(|p| p.trim() == PROTOCOL))
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            write!(head, "Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: {PROTOCOL}\r\nSec-WebSocket-Key: {key}\r\n")
                .expect("String write");
        }
    }
    head.push_str("\r\n");
    Ok(head)
}

async fn session<R, W>(reader: &mut R, writer: &mut W, socket: TcpStream) -> io::Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let (input, mut output) = socket.into_split();
    let mut input = BufReader::new(input);
    let response = timeout(HEADER_TIMEOUT, async {
        let status = read_line(&mut input, 1024).await?;
        if status != b"HTTP/1.1 101 Switching Protocols\r\n" {
            return Err(io::ErrorKind::InvalidData.into());
        }
        read_headers(&mut input, HEADER_LIMIT - status.len()).await
    })
    .await;
    let Ok(Ok(headers)) = response else {
        return reject(writer, "502 Bad Gateway").await;
    };
    let Some(accept) = value(&headers, "sec-websocket-accept").filter(|key| b64(key, 28, "="))
    else {
        return reject(writer, "502 Bad Gateway").await;
    };
    if !token(&headers, "connection", "upgrade")
        || !token(&headers, "upgrade", "websocket")
        || value(&headers, "sec-websocket-protocol") != Some(PROTOCOL)
        || headers.contains_key("sec-websocket-extensions")
        || headers.contains_key("content-length")
        || headers.contains_key("transfer-encoding")
    {
        return reject(writer, "502 Bad Gateway").await;
    }
    let reply = format!("HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: {PROTOCOL}\r\n\r\n");
    timeout(HEADER_TIMEOUT, async {
        writer.write_all(reply.as_bytes()).await?;
        writer.flush().await
    })
    .await??;
    tokio::select! {
        result = transfer(&mut input, writer, SESSION_IDLE) => result,
        result = transfer(reader, &mut output, SESSION_IDLE) => result,
    }
}

async fn reject<W: AsyncWrite + Unpin>(writer: &mut W, status: &str) -> io::Result<()> {
    let reply = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    timeout(HEADER_TIMEOUT, async {
        writer.write_all(reply.as_bytes()).await?;
        writer.flush().await
    })
    .await?
}
