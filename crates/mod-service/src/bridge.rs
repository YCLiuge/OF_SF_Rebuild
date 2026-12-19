use anyhow::{ensure, Context, Result};
use of_mod_protocol::extension as ipc;
use prost::Message;
use std::{collections::HashMap, io, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{mpsc, oneshot, watch},
    time::{interval, sleep, timeout, Instant, MissedTickBehavior},
};

const PIPE_FRAME: usize = 256 * 1024;
const CALL_LIMIT: usize = 1024;
const TIMEOUT: Duration = Duration::from_secs(8);

#[cfg(test)]
pub(crate) mod fixture;

pub struct Config {
    pub pipe: String,
    pub realm: String,
    pub module: String,
    pub game_sid: String,
    pub game_image: Option<ImagePin>,
}

pub struct ImagePin {
    pub(crate) path: std::path::PathBuf,
    pub(crate) digest: [u8; 32],
}

impl ImagePin {
    pub fn from_environment() -> Result<Option<Self>> {
        let path = std::env::var_os("OFSF_MOD_GAME_EXE");
        let sha256 = std::env::var_os("OFSF_MOD_GAME_SHA256");
        match (path, sha256) {
            (None, None) => Ok(None),
            (Some(path), Some(sha256)) => {
                let sha256 = sha256
                    .to_str()
                    .context("OFSF_MOD_GAME_SHA256 must be ASCII hex")?;
                let mut digest = [0; 32];
                hex::decode_to_slice(sha256, &mut digest)
                    .context("OFSF_MOD_GAME_SHA256 must contain 64 hex digits")?;
                Ok(Some(Self {
                    path: path.into(),
                    digest,
                }))
            }
            _ => anyhow::bail!(
                "OFSF_MOD_GAME_EXE and OFSF_MOD_GAME_SHA256 must be configured together"
            ),
        }
    }
}

#[derive(Clone)]
pub struct Bridge {
    calls: mpsc::Sender<Call>,
}

struct Call {
    body: ipc::client_frame::Body,
    binding: BindingUse,
    reply: oneshot::Sender<ipc::reply::Result>,
    deadline: Instant,
}

pub(crate) type Updates = watch::Receiver<Option<ipc::BindingScopeUpdate>>;
type Publisher = watch::Sender<Option<ipc::BindingScopeUpdate>>;

enum BindingUse {
    Register(Publisher),
    PublicChat,
    RelaySpeech((u64, Updates)),
    PrivateEmoji([(u64, Updates); 2]),
}

impl BindingUse {
    fn current(&self, bindings: &HashMap<u64, Publisher>) -> bool {
        let parties: &[(u64, Updates)] = match self {
            Self::RelaySpeech(sender) => std::slice::from_ref(sender),
            Self::PrivateEmoji(pair) => pair,
            _ => return true,
        };
        // Numeric IDs are local to a pipe connection. The queue survives a
        // reconnect, but the watch channel of each individual binding never does.
        parties.iter().all(|(id, lease)| {
            bindings
                .get(id)
                .is_some_and(|active| active.subscribe().same_channel(lease))
        })
    }
}

