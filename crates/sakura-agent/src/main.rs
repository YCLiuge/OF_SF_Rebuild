//! Isolated Sakura adapter. No public listener, database, or gameplay dependencies.
mod agent;
mod provider;
#[cfg(test)]
mod tests;
#[cfg(windows)]
mod windows;

#[cfg(not(windows))]
fn main() {
    eprintln!("The production adapter requires Windows WinHTTP and Service Control Manager.");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    use crate::{agent::Agent, provider::Policy, windows::Client};
    use anyhow::{ensure, Context};
    use of_line_control::Mailbox;
    use std::{
        env, fs,
        path::PathBuf,
        time::{Duration, Instant},
    };
    let mut args = env::args_os().skip(1);
    let mode = args.next().context("expected --service or --check")?;
    let dir = PathBuf::from(args.next().context("missing directory")?);
    ensure!(
        dir.is_absolute() && args.next().is_none(),
        "expected absolute directory"
    );
    let open = move || -> anyhow::Result<_> {
        let config: Policy = serde_json::from_slice(&fs::read(dir.join("routes.json"))?)?;
        let client = Client::open(&dir.join("private/credential.dpapi"))?;
        Agent::open(Mailbox::open(dir)?, config, client)
    };
    if mode == "--check" {
        // Staging read only. Never process commands from the inbox.
        let mut worker = open()?;
        worker.refresh()?;
        ensure!(
            !worker.report.provider_error && !worker.report.lines.is_empty(),
            "provider not ready"
        );
        for i in 0..worker.report.lines.len() + 2 {
            worker.sample(i)?;
            std::thread::sleep(Duration::from_millis(850));
        }
        println!(
            "verified={} excluded={} metered={} account={}",
            worker.report.lines.len(),
            worker.report.excluded,
            worker
                .report
                .lines
                .iter()
                .filter(|l| l.traffic_at > 0)
                .count(),
            worker.report.account.is_some()
        );
        return Ok(());
    }
    ensure!(mode == "--service", "unknown mode");
    of_service_host::dispatch("OFSFSakura".into(), move |stop, ready| {
        let mut worker = open()?;
        ready()?;
        let mut refresh = Instant::now();
        let mut meter = refresh;
        let mut slot = 0;
        while !*stop.borrow() {
            worker.serve_command()?;
            if Instant::now() >= refresh {
                worker.refresh()?;
                refresh = Instant::now() + Duration::from_secs(60);
            } else if Instant::now() >= meter {
                worker.sample(slot)?;
                slot += 1;
                let again = slot >= 2 + worker.report.lines.len();
                if again {
                    slot = 0;
                }
                meter = Instant::now() + Duration::from_secs(if again { 240 } else { 2 });
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        Ok(())
    })
}
