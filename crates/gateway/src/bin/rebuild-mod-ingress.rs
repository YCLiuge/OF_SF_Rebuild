use rebuild_gateway::{serve_mod_loopback, StartupError};
use std::net::SocketAddr;
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), StartupError> {
    let mut args = std::env::args().skip(1);
    let address: SocketAddr = match (args.next().as_deref(), args.next(), args.next()) {
        (None, None, None) => "127.0.0.1:19003".parse()?,
        (Some("--listen"), Some(value), None) => value.parse()?,
        _ => return Err("Usage: rebuild-mod-ingress [--listen 127.0.0.1:19003]".into()),
    };
    if !address.ip().is_loopback() {
        return Err("Mod ingress requires a loopback listener".into());
    }
    serve_mod_loopback(TcpListener::bind(address).await?, tokio::signal::ctrl_c()).await?;
    Ok(())
}