impl Bridge {
    pub fn spawn(config: Config) -> Result<Self> {
        ensure!(
            config.pipe.starts_with(r"\\.\pipe\") && config.pipe.len() > 9,
            "OFSF_MOD_PIPE must be local"
        );
        ensure!(
            !config.realm.is_empty() && !config.module.is_empty(),
            "realm and module are required"
        );
        platform::validate_identity(&config)?;
        let (calls, incoming) = mpsc::channel(CALL_LIMIT);
        tokio::spawn(run(Arc::new(config), incoming));
        Ok(Self { calls })
    }

    pub async fn bind(&self, ticket: Vec<u8>) -> Result<(ipc::reply::Result, Updates)> {
        let (updates, watch) = watch::channel(None);
        let result = self
            .request(
                ipc::client_frame::Body::BindRole(ipc::BindRole { ticket }),
                BindingUse::Register(updates),
            )
            .await?;
        Ok((result, watch))
    }

    pub async fn send(&self, send: ipc::SendPublicChat) -> Result<ipc::reply::Result> {
        self.request(
            ipc::client_frame::Body::SendPublicChat(send),
            BindingUse::PublicChat,
        )
        .await
    }

    pub(crate) async fn check_relay_speech(
        &self,
        check: ipc::CheckRelaySpeech,
        sender: &Updates,
    ) -> bool {
        let binding = BindingUse::RelaySpeech((check.binding_id, sender.clone()));
        matches!(
            self.request(ipc::client_frame::Body::CheckRelaySpeech(check), binding)
                .await,
            Ok(ipc::reply::Result::RelaySpeechAllowed(_))
        )
    }

    pub(crate) async fn check_private_emoji(
        &self,
        check: ipc::CheckPrivateEmoji,
        sender: &Updates,
        target: &Updates,
    ) -> bool {
        let parties = [
            (check.sender_binding_id, sender.clone()),
            (check.target_binding_id, target.clone()),
        ];
        matches!(
            self.request(
                ipc::client_frame::Body::CheckPrivateEmoji(check),
                BindingUse::PrivateEmoji(parties),
            )
            .await,
            Ok(ipc::reply::Result::PrivateEmojiAllowed(approval)) if approval.sender_checked
        )
    }

    async fn request(
        &self,
        body: ipc::client_frame::Body,
        binding: BindingUse,
    ) -> Result<ipc::reply::Result> {
        let (reply, result) = oneshot::channel();
        let deadline = Instant::now() + TIMEOUT;
        self.calls
            .try_send(Call {
                body,
                reply,
                deadline,
                binding,
            })
            .context("extension IPC unavailable")?;
        Ok(timeout(TIMEOUT, result).await??)
    }
}

async fn run(config: Arc<Config>, mut calls: mpsc::Receiver<Call>) {
    loop {
        let options = config.clone();
        let connected = tokio::task::spawn_blocking(move || platform::connect(&options)).await;
        if let Ok(Ok(pipe)) = connected {
            let _ = connection(pipe, &config, &mut calls).await;
            if calls.is_closed() {
                return;
            }
        }
        let retry = sleep(Duration::from_secs(1));
        tokio::pin!(retry);
        loop {
            tokio::select! {
                _ = &mut retry => break,
                call = calls.recv() => {
                    if call.is_none() {
                        return;
                    }
                }
            }
        }
    }
}

async fn connection(
    stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    config: &Config,
    calls: &mut mpsc::Receiver<Call>,
) -> Result<()> {
    use ipc::{client_frame::Body, reply::Result as Reply, server_frame::Body as Update};
    let (mut reader, mut writer) = tokio::io::split(stream);
    transmit(
        &mut writer,
        1,
        Body::Hello(ipc::Hello {
            major_version: 1,
            expected_realm_id: config.realm.clone(),
        }),
    )
    .await?;
    let response = timeout(TIMEOUT, receive(&mut reader)).await??;
    let Some(Update::Reply(ipc::Reply {
        request_id: 1,
        result: Some(Reply::Welcome(welcome)),
    })) = response.body
    else {
        anyhow::bail!("extension IPC did not accept v1");
    };
    ensure!(
        welcome.major_version == 1
            && welcome.realm_id == config.realm
            && welcome.module_id == config.module
            && welcome
                .allowed
                .contains(&(ipc::Capability::RoleBind as i32))
            && welcome
                .allowed
                .contains(&(ipc::Capability::ChatPublicSend as i32)),
        "extension IPC principal or capabilities do not match"
    );
    let (updates, mut incoming) = mpsc::channel(256);
    let reader = Abort(tokio::spawn(async move {
        while let Ok(frame) = receive(&mut reader).await {
            if updates.send(frame).await.is_err() {
                break;
            }
        }
    }));
    let _reader = reader;
    let mut pending: HashMap<u64, Call> = HashMap::new();
    let mut bindings: HashMap<u64, Publisher> = HashMap::new();
    let mut next = 1;
    let mut clock = interval(Duration::from_secs(5));
    clock.set_missed_tick_behavior(MissedTickBehavior::Delay);
    clock.tick().await;
    let mut pong: Option<(u64, Instant)> = None;
    loop {
        tokio::select! {
            _ = clock.tick() => {
                let now = Instant::now();
                pending.retain(|_, call| call.deadline > now && !call.reply.is_closed());
                bindings.retain(|_, updates| updates.receiver_count() > 0);
                if let Some((_, deadline)) = pong {
                    ensure!(now < deadline, "extension IPC heartbeat expired");
                } else {
                    next += 1;
                    transmit(&mut writer, next, Body::Ping(ipc::Ping {})).await?;
                    pong = Some((next, now + TIMEOUT));
                }
            }
            call = calls.recv() => {
                let Some(mut call) = call else { return Ok(()); };
                if call.deadline <= Instant::now() || call.reply.is_closed() || pending.len() >= CALL_LIMIT
                    || !call.binding.current(&bindings) {
                    continue;
                }
                next += 1;
                let body = std::mem::replace(&mut call.body, Body::Ping(ipc::Ping {}));
                transmit(&mut writer, next, body).await?;
                pending.insert(next, call);
            }
            response = incoming.recv() => match response.context("extension IPC disconnected")?.body {
                Some(Update::Reply(reply)) => {
                    if pong.is_some_and(|(id, _)| id == reply.request_id) {
                        ensure!(matches!(reply.result, Some(Reply::Pong(_))), "extension IPC heartbeat failed");
                        pong = None;
                        continue;
                    }
                    let Some(call) = pending.remove(&reply.request_id) else {
                        continue;
                    };
                    if !call.binding.current(&bindings) {
                        continue;
                    }
                    if let Some(result) = reply.result {
                        if let (BindingUse::Register(updates), Reply::RoleBinding(binding)) = (call.binding, &result) {
                            if updates.receiver_count() > 0 {
                                bindings.insert(binding.binding_id, updates);
                            }
                        }
                        let _ = call.reply.send(result);
                    }
                }
                Some(Update::BindingScopeUpdate(update)) => {
                    if update.ended.is_some() {
                        if let Some(updates) = bindings.remove(&update.binding_id) {
                            let _ = updates.send(Some(update));
                        }
                    } else if let Some(updates) = bindings.get(&update.binding_id) {
                        let _ = updates.send(Some(update));
                    }
                }
                _ => (),
            }
        }
    }
}

struct Abort<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for Abort<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn transmit(
    writer: &mut (impl AsyncWrite + Unpin),
    id: u64,
    body: ipc::client_frame::Body,
) -> Result<()> {
    let bytes = ipc::ClientFrame {
        request_id: id,
        body: Some(body),
    }
    .encode_to_vec();
    ensure!(
        bytes.len() <= PIPE_FRAME,
        "extension IPC frame exceeds limit"
    );
    timeout(TIMEOUT, async {
        writer.write_u32(bytes.len() as u32).await?;
        writer.write_all(&bytes).await
    })
    .await??;
    Ok(())
}

async fn receive(reader: &mut (impl AsyncRead + Unpin)) -> Result<ipc::ServerFrame> {
    let size = reader.read_u32().await? as usize;
    ensure!(
        (1..=PIPE_FRAME).contains(&size),
        "invalid extension IPC frame length"
    );
    let mut bytes = vec![0; size];
    reader.read_exact(&mut bytes).await?;
    Ok(ipc::ServerFrame::decode(bytes.as_slice())?)
}

#[cfg(windows)]
mod platform {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::{
        ffi::{c_void, OsString},
        fs::OpenOptions,
        os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle},
        path::{Component, Path, PathBuf, Prefix},
        ptr,
    };
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, LocalFree, HANDLE},
        Security::{
            Authorization::ConvertStringSidToSidW, EqualSid, GetTokenInformation, TokenGroups,
            TokenUser, SID_AND_ATTRIBUTES, TOKEN_GROUPS, TOKEN_QUERY, TOKEN_USER,
        },
        Storage::FileSystem::{
            GetFinalPathNameByHandleW, FILE_FLAG_SEQUENTIAL_SCAN, FILE_SHARE_READ,
        },
        System::{
            Pipes::GetNamedPipeServerProcessId,
            Threading::{
                OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
                PROCESS_QUERY_LIMITED_INFORMATION,
            },
        },
    };

    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    struct Sid(*mut c_void);

    impl Sid {
        fn parse(text: &str) -> Result<Self> {
            let mut address = ptr::null_mut();
            let text: Vec<_> = text.encode_utf16().chain([0]).collect();
            ensure!(
                unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut address) } != 0,
                "invalid game service SID"
            );
            Ok(Self(address))
        }
    }

    impl Drop for Sid {
        fn drop(&mut self) {
            unsafe { LocalFree(self.0) };
        }
    }

    pub(super) fn validate_identity(config: &Config) -> Result<()> {
        let configured = Sid::parse(&config.game_sid)?;
        for builtin in ["S-1-5-18", "S-1-5-19", "S-1-5-20"] {
            let builtin = Sid::parse(builtin)?;
            ensure!(
                unsafe { EqualSid(configured.0, builtin.0) } == 0 || config.game_image.is_some(),
                "shared game service accounts require OFSF_MOD_GAME_EXE and OFSF_MOD_GAME_SHA256"
            );
        }
        if let Some(image) = &config.game_image {
            ensure!(
                image.path.is_absolute()
                    && matches!(image.path.components().next(),
                        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))),
                "OFSF_MOD_GAME_EXE must be an absolute path on a local drive"
            );
        }
        Ok(())
    }

    pub(super) fn connect(config: &Config) -> Result<NamedPipeClient> {
        let pipe = ClientOptions::new()
            .security_qos_flags(windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION)
            .open(&config.pipe)?;
        let expected = Sid::parse(&config.game_sid)?;
        let mut pid = 0;
        ensure!(
            unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) } != 0,
            "cannot identify extension IPC server process"
        );
        let process = Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) });
        ensure!(
            !process.0.is_null(),
            "cannot open extension IPC server identity"
        );
        let mut token = ptr::null_mut();
        if unsafe { OpenProcessToken(process.0, TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error()).context("query extension IPC server token");
        }
        let token = Handle(token);
        authorize_token(token.0, &expected)?;
        if let Some(pin) = &config.game_image {
            verify_image(process.0, pin)?;
        }
        Ok(pipe)
    }

    fn authorize_token(token: HANDLE, expected: &Sid) -> Result<()> {
        let user = token_data(token, TokenUser)?;
        ensure!(
            user.len() * std::mem::size_of::<usize>() >= std::mem::size_of::<TOKEN_USER>(),
            "incomplete extension IPC process token"
        );
        let user = unsafe { &*user.as_ptr().cast::<TOKEN_USER>() };
        if unsafe { EqualSid(expected.0, user.User.Sid) } != 0 {
            return Ok(());
        }
        // SCM and Task Scheduler can install a dedicated enabled token group.
        let groups = token_data(token, TokenGroups)?;
        let count = unsafe { *groups.as_ptr().cast::<u32>() } as usize;
        const OFFSET: usize = std::mem::offset_of!(TOKEN_GROUPS, Groups);
        const ENABLED: u32 = 0x4;
        const DENY_ONLY: u32 = 0x10;
        let available = (groups.len() * std::mem::size_of::<usize>()).saturating_sub(OFFSET);
        ensure!(
            count <= available / std::mem::size_of::<SID_AND_ATTRIBUTES>(),
            "invalid extension IPC process token groups"
        );
        if count > 0 {
            let groups = unsafe {
                std::slice::from_raw_parts(
                    groups
                        .as_ptr()
                        .cast::<u8>()
                        .add(OFFSET)
                        .cast::<SID_AND_ATTRIBUTES>(),
                    count,
                )
            };
            if groups.iter().any(|group| {
                group.Attributes & (ENABLED | DENY_ONLY) == ENABLED
                    && unsafe { EqualSid(expected.0, group.Sid) } != 0
            }) {
                return Ok(());
            }
        }
        anyhow::bail!("extension IPC server SID mismatch");
    }

    fn verify_image(process: HANDLE, pin: &ImagePin) -> Result<()> {
        // Query the same opened process handle used for the SID check.
        let mut buffer = vec![0u16; 32_768];
        let mut len = buffer.len() as u32;
        ensure!(
            unsafe { QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut len) } != 0,
            "cannot query extension IPC server image path"
        );
        let running = PathBuf::from(OsString::from_wide(&buffer[..len as usize]));
        let configured = pin
            .path
            .canonicalize()
            .context("resolve configured game image")?;
        let running = running
            .canonicalize()
            .context("resolve running game image")?;
        ensure!(
            same_path(&running, &configured),
            "extension IPC server image path mismatch"
        );
        let mut file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN)
            .open(&configured)
            .context("open configured game image")?;
        let len = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                0,
            )
        } as usize;
        ensure!(
            len > 0 && len < buffer.len(),
            "cannot resolve opened game image"
        );
        let opened = PathBuf::from(OsString::from_wide(&buffer[..len]));
        ensure!(
            same_path(&opened, &configured),
            "extension IPC server image changed during open"
        );
        let mut digest = Sha256::new();
        io::copy(&mut file, &mut digest).context("hash configured game image")?;
        ensure!(
            <[u8; 32]>::from(digest.finalize()) == pin.digest,
            "extension IPC server image SHA-256 mismatch"
        );
        Ok(())
    }

    fn same_path(left: &Path, right: &Path) -> bool {
        left == right || left.as_os_str().eq_ignore_ascii_case(right.as_os_str())
    }

    fn token_data(token: HANDLE, class: i32) -> Result<Vec<usize>> {
        let mut size = 0;
        unsafe { GetTokenInformation(token, class, ptr::null_mut(), 0, &mut size) };
        ensure!(
            (4..=1024 * 1024).contains(&size),
            "invalid extension IPC process token length"
        );
        let mut storage = vec![0usize; (size as usize).div_ceil(std::mem::size_of::<usize>())];
        ensure!(
            unsafe {
                GetTokenInformation(token, class, storage.as_mut_ptr().cast(), size, &mut size)
            } != 0,
            "cannot inspect extension IPC process token"
        );
        Ok(storage)
    }

    #[cfg(test)]
    #[test]
    fn pin_requires_correct_running_image_and_digest() {
        let path = std::env::current_exe().unwrap();
        let digest = Sha256::digest(std::fs::read(&path).unwrap()).into();
        let mut pin = ImagePin { path, digest };
        let handle = Handle(unsafe {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, std::process::id())
        });
        assert!(!handle.0.is_null());
        verify_image(handle.0, &pin).unwrap();
        pin.digest[0] ^= 1;
        assert!(verify_image(handle.0, &pin)
            .unwrap_err()
            .to_string()
            .contains("SHA-256 mismatch"));
        pin.path.set_file_name("unrelated-image-pin.exe");
        assert!(verify_image(handle.0, &pin).is_err());
    }

    #[cfg(test)]
    #[test]
    fn well_known_accounts_require_an_image_pin() {
        for sid in ["S-1-5-18", "S-1-5-19", "S-1-5-20"] {
            let config = Config {
                pipe: String::new(),
                realm: String::new(),
                module: String::new(),
                game_sid: sid.into(),
                game_image: None,
            };
            assert!(validate_identity(&config)
                .unwrap_err()
                .to_string()
                .contains("shared game service accounts"));
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;

    pub(super) fn validate_identity(_config: &Config) -> Result<()> {
        anyhow::bail!("the managed Mod bridge requires Windows named pipes")
    }

    pub(super) fn connect(_config: &Config) -> io::Result<tokio::io::DuplexStream> {
        Err(io::ErrorKind::Unsupported.into())
    }
}
