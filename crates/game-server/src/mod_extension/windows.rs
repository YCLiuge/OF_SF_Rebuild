use super::*;
use crate::runtime::Runtime;
use std::{
    mem::size_of,
    os::windows::io::{FromRawHandle, OwnedHandle, RawHandle},
    ptr::{null_mut, NonNull},
    sync::Arc,
};
use tokio::{
    net::windows::named_pipe::{NamedPipeServer, ServerOptions},
    sync::watch,
};
use windows_sys::Win32::{
    Foundation::{LocalFree, HANDLE, NO_ERROR},
    Security::{
        Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW,
            GetSecurityInfo, SetEntriesInAclW, SetSecurityInfo, EXPLICIT_ACCESS_W, GRANT_ACCESS,
            SE_KERNEL_OBJECT, TRUSTEE_IS_SID, TRUSTEE_W,
        },
        EqualSid, GetTokenInformation, RevertToSelf, TokenGroups, TokenUser,
        DACL_SECURITY_INFORMATION, SECURITY_ATTRIBUTES, TOKEN_GROUPS, TOKEN_QUERY, TOKEN_USER,
    },
    Storage::FileSystem::{READ_CONTROL, WRITE_DAC},
    System::{
        Pipes::ImpersonateNamedPipeClient,
        Threading::{GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken,
            PROCESS_QUERY_LIMITED_INFORMATION},
    },
};

struct LocalMemory(NonNull<std::ffi::c_void>);

impl Drop for LocalMemory {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0.as_ptr());
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn sid(text: &str) -> io::Result<LocalMemory> {
    let text = wide(text);
    let mut raw = null_mut();
    if unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut raw) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(LocalMemory(NonNull::new(raw).expect("converted SID")))
}

fn result(status: u32) -> io::Result<()> {
    if status == NO_ERROR {
        return Ok(());
    }
    Err(io::Error::from_raw_os_error(status as i32))
}

fn grant_query_right(handle: HANDLE, allowed: &LocalMemory, mask: u32) -> io::Result<()> {
    let mut original = null_mut();
    let mut descriptor = null_mut();
    result(unsafe { GetSecurityInfo(
        handle, SE_KERNEL_OBJECT, DACL_SECURITY_INFORMATION,
        null_mut(), null_mut(), &mut original, null_mut(), &mut descriptor,
    ) })?;
    let _descriptor = LocalMemory(NonNull::new(descriptor).expect("kernel security descriptor"));
    if original.is_null() {
        return Err(io::Error::other("expected private process and token access lists"));
    }
    let trustee = TRUSTEE_W {
        TrusteeForm: TRUSTEE_IS_SID,
        ptstrName: allowed.0.as_ptr().cast(),
        ..Default::default()
    };
    let access = EXPLICIT_ACCESS_W { grfAccessPermissions: mask, grfAccessMode: GRANT_ACCESS,
        Trustee: trustee, ..Default::default() };
    let mut updated = null_mut();
    result(unsafe { SetEntriesInAclW(1, &access, original, &mut updated) })?;
    let updated = LocalMemory(NonNull::new(updated.cast()).expect("kernel access list"));
    result(unsafe { SetSecurityInfo(
        handle, SE_KERNEL_OBJECT, DACL_SECURITY_INFORMATION, null_mut(), null_mut(),
        updated.0.as_ptr().cast(), null_mut(),
    ) })
}

// An unrestricted Task Scheduler principal can restrict the process and token
// DACLs to its task SID. Give only this approved pipe peer the two rights it
// needs to confirm the server's process and token identity.
fn grant_identity_lookup(service_sid: &str) -> io::Result<()> {
    let allowed = sid(service_sid)?;
    let process = unsafe { GetCurrentProcess() };
    let mut token = null_mut();
    if unsafe { OpenProcessToken(process, READ_CONTROL | WRITE_DAC, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _token = unsafe { OwnedHandle::from_raw_handle(token) };
    grant_query_right(token, &allowed, TOKEN_QUERY)?;
    grant_query_right(process, &allowed, PROCESS_QUERY_LIMITED_INFORMATION)
}

fn create(config: &Config, first: bool) -> io::Result<NamedPipeServer> {
    // The only clients permitted by the DACL are the configured dedicated
    // service SID and SYSTEM. The latter still must pass the token check.
    let sddl = wide(&format!(
        "D:P(A;;GA;;;SY)(A;;GA;;;OW)(A;;GRGW;;;{})",
        config.service_sid
    ));
    let mut raw = null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), 1, &mut raw, null_mut())
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let descriptor = LocalMemory(NonNull::new(raw).expect("converted descriptor"));
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0.as_ptr(),
        bInheritHandle: 0,
    };
    // One accepted session and one listening instance keep the pipe name bound
    // to the game process between connections.
    unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .max_instances(2)
            .in_buffer_size(64 * 1024)
            .out_buffer_size(256 * 1024)
            .create_with_security_attributes_raw(
                &config.pipe,
                (&mut attributes as *mut SECURITY_ATTRIBUTES).cast(),
            )
    }
}

struct Impersonation;

impl Drop for Impersonation {
    fn drop(&mut self) {
        if unsafe { RevertToSelf() } == 0 {
            // A thread that cannot restore its service token cannot safely
            // return to the game's async scheduler.
            std::process::abort();
        }
    }
}

