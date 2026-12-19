use rebuild_gateway::{serve,tls,StartupError};
use rusqlite::{Connection, OpenFlags};
use std::{collections::BTreeMap,net::SocketAddr,path::{Path,PathBuf}};
use tokio::net::TcpListener;
const USAGE: &str = "rebuild-gateway --state DIR --cert CERT.pem --key KEY.pem [--listen 0.0.0.0:18443] [--http 127.0.0.1:18881] [--game 127.0.0.1:11033] [--max-connections 16384]";


struct Settings {
    listen: SocketAddr,
    http: SocketAddr,
    game: SocketAddr,
    state: PathBuf,
    cert: PathBuf,
    key: PathBuf,
    limit: usize,
}

impl Settings {
    fn parse() -> Result<Option<Self>, StartupError> {
        let mut fields = BTreeMap::new();
        let mut args = std::env::args_os().skip(1);
        while let Some(k) = args.next() {
            if k == "--help" || k == "-h" {
                return Ok(None);
            }
            let k = k.into_string().map_err(|_| "Invalid option")?;
            if !matches!(
                k.as_str(),
                "--listen"
                    | "--http"
                    | "--game"
                    | "--state"
                    | "--cert"
                    | "--key"
                    | "--max-connections"
            ) {
                return Err(format!("Unknown option {k}").into());
            }
            let value = args
                .next()
                .ok_or_else(|| format!("Missing value for {k}"))?;
            if fields.insert(k, value).is_some() {
                return Err("Duplicate option".into());
            }
        }
        let mut endpoint = |name, default: &str| -> Result<SocketAddr, StartupError> {
            let address = fields.remove(name).unwrap_or_else(|| default.into());
            Ok(address.to_str().ok_or("Invalid endpoint")?.parse()?)
        };
        let listen = endpoint("--listen", "0.0.0.0:18443")?;
        let http = endpoint("--http", "127.0.0.1:18881")?;
        let game = endpoint("--game", "127.0.0.1:11033")?;
        if !http.ip().is_loopback()
            || !game.ip().is_loopback()
            || http.port() == 0
            || game.port() == 0
            || http == game
            || [http.port(), game.port()].contains(&listen.port())
        {
            return Err("Use separate listener and loopback realm ports".into());
        }
        let state = fields
            .remove("--state")
            .ok_or("--state is required")?
            .into();
        let cert = fields.remove("--cert").ok_or("--cert is required")?.into();
        let key = fields.remove("--key").ok_or("--key is required")?.into();
        let limit: usize = fields
            .remove("--max-connections")
            .unwrap_or_else(|| "16384".into())
            .to_str()
            .ok_or("Invalid connection limit")?
            .parse()?;
        if !(1..=500_000).contains(&limit) {
            return Err("Connection limit must be in 1..500000".into());
        }
        Ok(Some(Self {
            listen,
            http,
            game,
            state,
            cert,
            key,
            limit,
        }))
    }
}

fn peer_key(state: &Path) -> Result<[u8; 32], StartupError> {
    let db = Connection::open_with_flags(
        state.join("identity.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let key: Vec<u8> = db.query_row("SELECT key FROM realm_gateway_key WHERE id=1", [], |row| {
        row.get(0)
    })?;
    key.try_into()
        .map_err(|_| "Invalid realm gateway signing key".into())
}

#[tokio::main]
async fn main()->Result<(),StartupError> {
    let Some(config)=Settings::parse()? else{println!("{USAGE}");return Ok(())};
    let tls=tls(&config.cert,&config.key)?;
    let key=peer_key(&config.state)?;
    let listener=TcpListener::bind(config.listen).await?;
    serve(listener,tls,config.http,config.game,key,config.limit,tokio::signal::ctrl_c()).await?;
    Ok(())
}
