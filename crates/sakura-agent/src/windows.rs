//! All requests use one authenticated provider and the host certificate store.
//! Credentials are loaded by this service only. No transport error includes a body or header.
use crate::provider::{Api, Call};
use anyhow::{ensure, Result};
use serde_json::Value;
use std::{
    ffi::c_void,
    fs,
    path::Path,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Networking::WinHttp::*,
    Security::Cryptography::{CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB},
};

type Raw = *mut c_void;
struct Handle(Raw);
impl Handle {
    fn open(raw: Raw) -> Result<Self> {
        ensure!(!raw.is_null(), "cannot open HTTP handle");
        Ok(Self(raw))
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

// Provisioned on this host. Only the service identity can read private/.
fn load_headers(path: &Path) -> Result<Vec<u16>> {
    let mut data = fs::read(path)?;
    ensure!((1..16384).contains(&data.len()), "invalid credential size");
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // CryptUnprotectData owns the output allocation until LocalFree. Never print its contents.
    unsafe {
        ensure!(
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output
            ) != 0
                && !output.pbData.is_null(),
            "cannot open provider credential"
        );
        let clear = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let result = if (1..2048).contains(&clear.len()) && clear.iter().all(u8::is_ascii_graphic) {
            let mut headers = "Authorization: Bearer ".encode_utf16().collect::<Vec<_>>();
            headers.extend(clear.iter().map(|b| u16::from(*b)));
            headers.extend(wide(
                "\r\nContent-Type: application/json\r\nAccept: application/json\r\n",
            ));
            Ok(headers)
        } else {
            Err(anyhow::anyhow!("invalid provider credential"))
        };
        clear.fill(0);
        LocalFree(output.pbData.cast());
        result
    }
}

pub struct Client {
    connection: Handle,
    _session: Handle,
    headers: Vec<u16>,
}
impl Client {
    pub fn open(path: &Path) -> Result<Self> {
        let headers = load_headers(path)?;
        // Synchronous mode. Buffers live across the calls that borrow them.
        unsafe {
            let session = Handle::open(WinHttpOpen(
                wide("OF-Manager/1").as_ptr(),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                null(),
                null(),
                0,
            ))?;
            ensure!(
                WinHttpSetTimeouts(session.0, 3000, 3000, 3500, 4500) != 0,
                "cannot set timeout"
            );
            let connection = Handle::open(WinHttpConnect(
                session.0,
                wide("api.natfrp.com").as_ptr(),
                443,
                0,
            ))?;
            Ok(Self {
                connection,
                _session: session,
                headers,
            })
        }
    }
}
impl Api for Client {
    fn call(&mut self, call: Call<'_>) -> Result<Value> {
        let (path, body) = call.request();
        let method = if body.is_some() { "POST" } else { "GET" };
        let data = body.as_deref().unwrap_or_default();
        let bytes = data.len() as u32;
        let input = if bytes == 0 {
            null()
        } else {
            data.as_ptr().cast()
        };
        let start = Instant::now();
        let mut out = Vec::new();
        // WinHTTP borrows data only synchronously. Never follow provider redirects or send OS credentials.
        unsafe {
            let request = Handle::open(WinHttpOpenRequest(
                self.connection.0,
                wide(method).as_ptr(),
                wide(&path).as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            ))?;
            let flags = WINHTTP_DISABLE_REDIRECTS
                | WINHTTP_DISABLE_COOKIES
                | WINHTTP_DISABLE_AUTHENTICATION;
            ensure!(
                WinHttpSetOption(
                    request.0,
                    WINHTTP_OPTION_DISABLE_FEATURE,
                    (&flags as *const u32).cast(),
                    4
                ) != 0,
                "cannot set transport policy"
            );
            ensure!(
                WinHttpSendRequest(
                    request.0,
                    self.headers.as_ptr(),
                    (self.headers.len() - 1) as u32,
                    input,
                    bytes,
                    bytes,
                    0
                ) != 0
                    && WinHttpReceiveResponse(request.0, null_mut()) != 0,
                "API unavailable"
            );
            let (mut status, mut count) = (0u32, 4u32);
            ensure!(
                WinHttpQueryHeaders(
                    request.0,
                    WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                    null(),
                    (&mut status as *mut u32).cast(),
                    &mut count,
                    null_mut()
                ) != 0
                    && status == 200,
                "API request rejected"
            );
            let mut buffer = [0u8; 8192];
            loop {
                let mut n = 0u32;
                ensure!(
                    start.elapsed() < Duration::from_secs(15)
                        && WinHttpReadData(
                            request.0,
                            buffer.as_mut_ptr().cast(),
                            buffer.len() as u32,
                            &mut n
                        ) != 0,
                    "incomplete API response"
                );
                if n == 0 {
                    break;
                }
                ensure!(
                    out.len() + n as usize <= 1024 * 1024,
                    "oversized API response"
                );
                out.extend_from_slice(&buffer[..n as usize]);
            }
        }
        let mut value: Value =
            serde_json::from_slice(&out).map_err(|_| anyhow::anyhow!("malformed API response"))?;
        Ok(if let Some(inner) = value.get_mut("data") {
            inner.take()
        } else {
            value
        })
    }
}