fn token_data(handle: HANDLE, info: i32) -> io::Result<Vec<usize>> {
    let mut size = 0;
    unsafe {
        GetTokenInformation(handle, info, null_mut(), 0, &mut size);
    }
    if size == 0 || size > 1024 * 1024 {
        return Err(io::Error::last_os_error());
    }
    let mut data = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
    if unsafe { GetTokenInformation(handle, info, data.as_mut_ptr().cast(), size, &mut size) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(data)
}

fn authorize(handle: RawHandle, expected: &str) -> io::Result<()> {
    let expected = sid(expected)?;
    // The first frame has already been read. The impersonation token belongs
    // to the actual pipe client. This function never crosses an await point.
    if unsafe { ImpersonateNamedPipeClient(handle) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let impersonation = Impersonation;
    let mut token = null_mut();
    if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _token = unsafe { OwnedHandle::from_raw_handle(token) };
    drop(impersonation);
    let user = token_data(token, TokenUser)?;
    let user = unsafe { &*user.as_ptr().cast::<TOKEN_USER>() };
    if unsafe { EqualSid(user.User.Sid, expected.0.as_ptr()) } != 0 {
        return Ok(());
    }
    // An SCM per-service SID can also be an enabled token group, such as when
    // a service runs alongside other services under a built-in account.
    let groups = token_data(token, TokenGroups)?;
    let count = unsafe { *groups.as_ptr().cast::<u32>() } as usize;
    if count != 0 {
        const ENABLED: u32 = 0x4;
        const DENY_ONLY: u32 = 0x10;
        let offset = std::mem::offset_of!(TOKEN_GROUPS, Groups);
        let group_size = size_of::<windows_sys::Win32::Security::SID_AND_ATTRIBUTES>();
        if count > (groups.len() * size_of::<usize>()).saturating_sub(offset) / group_size {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let groups = unsafe {
            std::slice::from_raw_parts(
                groups
                    .as_ptr()
                    .cast::<u8>()
                    .add(offset)
                    .cast::<windows_sys::Win32::Security::SID_AND_ATTRIBUTES>(),
                count,
            )
        };
        if groups.iter().any(|g| {
            g.Attributes & (ENABLED | DENY_ONLY) == ENABLED
                && unsafe { EqualSid(g.Sid, expected.0.as_ptr()) } != 0
        }) {
            return Ok(());
        }
    }
    Err(io::ErrorKind::PermissionDenied.into())
}

pub(super) async fn run(runtime: Arc<Runtime>, mut stop: watch::Receiver<bool>) {
    let Some(service) = &runtime.mod_extension else {
        return;
    };
    if let Err(error) = grant_identity_lookup(&service.config.service_sid) {
        eprintln!("Mod extension disabled: cannot allow the configured SID to verify pipe server identity: {error}");
        return;
    }
    loop {
        let first = match create(&service.config, true) {
            Ok(first) => first,
            Err(e) => {
                eprintln!("Mod extension pipe unavailable: {e}");
                tokio::select! {
                    _ = stop.changed() => return,
                    _ = tokio::time::sleep(Duration::from_secs(10)) => continue,
                }
            }
        };
        service.listening.store(true, Ordering::Release);
        if let Err(e) = accept(runtime.clone(), first, stop.clone()).await {
            eprintln!("Mod extension pipe listener interrupted: {e}");
        }
        service.listening.store(false, Ordering::Release);
        if *stop.borrow() {
            return;
        }
    }
}

async fn accept(
    runtime: Arc<Runtime>,
    mut pipe: NamedPipeServer,
    mut stop: watch::Receiver<bool>,
) -> io::Result<()> {
    let config = &runtime.mod_extension.as_ref().expect("configured").config;
    loop {
        tokio::select! {
            _ = stop.changed() => return Ok(()),
            r = pipe.connect() => r?,
        }
        let next = create(config, false)?;
        let sid = config.service_sid.as_str();
        let session_stop = stop.clone();
        tokio::select! {
            _ = stop.changed() => return Ok(()),
            result = session::run(runtime.clone(), pipe, |handle| authorize(handle, sid), session_stop) => {
                if let Err(e) = result {
                    eprintln!("Mod extension connection ended ({:?})", e.kind());
                }
            }
        }
        pipe = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::windows::named_pipe::ClientOptions,
    };
    use windows_sys::Win32::{
        Security::Authorization::ConvertSidToStringSidW,
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    #[tokio::test]
    async fn named_pipe_checks_windows_identity_before_welcome() -> anyhow::Result<()> {
        let sid = current_user_sid()?;
        let config = Config {
            realm: "test".into(),
            module: "test".into(),
            allowed: 0,
            pipe: format!(r"\\.\pipe\ofsf-ext-test-{:032x}", rand::random::<u128>()),
            service_sid: sid.clone(),
        };
        let mut server = create(&config, true)?;
        let mut client = ClientOptions::new().open(&config.pipe)?;
        server.connect().await?;
        client.write_all(&[42]).await?;
        assert_eq!(server.read_u8().await?, 42);
        authorize(server.as_raw_handle(), &sid)?;
        assert_eq!(
            authorize(
                server.as_raw_handle(),
                "S-1-5-80-378034518-781541463-978772236-123438251-914695554"
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::PermissionDenied
        );
        let _listening = create(&config, false)?;
        Ok(())
    }

    fn current_user_sid() -> io::Result<String> {
        let mut token = null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let _token = unsafe { OwnedHandle::from_raw_handle(token) };
        let user = token_data(token, TokenUser)?;
        let user = unsafe { &*user.as_ptr().cast::<TOKEN_USER>() };
        let mut raw = null_mut();
        if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut raw) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let _sid = LocalMemory(NonNull::new(raw.cast()).expect("sid returned"));
        let len = (0..)
            .find(|&i| unsafe { *raw.add(i) } == 0)
            .expect("terminated SID");
        String::from_utf16(unsafe { std::slice::from_raw_parts(raw, len) })
            .map_err(io::Error::other)
    }
}
