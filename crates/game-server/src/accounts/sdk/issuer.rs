//! National issuer transport for non-Windows installations, using the local CA bundle.
use super::{ISSUER, PATH};
use std::{
    io::{self, BufReader},
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
};
use tokio_rustls::{
    rustls::{pki_types::ServerName, ClientConfig, RootCertStore},
    TlsConnector,
};
fn tls() -> Option<Arc<ClientConfig>> {
    static TLS: OnceLock<Option<Arc<ClientConfig>>> = OnceLock::new();
    TLS.get_or_init(|| {
        let mut certificates = RootCertStore::empty();
        for path in std::env::var_os("SSL_CERT_FILE")
            .map(std::path::PathBuf::from)
            .into_iter()
            .chain(
                [
                    "/etc/ssl/certs/ca-certificates.crt",
                    "/etc/pki/tls/certs/ca-bundle.crt",
                    "/etc/ssl/cert.pem",
                ]
                .into_iter()
                .map(std::path::PathBuf::from),
            )
        {
            if let Ok(file) = std::fs::File::open(path) {
                let mut r = BufReader::new(file);
                certificates.add_parsable_certificates(rustls_pemfile::certs(&mut r).flatten());
                if !certificates.is_empty() {
                    break;
                }
            }
        }
        if certificates.is_empty() {
            return None;
        }
        Some(Arc::new(
            ClientConfig::builder()
                .with_root_certificates(certificates)
                .with_no_client_auth(),
        ))
    })
    .clone()
}
pub(super) fn verified_response(uid: &str, wire: &[u8]) -> Option<bool> {
    let h = wire.windows(4).position(|b| b == b"\r\n\r\n")?;
    if h > 16384 {
        return None;
    }
    let mut lines = std::str::from_utf8(&wire[..h]).ok()?.split("\r\n");
    if lines.next()?.split_whitespace().nth(1) != Some("200") {
        return Some(false);
    }
    let mut length = None;
    let mut chunked = false;
    for line in lines {
        let (k, v) = line.split_once(':')?;
        if k.eq_ignore_ascii_case("content-length") {
            if length.replace(v.trim().parse::<usize>().ok()?).is_some() {
                return None;
            }
        }
        if k.eq_ignore_ascii_case("transfer-encoding") {
            if !v.trim().eq_ignore_ascii_case("chunked") || chunked {
                return None;
            }
            chunked = true;
        }
    }
    let mut data = &wire[h + 4..];
    let mut out = Vec::new();
    if chunked {
        if length.is_some() {
            return None;
        }
        loop {
            let end = data.windows(2).position(|r| r == b"\r\n")?;
            if end > 80 {
                return None;
            }
            let raw = std::str::from_utf8(&data[..end]).ok()?.split(';').next()?;
            let size = usize::from_str_radix(raw, 16).ok()?;
            data = &data[end + 2..];
            if size == 0 {
                if data != b"\r\n" {
                    return None;
                }
                break;
            }
            if size > 8192 - out.len() || data.len() < size + 2 || &data[size..size + 2] != b"\r\n"
            {
                return None;
            }
            out.extend_from_slice(&data[..size]);
            data = &data[size + 2..];
        }
    } else {
        if length.is_some_and(|n| n != data.len()) || data.len() > 8192 {
            return None;
        }
        out.extend_from_slice(data);
    }
    let result: serde_json::Value = serde_json::from_slice(&out).ok()?;
    Some(
        result["status"] == true
            && (result["data"]["uid"].as_str() == Some(uid)
                || result["data"]["uid"]
                    .as_number()
                    .is_some_and(|n| (n.is_u64() || n.is_i64()) && n.to_string() == uid)),
    )
}
/// Exchange one bounded HTTP/1.1 request over the already authenticated TLS stream.
pub(super) async fn exchange<S>(mut stream: S, uid: &str, token: &str) -> io::Result<bool>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("uid", uid)
        .append_pair("token", token)
        .finish();
    let head=format!(
        "POST {PATH} HTTP/1.1\r\nHost: {ISSUER}\r\nAccept: application/json\r\nCache-Control: no-store\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",form.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(form.as_bytes()).await?;
    stream.flush().await?;
    let mut wire = Vec::new();
    if let Err(err) = stream.take(32769).read_to_end(&mut wire).await {
        // A complete Content-Length or final chunk still delimits a reply from a
        // server that closed TCP without first transmitting a TLS close_notify.
        let head = wire
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .and_then(|end| std::str::from_utf8(&wire[..end]).ok());
        let framed = head.is_some_and(|h| {
            h.lines().filter_map(|l| l.split_once(':')).any(|(k, _)| {
                k.eq_ignore_ascii_case("content-length")
                    || k.eq_ignore_ascii_case("transfer-encoding")
            })
        });
        if err.kind() != io::ErrorKind::UnexpectedEof || !framed {
            return Err(err);
        }
    }
    Ok(wire.len() <= 32768 && verified_response(uid, &wire) == Some(true))
}

pub(super) async fn verify(uid: &str, token: &str) -> bool {
    let work = async {
        let config = tls().ok_or_else(|| io::Error::other("no platform CA trust store"))?;
        let stream = TcpStream::connect((ISSUER, 443)).await?;
        let name = ServerName::try_from(ISSUER).expect("fixed issuer");
        let stream = TlsConnector::from(config).connect(name, stream).await?;
        exchange(stream, uid, token).await
    };
    tokio::time::timeout(Duration::from_secs(4), work)
        .await
        .is_ok_and(|r| r.unwrap_or(false))
}
