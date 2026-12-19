//! One service per Windows process. Workers receive a stop signal and report readiness.
#![cfg(windows)]
use anyhow::{ensure, Context, Result};
use std::{
    ffi::c_void,
    io, ptr,
    sync::{mpsc, Mutex, OnceLock},
    time::Duration,
};
use tokio::sync::watch;
use windows_sys::Win32::{
    Foundation::{ERROR_CALL_NOT_IMPLEMENTED, ERROR_SERVICE_SPECIFIC_ERROR, NO_ERROR},
    System::Services::{
        RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW,
        SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_CONTROL_INTERROGATE,
        SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING,
        SERVICE_STATUS, SERVICE_STATUS_HANDLE, SERVICE_STOPPED, SERVICE_STOP_PENDING,
        SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
    },
};

type Worker = Box<dyn FnOnce(watch::Receiver<bool>, fn() -> Result<()>) -> Result<()> + Send>;

struct Job {
    name: Vec<u16>,
    worker: Worker,
}

struct Service {
    handle: usize,
    status: Mutex<SERVICE_STATUS>,
    stop: watch::Sender<bool>,
}

static JOB: OnceLock<Mutex<Option<Job>>> = OnceLock::new();
static SERVICE: OnceLock<Service> = OnceLock::new();
static RESULT: OnceLock<Result<()>> = OnceLock::new();

pub fn dispatch(
    name: String,
    worker: impl FnOnce(watch::Receiver<bool>, fn() -> Result<()>) -> Result<()> + Send + 'static,
) -> Result<()> {
    ensure!(
        !name.is_empty() && name.len() <= 256 && !name.contains(['/', '\\', '\0']),
        "invalid SCM service name"
    );
    let name: Vec<_> = name.encode_utf16().chain([0]).collect();
    ensure!(
        JOB.set(Mutex::new(Some(Job {
            name: name.clone(),
            worker: Box::new(worker)
        })))
        .is_ok(),
        "SCM dispatch can start only once"
    );
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_ptr().cast_mut(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: ptr::null_mut(),
            lpServiceProc: None,
        },
    ];
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error())
            .context("connect to the Windows Service Control Manager");
    }
    match RESULT.get().context("SCM worker exited without a result")? {
        Ok(()) => Ok(()),
        Err(error) => anyhow::bail!("{error:#}"),
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
    let result = std::panic::catch_unwind(run)
        .unwrap_or_else(|_| Err(anyhow::anyhow!("SCM worker panicked")));
    if let Some(service) = SERVICE.get() {
        let _ = service.transition(SERVICE_STOPPED, if result.is_ok() { 0 } else { 1 });
    }
    let _ = RESULT.set(result);
}

fn run() -> Result<()> {
    let job = JOB
        .get()
        .context("SCM worker was not configured")?
        .lock()
        .unwrap()
        .take()
        .context("SCM worker already started")?;
    let handle =
        unsafe { RegisterServiceCtrlHandlerExW(job.name.as_ptr(), Some(control), ptr::null_mut()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error()).context("register SCM control handler");
    }
    let (stop, receiver) = watch::channel(false);
    let initial = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: SERVICE_START_PENDING,
        dwControlsAccepted: 0,
        dwWin32ExitCode: NO_ERROR,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: 0,
    };
    ensure!(
        SERVICE
            .set(Service {
                handle: handle as usize,
                status: Mutex::new(initial),
                stop
            })
            .is_ok(),
        "SCM status already configured"
    );
    let service = SERVICE.get().expect("service was initialized");
    service.checkpoint()?;
    std::thread::scope(|scope| {
        let (done, ticks) = mpsc::channel::<()>();
        let watchdog = scope.spawn(move || {
            while matches!(
                ticks.recv_timeout(Duration::from_secs(2)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                let _ = service.checkpoint();
            }
        });
        let result = (job.worker)(receiver, ready);
        drop(done);
        let _ = watchdog.join();
        result
    })
}

fn ready() -> Result<()> {
    SERVICE
        .get()
        .context("SCM status unavailable")?
        .transition(SERVICE_RUNNING, 0)
}

unsafe extern "system" fn control(request: u32, _: u32, _: *mut c_void, _: *mut c_void) -> u32 {
    let Some(service) = SERVICE.get() else {
        return ERROR_CALL_NOT_IMPLEMENTED;
    };
    match request {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            let _ = service.transition(SERVICE_STOP_PENDING, 0);
            service.stop.send_replace(true);
            NO_ERROR
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR,
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

impl Service {
    fn report(&self, status: &SERVICE_STATUS) -> Result<()> {
        if unsafe { SetServiceStatus(self.handle as SERVICE_STATUS_HANDLE, status) } == 0 {
            return Err(io::Error::last_os_error()).context("report SCM service status");
        }
        Ok(())
    }

    fn transition(&self, next: u32, failure: u32) -> Result<()> {
        let mut status = self.status.lock().unwrap();
        if status.dwCurrentState == SERVICE_STOPPED
            || (status.dwCurrentState == SERVICE_STOP_PENDING && next != SERVICE_STOPPED)
        {
            return Ok(());
        }
        status.dwCurrentState = next;
        status.dwWin32ExitCode = if failure == 0 {
            NO_ERROR
        } else {
            ERROR_SERVICE_SPECIFIC_ERROR
        };
        status.dwServiceSpecificExitCode = failure;
        status.dwControlsAccepted = if next == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
        } else {
            0
        };
        status.dwCheckPoint = u32::from(next == SERVICE_STOP_PENDING);
        status.dwWaitHint = if next == SERVICE_STOP_PENDING {
            5000
        } else {
            0
        };
        self.report(&status)
    }

    fn checkpoint(&self) -> Result<()> {
        let mut status = self.status.lock().unwrap();
        if matches!(
            status.dwCurrentState,
            SERVICE_START_PENDING | SERVICE_STOP_PENDING
        ) {
            status.dwCheckPoint += 1;
            status.dwWaitHint = 5000;
            self.report(&status)?;
        }
        Ok(())
    }
}
