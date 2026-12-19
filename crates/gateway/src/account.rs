use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::fmt::Write as _;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::Semaphore;
use tokio::time::timeout;

use crate::transport::{connect, read_line, transfer};

const PREVIEW: &str = "/local/v1/accounts/import-preview";
pub const IMPORT_PREVIEW_LIMIT: usize = 8 * 1024 * 1024;
const HEADER_LIMIT: usize = 8192;
const WINDOW: Duration = Duration::from_secs(60);

pub struct Accounts {
    target: SocketAddr,
    signing_key: [u8; 32],
    sources: Mutex<SourceWindows>,
    source_limit: usize,
    previews: Semaphore,
}

struct SourceWindows {
    requests: HashMap<IpAddr, VecDeque<Instant>>,
    // At most one expiry entry per source. Active sources are rescheduled on expiry.
    expirations: BinaryHeap<Reverse<(Instant, IpAddr)>>,
}

struct Request {
    method: String,
    path: String,
    length: usize,
    resource_plaza: bool,
    asset_condition: Option<String>,
    modern_calendar: bool,
}

fn public_contract(path: &str) -> bool {
    matches!(path, "/of-contracts/v1/realm" | "/of-contracts/v1/content")
}

fn asset(path: &str) -> bool {
    if let Some(hash) = path
        .strip_prefix("/private/releases/")
        .or_else(|| path.strip_prefix("/private/notice-images/"))
    {
        return hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'));
    }
    path.strip_prefix("/private/photos/").is_some_and(|name| {
        let id = name.strip_prefix("thumb/").unwrap_or(name);
        !id.is_empty()
            && id.len() <= 19
            && !id.starts_with('0')
            && id.bytes().all(|b| b.is_ascii_digit())
    })
}

fn allowed(method: &str, path: &str) -> bool {
    if method == "POST" {
        return matches!(
            path.strip_prefix("/local/v1/accounts/"),
            Some(
                "challenge"
                    | "lookup"
                    | "check-nickname"
                    | "register"
                    | "login"
                    | "change-password"
                    | "bind"
                    | "launch"
                    | "mod-bind"
                    | "mod-revoke"
                    | "claim-gift"
                    | "import-preview"
                    | "import-apply"
                    | "import-undo"
            )
        );
    }
    if matches!(method, "GET" | "HEAD") && (asset(path) || matches!(
                path.strip_prefix("/private/resource-deltas/"),
                Some("2026-11-07-22-39-35" | "2026-11-25-10-44-03" | "2026-11-25-19-54-41")
            )) {
        return true;
    }
    method == "GET"
        && (public_contract(path)
            || matches!(
                path,
                "/local/v1/region"
                    | "/private/plaza"
                    | "/private/gifts"
                    | "/private/maintenance"
                    | "/private/resource-plan"
            ))
}

fn request(head: &[u8], direct: bool) -> Result<Request, u16> {
    if !head.is_ascii() {
        return Err(400);
    }
    let text = std::str::from_utf8(head).map_err(|_| 400u16)?;
    let mut lines = text.strip_suffix("\r\n\r\n").ok_or(400u16)?.split("\r\n");
    let mut words = lines.next().ok_or(400u16)?.split(' ');
    let method = words.next().ok_or(400u16)?;
    let path = words.next().ok_or(400u16)?;
    if !matches!(words.next(), Some("HTTP/1.0" | "HTTP/1.1")) || words.next().is_some() {
        return Err(400);
    }
    if (direct && !(method == "GET" && public_contract(path))) || !allowed(method, path) {
        return Err(404);
    }
    let mut headers = HashMap::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(400u16)?;
        if name.is_empty()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || value.bytes().any(|b| b.is_ascii_control() && b != b'\t')
        {
            return Err(400);
        }
        let name = name.to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "transfer-encoding"
                | "upgrade"
                | "expect"
                | "authorization"
                | "proxy-authorization"
                | "cookie"
        ) || (direct && name == "origin")
            || headers.insert(name, value.trim()).is_some()
        {
            return Err(400);
        }
    }
    let len = headers.get("content-length").copied().unwrap_or("0");
    if len.is_empty() || len.len() > 7 || !len.bytes().all(|b| b.is_ascii_digit()) {
        return Err(413);
    }
    let length = len.parse::<usize>().map_err(|_| 413u16)?;
    let maximum = match path {
        PREVIEW => IMPORT_PREVIEW_LIMIT,
        "/local/v1/accounts/change-password" => 4096,
        _ => 2048,
    };
    if length > maximum {
        return Err(413);
    }
    if method == "POST" {
        let media_type = headers
            .get("content-type")
            .and_then(|s| s.split(';').next());
        if length == 0 || !media_type.is_some_and(|v| v.eq_ignore_ascii_case("application/json")) {
            return Err(400);
        }
    } else if length != 0 {
        return Err(400);
    }
    Ok(Request {
        method: method.into(),
        path: path.into(),
        length,
        resource_plaza:headers.get("x-of-resource-plan")==Some(&"plaza"),
        asset_condition:headers.get("if-none-match").filter(|v|path.starts_with("/private/releases/") && v.len()<=512 && v.bytes().all(|c| (0x20..=0x7e).contains(&c))).map(|v|v.to_string()),
        modern_calendar:headers.get("x-of-activity-calendar")==Some(&"2"),
    })
}

