//! Keep the foreground task alive across *operator-requested* game stops.
//! A new worker owns all live sockets together, all of its OnceLocks and the
//! complete PostgreSQL generation. No detached launcher, shell or control port.
use crate::{
    management::{
        self,
        lifecycle::{Control, Phase},
    },
    shutdown_signal,
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    env,
    io::{Read, Write},
    path::Path,
    process::{ExitStatus, Stdio},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
    sync::{oneshot, watch},
    task::JoinHandle,
};

// Only the worker returns this code, after draining all listeners and tasks.
pub(crate) const STANDBY: i32 = 73;
const ROLE: &str = "_OFSF_REALM_WORKER";
const READY: &[u8] = b"ofsf:handoff-management-v1\n";

pub(crate) fn is_worker() -> bool {
    env::var_os(ROLE).is_some()
}

pub(crate) struct Handoff(oneshot::Receiver<()>);

impl Handoff {
    pub(crate) async fn take_over(self) -> Result<()> {
        // The host retains its authenticated standby panel until the new
        // generation has loaded its resources and bound its player sockets.
        std::io::stdout().write_all(READY)?;
        std::io::stdout().flush()?;
        self.0.await.context("host cancelled management handoff")
    }
}

pub(crate) fn watch_host(control: Arc<Control>) -> Result<Option<Handoff>> {
    let restart = match env::var(ROLE)?.as_str() {
        "initial" => false,
        "restart" => true,
        _ => bail!("invalid realm worker role"),
    };
    let (tx, rx) = oneshot::channel();
    // Plain OS thread: a blocking stdin read must never keep the Tokio runtime
    // alive at shutdown. EOF also reaches the worker if its host is killed.
    std::thread::Builder::new()
        .name("ofsf-host-watch".into())
        .spawn(move || {
            let mut input = std::io::stdin().lock();
            let mut byte = [0];
            if restart {
                if input.read_exact(&mut byte).is_err() || byte != [1] {
                    control.exit();
                    return;
                }
                let _ = tx.send(());
            }
            let _ = input.read_exact(&mut byte);
            control.exit();
        })?;
    Ok(restart.then_some(Handoff(rx)))
}

struct Worker {
    process: Child,
    input: Option<ChildStdin>,
    log: Option<JoinHandle<()>>,
}

impl Worker {
    fn spawn(exe: &Path, restart: bool) -> Result<Self> {
        // The same immutable argv, current directory and inherited environment
        // are reused. No HTTP field can select a program, path or command line.
        let mut command = Command::new(exe);
        command
            .args(env::args_os().skip(1))
            .env(ROLE, if restart { "restart" } else { "initial" })
            .stdin(Stdio::piped())
            .stderr(Stdio::inherit());
        if restart {
            command.stdout(Stdio::piped());
        }
        let mut process = command.spawn().context("launch realm worker")?;
        let input = process.stdin.take();
        Ok(Self {
            process,
            input,
            log: None,
        })
    }

    async fn prepared(&mut self) -> Result<()> {
        let mut output = BufReader::new(
            self.process
                .stdout
                .take()
                .context("missing worker output")?,
        );
        let mut line = Vec::new();
        loop {
            line.clear();
            ensure!(
                output.read_until(b'\n', &mut line).await? != 0,
                "worker exited during startup"
            );
            if line == READY {
                break;
            }
            std::io::stdout().write_all(&line)?;
        }
        // Keep the scheduled task's stdout redirection, including any buffered
        // bytes. The marker is the only line reserved for this private pipe.
        self.log = Some(tokio::spawn(async move {
            loop {
                line.clear();
                match output.read_until(b'\n', &mut line).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let _ = std::io::stdout().write_all(&line);
                    }
                }
            }
        }));
        Ok(())
    }

    async fn wait(&mut self) -> Result<ExitStatus> {
        let status = self.process.wait().await?;
        if let Some(log) = self.log.take() {
            let _ = log.await;
        }
        Ok(status)
    }

    async fn cancel_start(mut self) -> Result<()> {
        // This path is only legal before sending the handoff byte. No player
        // has been admitted and no READY marker has been published.
        self.input.take();
        match tokio::time::timeout(Duration::from_secs(10), self.wait()).await {
            Ok(result) => {
                result?;
            }
            Err(_) => self.process.kill().await?,
        }
        Ok(())
    }
}

async fn next_worker(exe: &Path, control: Arc<Control>) -> Result<Option<Worker>> {
    loop {
        control.wait().await;
        if control.phase() == Phase::Exiting {
            return Ok(None);
        }
        let mut worker = match Worker::spawn(exe, true) {
            Ok(worker) => worker,
            Err(error) => {
                eprintln!("Realm start failed: {error:#}");
                control.failed();
                continue;
            }
        };
        let ready = tokio::select! {
            _ = control.wait() => false,
            result = tokio::time::timeout(Duration::from_secs(180), worker.prepared()) =>
                matches!(result, Ok(Ok(()))),
        };
        if ready {
            return Ok(Some(worker));
        }
        worker.cancel_start().await?;
        if control.phase() == Phase::Exiting {
            return Ok(None);
        }
        eprintln!("Realm startup failed or timed out before management handoff");
        control.failed();
    }
}

async fn idle(exe: &Path, panel: &management::Bindings, phase: Phase) -> Result<Option<Worker>> {
    let control = Control::new(phase);
    let (stop, watch) = watch::channel(false);
    let listener = panel.standby(control.clone(), watch);
    let next = next_worker(exe, control.clone());
    tokio::pin!(listener, next);
    let worker = tokio::select! {
        result = &mut listener => {
            control.exit();
            if let Some(worker) = next.await? { worker.cancel_start().await?; }
            result?;
            bail!("standby manager stopped unexpectedly")
        },
        signal = shutdown_signal() => {
            control.exit();
            signal?;
            next.await?
        },
        result = &mut next => result?,
    };
    stop.send_replace(true);
    listener.await?;
    if control.phase() == Phase::Exiting {
        if let Some(worker) = worker {
            worker.cancel_start().await?;
        }
        return Ok(None);
    }
    Ok(worker)
}

pub(crate) async fn host(panel: management::Bindings) -> Result<()> {
    let exe = env::current_exe().context("resolve realm executable")?;
    let mut worker = Worker::spawn(&exe, false)?;
    let mut first = true;
    loop {
        let status = tokio::select! {
            status = worker.wait() => status?,
            signal = shutdown_signal() => {
                worker.input.take();
                worker.wait().await?;
                signal?;
                return Ok(());
            },
        };
        if status.success() {
            return Ok(());
        }
        let mut phase = if status.code() == Some(STANDBY) {
            Phase::Standby
        } else if first {
            bail!("realm worker exited with {status}")
        } else {
            Phase::StartFailed
        };
        first = false;
        loop {
            let Some(mut next) = idle(&exe, &panel, phase).await? else {
                return Ok(());
            };
            let pipe = next.input.as_mut().context("missing host pipe")?;
            if pipe.write_all(&[1]).await.is_ok() {
                worker = next;
                break;
            }
            next.cancel_start().await?;
            phase = Phase::StartFailed;
        }
    }
}
