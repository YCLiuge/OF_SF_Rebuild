//! Bounded loopback HTTP transport. The parsed head is borrowed from one buffer for the whole request.
use super::{
    request::{self, Request},
    route, Fault, Reply, Service, NOTICE_UPLOAD, VERSION,
};
use crate::management::{endpoint::Endpoint, lifecycle::Phase, notices, panel};
use serde_json::json;
use std::{io, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    sync::Semaphore,
    time::{timeout, timeout_at, Instant},
};

const LOGIN_COVER: &str = "/admin/morning_e86a1c543e13.webp";
const MAX_REQUESTS: usize = 32;
static UPLOADS: Semaphore = Semaphore::const_new(2);
async fn receive<'a>(
    reader: &mut BufReader<impl AsyncRead + Unpin>,
    head: &'a mut Vec<u8>,
) -> Result<Request<'a>, Fault> {
    let mut bounded = (&mut *reader).take(8192);
    while !head.ends_with(b"\r\n\r\n") {
        if bounded
            .read_until(b'\n', head)
            .await
            .map_err(|_| Fault::bad())?
            == 0
        {
            break;
        }
    }
    request::parse(std::str::from_utf8(head).map_err(|_| Fault::bad())?)
}

async fn upload(
    reader: &mut BufReader<impl AsyncRead + Unpin>,
    r: &Request<'_>,
    service: &Service,
    endpoint: &Endpoint,
    origin: &str,
) -> Result<Reply, Fault> {
    // Validate the listener, identity and privilege before allocating the larger body.
    let mime = r.image_type(origin)?;
    let cookie = service.identity.cookie(r.headers.get("cookie").copied(), &endpoint.cookie_name);
    let user = service.identity.user(r.headers.get("authorization").copied(), cookie).await?;
    if !user.root {
        return Err(Fault(403, "forbidden"));
    }
    if service.live.is_none() || service.control.phase() != Phase::Running {
        return Err(Fault(409, "realm_not_running"));
    }
    let _slot = UPLOADS.try_acquire().map_err(|_| Fault(429, "rate_limited"))?;
    let mut data = vec![0; r.len];
    timeout(Duration::from_secs(20), reader.read_exact(&mut data))
        .await.map_err(|_| Fault::bad())?.map_err(|_| Fault::bad())?;
    Ok(Reply::new(notices::stage(&user, data, mime).await?))
}
async fn asset(
    sock: &mut (impl AsyncWrite + Unpin),
    r: &Request<'_>,
    mime: &str,
    bytes: &[u8],
    tag: &str,
    reuse: bool,
) -> io::Result<()> {
    let lifetime = if r.target == LOGIN_COVER {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=0, must-revalidate"
    };
    let connection = if reuse { "keep-alive" } else { "close" };
    let cache = format!("Cache-Control: {lifetime}\r\nETag: {tag}\r\nConnection: {connection}");
    if r.headers.get("if-none-match").is_some_and(|value| {
        value
            .split(',')
            .map(str::trim)
            .any(|item| item == "*" || item.strip_prefix("W/").unwrap_or(item) == tag)
    }) {
        let head = format!("HTTP/1.1 304 Not Modified\r\n{cache}\r\n\r\n");
        return timeout(Duration::from_secs(3), sock.write_all(head.as_bytes())).await?;
    }
    let head=format!("HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n{cache}\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; frame-ancestors 'none'; form-action 'none'; base-uri 'none'\r\n\r\n",bytes.len());
    timeout(Duration::from_secs(3), async {
        sock.write_all(head.as_bytes()).await?;
        sock.write_all(bytes).await
    })
    .await?
}

pub(in crate::management) async fn client(
    sock: impl AsyncRead + AsyncWrite + Unpin,
    service: &Service,
    endpoint: &Endpoint,
) -> io::Result<()> {
    let mut sock = BufReader::new(sock);
    let mut head = Vec::new();
    let mut remaining = MAX_REQUESTS;
    let output = loop {
        // Keep read-ahead across requests. Limit idle occupancy of management workers.
        if remaining < MAX_REQUESTS
            && !matches!(timeout(Duration::from_secs(2), sock.fill_buf()).await, Ok(Ok(buf)) if !buf.is_empty())
        {
            return timeout(Duration::from_secs(3), sock.get_mut().shutdown()).await?;
        }
        remaining -= 1;
        head.clear();
        let deadline = Instant::now() + Duration::from_secs(4);
        let r = match timeout_at(deadline, receive(&mut sock, &mut head))
            .await
            .map_err(io::Error::other)?
        {
            Ok(input) => input,
            Err(fault) => break Err(fault),
        };
        let origin = match r
            .headers
            .get("host")
            .ok_or_else(Fault::bad)
            .and_then(|host| endpoint.origin(host))
        {
            Ok(origin) => origin,
            Err(fault) => break Err(fault),
        };
        if r.method == "POST" && r.target == NOTICE_UPLOAD {
            break upload(&mut sock, &r, service, endpoint, &origin).await;
        }
        let mut data = vec![0; r.len];
        if timeout_at(deadline, sock.read_exact(&mut data)).await?.is_err() {
            break Err(Fault::bad());
        }
        if r.method == "GET" {
            if let Some((mime, bytes, tag)) = panel::get(r.target) {
                let reuse = r.persistent && remaining > 0;
                asset(sock.get_mut(), &r, mime, bytes, tag, reuse).await?;
                if reuse {
                    continue;
                }
                return timeout(Duration::from_secs(3), sock.get_mut().shutdown()).await?;
            }
        }
        break route(&r, &data, service, endpoint, &origin).await;
    };
    let sock = sock.get_mut();
    let mut etag = String::new();
    let mut transition_after_response = false;
    let (code, body, cookie) = match output {
        Ok(r) => {
            if let Some(image) = r.preview {
                let bytes = image.bytes();
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: private, no-store\r\nX-Content-Type-Options: nosniff\r\nCross-Origin-Resource-Policy: same-origin\r\nReferrer-Policy: no-referrer\r\n\r\n", bytes.len());
                return timeout(Duration::from_secs(10), async {
                    sock.write_all(head.as_bytes()).await?;
                    sock.write_all(bytes).await?;
                    sock.shutdown().await
                }).await?;
            }
            transition_after_response = r.transition_after_response;
            if let Some(tag) = r.etag {
                etag = format!("ETag: {tag}\r\n");
            }
            (
                200,
                if r.wrapped {
                    json!({"apiVersion":VERSION,"ok":true,"result":r.value})
                } else {
                    r.value
                },
                r.cookie,
            )
        }
        Err(Fault(code, e)) => (
            code,
            json!({"apiVersion":VERSION,"ok":false,"error":{"code":e,"message":e}}),
            None,
        ),
    };
    let body = serde_json::to_vec(&body)?;
    let cookie = cookie.map_or_else(String::new, |s| format!("Set-Cookie: {s}\r\n"));
    let reason = match code {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        412 => "Precondition Failed",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        _ => "Service Unavailable",
    };
    let header=format!("HTTP/1.1 {code} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\n{cookie}{etag}Connection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\r\n",body.len());
    let written = timeout(Duration::from_secs(3), async {
        sock.write_all(header.as_bytes()).await?;
        sock.write_all(&body).await?;
        sock.shutdown().await
    })
    .await;
    if transition_after_response {
        service.control.acknowledge()
    }
    written?
}
