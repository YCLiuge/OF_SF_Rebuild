use super::{Endpoints, Owner};
use std::{
    ffi::{c_void, OsString},
    net::SocketAddr,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use windows_sys::{
    Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation},
    Win32::{
        Foundation::{CloseHandle, FILETIME, HANDLE},
        NetworkManagement::IpHelper::{GetExtendedTcpTable, TCP_TABLE_OWNER_PID_ALL},
        Networking::WinHttp::*,
        System::Threading::{
            GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, PROCESS_BASIC_INFORMATION,
            PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
};

struct Process(HANDLE);
impl Drop for Process {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
fn process(pid: u32) -> Option<(PathBuf, u32, u64)> {
    // The process handle keeps the PID associated with the same kernel object during all three queries.
    unsafe {
        let handle = Process(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid));
        if handle.0.is_null() {
            return None;
        }
        let mut names = vec![0u16; 32768];
        let mut n = names.len() as u32;
        if QueryFullProcessImageNameW(handle.0, 0, names.as_mut_ptr(), &mut n) == 0 {
            return None;
        }
        let path = PathBuf::from(OsString::from_wide(&names[..n as usize]))
            .canonicalize()
            .ok()?;
        let (mut born, mut end, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        if GetProcessTimes(handle.0, &mut born, &mut end, &mut kernel, &mut user) == 0 {
            return None;
        }
        let mut info = PROCESS_BASIC_INFORMATION::default();
        if NtQueryInformationProcess(
            handle.0,
            ProcessBasicInformation,
            (&mut info as *mut PROCESS_BASIC_INFORMATION).cast(),
            std::mem::size_of_val(&info) as u32,
            null_mut(),
        ) != 0
        {
            return None;
        }
        Some((
            path,
            info.InheritedFromUniqueProcessId.try_into().ok()?,
            (u64::from(born.dwHighDateTime) << 32) | u64::from(born.dwLowDateTime),
        ))
    }
}
fn tcp_owner(socket: Endpoints) -> Option<u32> {
    let (SocketAddr::V4(peer), SocketAddr::V4(local)) = socket else {
        return None;
    };
    if !peer.ip().is_loopback() || !local.ip().is_loopback() {
        return None;
    }
    let mut size = 0u32;
    for _ in 0..4 {
        if size > 16 * 1024 * 1024 {
            return None;
        }
        let mut words = vec![0u32; (size as usize).div_ceil(4)];
        let ptr = if words.is_empty() {
            null_mut()
        } else {
            words.as_mut_ptr().cast()
        };
        // TCP_TABLE_OWNER_PID_ALL with AF_INET contains a DWORD count followed by six DWORDs per row.
        let code = unsafe { GetExtendedTcpTable(ptr, &mut size, 0, 2, TCP_TABLE_OWNER_PID_ALL, 0) };
        if code == 122 {
            continue;
        }
        if code != 0 {
            return None;
        }
        let n = *words.first()? as usize;
        return words
            .get(1..1 + n.checked_mul(6)?)?
            .chunks_exact(6)
            .find(|r| {
                r[0] == 5
                    && r[1] == u32::from_ne_bytes(peer.ip().octets())
                    && u16::from_be(r[2] as u16) == peer.port()
                    && r[3] == u32::from_ne_bytes(local.ip().octets())
                    && u16::from_be(r[4] as u16) == local.port()
                    && r[5] != 0
            })
            .map(|r| r[5]);
    }
    None
}
pub(super) fn child(socket: Endpoints, pid: u32, expected: &Path) -> Option<Owner> {
    let parent = tcp_owner(socket)?;
    let (path, ppid, born) = process(pid)?;
    (path == expected && ppid == parent && process(parent)?.2 < born).then_some(Owner { pid, born })
}
pub(super) fn owner(socket: Endpoints, expected: &Path) -> Option<Owner> {
    let pid = tcp_owner(socket)?;
    let (path, _, born) = process(pid)?;
    (path == expected).then_some(Owner { pid, born })
}
struct Internet(*mut c_void);
impl Drop for Internet {
    fn drop(&mut self) {
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}
impl Internet {
    fn get(v: *mut c_void) -> Option<Self> {
        (!v.is_null()).then_some(Self(v))
    }
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
pub(super) fn channel(uid: &str, token: &str) -> bool {
    fn reply(uid: &str, token: &str) -> Option<serde_json::Value> {
        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("uid", uid)
            .append_pair("token", token)
            .finish();
        // WinHTTP verifies the normal OS trust chain and host. Redirects never carry this private credential onward.
        unsafe {
            let agent = Internet::get(WinHttpOpen(
                wide("OF-SF").as_ptr(),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                null(),
                null(),
                0,
            ))?;
            if WinHttpSetTimeouts(agent.0, 4000, 4000, 4000, 4000) == 0 {
                return None;
            }
            let conn = Internet::get(WinHttpConnect(
                agent.0,
                wide("sdkapi-of.inutan.com").as_ptr(),
                443,
                0,
            ))?;
            let req = Internet::get(WinHttpOpenRequest(
                conn.0,
                wide("POST").as_ptr(),
                wide("/webapi/checkUserInfo").as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            ))?;
            let policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
            if WinHttpSetOption(
                req.0,
                WINHTTP_OPTION_REDIRECT_POLICY,
                (&policy as *const u32).cast(),
                4,
            ) == 0
            {
                return None;
            }
            let heads=wide("Content-Type: application/x-www-form-urlencoded\r\nAccept: application/json\r\nCache-Control: no-store\r\n");
            if WinHttpSendRequest(
                req.0,
                heads.as_ptr(),
                (heads.len() - 1) as u32,
                form.as_ptr().cast(),
                form.len() as u32,
                form.len() as u32,
                0,
            ) == 0
                || WinHttpReceiveResponse(req.0, null_mut()) == 0
            {
                return None;
            }
            let mut status = 0u32;
            let mut size = 4;
            if WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&mut status as *mut u32).cast(),
                &mut size,
                null_mut(),
            ) == 0
                || status != 200
            {
                return None;
            }
            let mut bytes = [0u8; 8193];
            let mut used = 0;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
            while used < bytes.len() && std::time::Instant::now() < deadline {
                let mut n = 0;
                if WinHttpReadData(
                    req.0,
                    bytes[used..].as_mut_ptr().cast(),
                    (bytes.len() - used) as u32,
                    &mut n,
                ) == 0
                {
                    return None;
                }
                if n == 0 {
                    return serde_json::from_slice(&bytes[..used]).ok();
                }
                used += n as usize;
            }
            None
        }
    }
    let Some(v) = reply(uid, token) else {
        return false;
    };
    v["status"] == true
        && (v["data"]["uid"].as_str() == Some(uid)
            ||v["data"]["uid"].as_i64().is_some_and(|n|n.to_string()==uid)
            || v["data"]["uid"]
                .as_u64()
                .is_some_and(|n| n.to_string() == uid))
}
