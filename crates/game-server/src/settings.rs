//! Resolve process parameters before constructing the asynchronous runtime.
use anyhow::{bail, Context, Result};
use std::{env, net::SocketAddr, num::NonZeroUsize, path::PathBuf};

pub const HELP: &str = "of-game-server [--game ADDRESS] [--http ADDRESS] [--resources DIR] [--workers N|auto] [--connections N] [--pg-connections N]
Public TLS: --tls-listen ADDRESS --cert CERT.pem --key KEY.pem
PostgreSQL connection string: OFSF_DATABASE_URL
Optional scene federation: OF_FEDERATION_CONFIG, federation-check --config FILE [--peers].
Worker preference: --workers, OFSF_WORKER_THREADS, TOKIO_WORKER_THREADS, automatic sizing.
Player provisioning: create-player [--nickname NAME] [--out NEW_FILE] [--resources DIR].
SDK bindings: bind-sdk | unbind-sdk --profile FILE (UID on standard input).
Public Mod catalog: content validate|publish SOURCE (OFSF_CONTENT_CATALOG selects the output).
Offline profile issuance: issue-profile | export-player [--slot SLOT | --nickname NAME] --out NEW_FILE.
Offline fishing maintenance: recover-fishing-level --uid UID [--apply], fishing-rod-proof --source BACKUP --out PROOF, recover-fishing-rods --proof PROOF --before REALM.zip [--apply].
Use --runtime-info to inspect resolved settings without connecting to a database.";

#[derive(Debug)]
pub struct Settings {
    pub game: SocketAddr,
    pub api: SocketAddr,
    pub capacity: Option<usize>,
    pub connections: u32,
    pub resources: PathBuf,
    pub public: Option<SocketAddr>,
    pub cert: Option<PathBuf>,
    pub key: Option<PathBuf>,
    pub workers: Option<String>,
    pub import: bool,
    pub info: bool,
}
impl Settings {
    pub fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
        let mut s = Self {
            game: "127.0.0.1:11033".parse()?,
            api: "127.0.0.1:18881".parse()?,
            capacity: None,
            connections: 32,
            resources: env::var_os("OFSF_RESOURCES")
                .map(PathBuf::from)
                .unwrap_or_else(|| "resources".into()),
            public: None,
            cert: None,
            key: None,
            workers: None,
            import: false,
            info: false,
        };
        while let Some(flag) = args.next() {
            match flag.as_str() {
                "--import-snapshot" => {
                    s.import = true;
                    continue;
                }
                "--runtime-info" => {
                    s.info = true;
                    continue;
                }
                _ => (),
            }
            let v = args
                .next()
                .with_context(|| format!("missing value for {flag}"))?;
            match flag.as_str() {
                "--game" => s.game = v.parse()?,
                "--http" => s.api = v.parse()?,
                "--connections" => s.capacity = Some(v.parse()?),
                "--pg-connections" => s.connections = v.parse()?,
                "--resources" => s.resources = v.into(),
                "--tls-listen" => s.public = Some(v.parse()?),
                "--cert" => s.cert = Some(v.into()),
                "--key" => s.key = Some(v.into()),
                "--workers" => s.workers = Some(v),
                _ => bail!("unknown argument {flag}"),
            }
        }
        Ok(s)
    }
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct Workers {
    pub logical_cpus: usize,
    pub worker_threads: usize,
    pub source: &'static str,
}
impl Workers {
    pub fn configured(cli: Option<&str>) -> Result<Self> {
        let logical = std::thread::available_parallelism()
            .map(NonZeroUsize::get)
            .unwrap_or(1);
        Self::resolve(
            logical,
            cfg!(windows),
            cli,
            env::var("OFSF_WORKER_THREADS").ok().as_deref(),
            env::var("TOKIO_WORKER_THREADS").ok().as_deref(),
        )
    }
    fn resolve(
        logical: usize,
        windows: bool,
        cli: Option<&str>,
        service: Option<&str>,
        tokio: Option<&str>,
    ) -> Result<Self> {
        let (value, source) = [
            (cli, "--workers"),
            (service, "OFSF_WORKER_THREADS"),
            (tokio, "TOKIO_WORKER_THREADS"),
        ]
        .into_iter()
        .find_map(|(value, source)| value.map(|v| (v, source)))
        .unwrap_or(("auto", "auto"));
        // Initial Windows sizing leaves CPU time for OS completions and a co-located
        // database. Only the 20 logical CPU profile has been measured locally.
        let worker_threads = if value.eq_ignore_ascii_case("auto") {
            if windows {
                logical.saturating_mul(2).div_ceil(5).max(1)
            } else {
                logical
            }
        } else {
            value
                .parse::<NonZeroUsize>()
                .with_context(|| format!("{source} expects a positive worker count or auto"))?
                .get()
        };
        Ok(Self {
            logical_cpus: logical,
            worker_threads,
            source,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn worker_configuration_and_source() {
        let choose = |cli, service, tokio| Workers::resolve(56, true, cli, service, tokio);
        assert_eq!(
            choose(Some("28"), Some("16"), Some("12"))
                .unwrap()
                .worker_threads,
            28
        );
        assert_eq!(
            choose(None, Some("56"), Some("0")).unwrap().worker_threads,
            56
        );
        assert_eq!(
            choose(None, None, Some("12")).unwrap().source,
            "TOKIO_WORKER_THREADS"
        );
        assert_eq!(
            choose(Some("auto"), None, Some("1"))
                .unwrap()
                .worker_threads,
            23
        );
        assert_eq!(
            Workers::resolve(20, true, None, None, None)
                .unwrap()
                .worker_threads,
            8
        );
        assert_eq!(
            Workers::resolve(56, false, None, None, None)
                .unwrap()
                .worker_threads,
            56
        );
        assert!(choose(Some("0"), None, None).is_err());
        assert!(choose(None, Some("invalid"), None).is_err());
    }
}