fn mac(key: &[u8], data: &[u8]) -> String {
    let mut h = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts arbitrary keys");
    h.update(data);
    format!("{:x}", h.finalize().into_bytes())
}

fn signature(key: &[u8; 32], peer: IpAddr, path: &str, body: &[u8], stamp: u64) -> String {
    let mut source = b"limit-source\0".to_vec();
    match peer.to_canonical() {
        IpAddr::V4(v) => source.extend(v.octets()),
        IpAddr::V6(v) => source.extend(v.octets()),
    }
    let bucket = mac(key, &source);
    let digest = Sha256::digest(body);
    let proof = mac(
        key,
        format!("OF-SF-account-rate/1\nPOST\n{path}\n{digest:x}\n{stamp}\n{bucket}").as_bytes(),
    );
    format!("{stamp}.{bucket}.{proof}")
}

async fn reject<W: AsyncWrite + Unpin>(writer: &mut W, code: u16) -> io::Result<()> {
    let reason = match code {
        404 => "Not Found",
        413 => "Content Too Large",
        429 => "Too Many Requests",
        _ => "Bad Request",
    };
    let response =
        format!("HTTP/1.0 {code} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    writer.write_all(response.as_bytes()).await?;
    writer.flush().await
}

impl Accounts {
    pub fn new(target: SocketAddr, signing_key: [u8; 32], connection_limit: usize) -> Self {
        Self {
            target,
            signing_key,
            sources: Mutex::new(SourceWindows {
                requests: HashMap::new(),
                expirations: BinaryHeap::new(),
            }),
            source_limit: connection_limit.max(4096),
            previews: Semaphore::new(4),
        }
    }

    fn admit(&self, address: IpAddr) -> bool {
        let address = address.to_canonical();
        let mut windows = self.sources.lock().expect("rate limiter");
        let now = Instant::now();
        while windows
            .expirations
            .peek()
            .is_some_and(|Reverse((due, _))| *due <= now)
        {
            let Reverse((_, key)) = windows.expirations.pop().expect("expired source");
            let last = windows.requests.get(&key).and_then(|q| q.back()).copied();
            if let Some(last) = last.filter(|t| now.duration_since(*t) < WINDOW) {
                windows.expirations.push(Reverse((last + WINDOW, key)));
            } else {
                windows.requests.remove(&key);
            }
        }
        if !windows.requests.contains_key(&address) {
            if windows.requests.len() >= self.source_limit {
                return false;
            }
            windows.expirations.push(Reverse((now + WINDOW, address)));
        }
        let q = windows.requests.entry(address).or_default();
        while q.front().is_some_and(|t| now.duration_since(*t) >= WINDOW) {
            q.pop_front();
        }
        let proxy =
            address == std::net::Ipv4Addr::LOCALHOST || address == std::net::Ipv6Addr::LOCALHOST;
        if q.len() >= if proxy { 600 } else { 60 } {
            return false;
        }
        q.push_back(now);
        true
    }

    pub async fn serve<R, W>(
        &self,
        reader: &mut R,
        writer: &mut W,
        address: IpAddr,
        first_line: Option<Vec<u8>>,
    ) -> io::Result<()>
    where
        R: AsyncBufRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let direct = first_line.is_some();
        let mut head = first_line.unwrap_or_default();
        let parsed = timeout(Duration::from_secs(10), async {
            loop {
                let line = read_line(reader, HEADER_LIMIT - head.len()).await?;
                if !line.ends_with(b"\r\n") {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                head.extend_from_slice(&line);
                if line == b"\r\n" {
                    break;
                }
            }
            Ok::<_, io::Error>(request(&head, direct))
        })
        .await?;
        let req = match parsed {
            Ok(Ok(req)) => req,
            Ok(Err(code)) => return reject(writer, code).await,
            Err(_) => return reject(writer, 400).await,
        };
        if req.method == "POST" && !self.admit(address) {
            return reject(writer, 429).await;
        }
        let preview = req.path == PREVIEW;
        let _permit = if preview {
            match self.previews.try_acquire() {
                Ok(permit) => Some(permit),
                Err(_) => return reject(writer, 429).await,
            }
        } else {
            None
        };
        let mut body = vec![0; req.length];
        timeout(
            Duration::from_secs(if preview { 30 } else { 8 }),
            reader.read_exact(&mut body),
        )
        .await??;
        let mut backend = connect(self.target).await?;
        let mut head = format!(
            "{} {} HTTP/1.0\r\nHost: {}\r\nConnection: close\r\n",
            req.method, req.path, self.target
        );
        if req.method == "POST" {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_secs();
            let proof = signature(&self.signing_key, address, &req.path, &body, stamp);
            write!(head, "X-OF-Gateway-Rate: {proof}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n", req.length).expect("String write");
        }
        if req.path=="/private/resource-plan" && req.resource_plaza{head.push_str("X-OF-Resource-Plan: plaza\r\n");}
        if let Some(condition)=&req.asset_condition {write!(head,"If-None-Match: {condition}\r\n").expect("String write");}
        if req.path=="/private/plaza" && req.modern_calendar{head.push_str("X-OF-Activity-Calendar: 2\r\n");}
        head.push_str("\r\n");
        timeout(Duration::from_secs(8), async {
            backend.write_all(head.as_bytes()).await?;
            backend.write_all(&body).await
        })
        .await??;
        transfer(&mut backend, writer, Duration::from_secs(45)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_source_matches_legacy_gateway() {
        let key = std::array::from_fn(|n| n as u8);
        let value = signature(
            &key,
            "2001:db8::1".parse().unwrap(),
            "/local/v1/accounts/login",
            b"{}",
            12345,
        );
        assert_eq!(value, "12345.73127ff52cc828fb5d1cbd154c8c1a20f29b47dfd32cfa848432366651a4f385.0054ad2d57ed99e0ec216c9f0f9d778d0b0e52138b2f32ba71059425f2aff73c");
    }

    #[test]
    fn public_contract_and_account_are_distinct() {
        let contract = b"GET /of-contracts/v1/realm HTTP/1.1\r\nHost: localhost\r\n\r\n";
        let region = b"GET /local/v1/region HTTP/1.1\r\n\r\n";
        assert!(request(contract, true).is_ok());
        assert!(matches!(request(region, true), Err(404)));
        assert!(request(region, false).is_ok());
    }

    #[test]
    fn launcher_mod_controls_are_exact_account_posts() {
        for path in ["/local/v1/accounts/mod-bind", "/local/v1/accounts/mod-revoke"] {
            let head = format!(
                "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n"
            );
            assert!(request(head.as_bytes(), false).is_ok());
            assert!(matches!(request(head.as_bytes(), true), Err(404)));
            assert!(!allowed("GET", path));
            assert!(!allowed("POST", &format!("{path}/")));
        }
        assert!(!allowed("POST", "/local/v1/accounts/mod-other"));
    }

    #[test]
    fn larger_body_is_reserved_for_save_preview() {
        let head = |path, len| format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {len}\r\n\r\n"
        );
        assert!(request(head(PREVIEW, IMPORT_PREVIEW_LIMIT).as_bytes(), false).is_ok());
        assert!(matches!(request(head(PREVIEW, IMPORT_PREVIEW_LIMIT + 1).as_bytes(), false), Err(413)));
        assert!(matches!(request(head("/local/v1/accounts/login", 2049).as_bytes(), false), Err(413)));
    }
}
