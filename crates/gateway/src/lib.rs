mod account;
pub use account::IMPORT_PREVIEW_LIMIT;
mod admission;
pub use admission::Admission;
mod game;
pub use game::native_ticket;
mod mod_public;
pub use mod_public::serve_loopback as serve_mod_loopback;
mod transport;

use std::{fs::File, future::Future, io::{self,BufReader as FileReader},net::SocketAddr,path::Path,sync::Arc,time::Duration};
use tokio::{io::{AsyncWriteExt,BufReader},net::{TcpListener,TcpStream},time::timeout};
use tokio_rustls::{rustls::ServerConfig,TlsAcceptor};
pub type StartupError=Box<dyn std::error::Error+Send+Sync>;

pub fn tls(cert: &Path, key: &Path) -> Result<TlsAcceptor, StartupError> {
    let certificates = rustls_pemfile::certs(&mut FileReader::new(File::open(cert)?))
        .collect::<Result<Vec<_>, _>>()?;
    let key = rustls_pemfile::private_key(&mut FileReader::new(File::open(key)?))?
        .ok_or("Missing PEM private key")?;
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certificates, key)?;
    Ok(TlsAcceptor::from(Arc::new(config)))
}

pub type GameRead = BufReader<tokio::io::ReadHalf<tokio_rustls::server::TlsStream<TcpStream>>>;
pub type GameWrite = tokio::io::WriteHalf<tokio_rustls::server::TlsStream<TcpStream>>;

/// A receiver created after shutdown observes the stored value immediately.
async fn until_stop<T>(stop:&mut tokio::sync::watch::Receiver<bool>,work:impl Future<Output=T>)->Option<T>{
    tokio::select!{biased;
        _=stop.wait_for(|stopping|*stopping)=>None,
        result=work=>Some(result),
    }
}

async fn connection<F, Fut>(
    socket: TcpStream,
    peer: SocketAddr,
    acceptor: TlsAcceptor,
    accounts: Arc<account::Accounts>,
    mods: Arc<mod_public::PublicMods>,
    permit: admission::ConnectionSlot,
    game: F,
    mut drain: tokio::sync::watch::Receiver<bool>,
) -> io::Result<()>
where F: FnOnce(GameRead,GameWrite,bool)->Fut, Fut: Future<Output=io::Result<()>> {
    socket.set_nodelay(true)?;
    let Some(stream)=until_stop(&mut drain,timeout(Duration::from_secs(7),acceptor.accept(socket))).await else{return Ok(())};
    let stream=stream??;
    let (read, mut writer) = tokio::io::split(stream);
    let mut reader = BufReader::new(read);
    let Some(route)=until_stop(&mut drain,timeout(Duration::from_secs(7),transport::read_line(&mut reader,8192))).await else{return Ok(())};
    let route=route??;
    let result = if route == b"OF-SF/1 GAME\n" {
        return game(reader, writer, false).await;
    } else if route == b"OF-SF/1 DECK\n" {
        return game(reader, writer, true).await;
    } else if route == b"OF-SF/1 ACCOUNT\n" {
        accounts
            .serve(&mut reader, &mut writer, peer.ip(), None)
            .await
    } else if let Some(request) = mod_public::Request::from_line(&route) {
        // Once classified, Mod connections use separate budgets for the entire request or session.
        drop(permit);
        until_stop(&mut drain, mods.serve(request, &mut reader, &mut writer))
            .await.unwrap_or(Ok(()))
    } else if route.ends_with(b" HTTP/1.1\r\n") || route.ends_with(b" HTTP/1.0\r\n") {
        accounts
            .serve(&mut reader, &mut writer, peer.ip(), Some(route))
            .await
    } else {
        Ok(())
    };
    let _ = timeout(Duration::from_secs(2), writer.shutdown()).await;
    result
}

pub async fn serve(listener:TcpListener,acceptor:TlsAcceptor,http:SocketAddr,game:SocketAddr,key:[u8;32],limit:usize,shutdown:impl Future) -> io::Result<()> {
    serve_with_admission(listener,acceptor,http,game,key,Admission::new(limit,0),shutdown).await
}
pub async fn serve_with_admission(listener:TcpListener,acceptor:TlsAcceptor,http:SocketAddr,game:SocketAddr,key:[u8;32],admissions:Arc<Admission>,shutdown:impl Future) -> io::Result<()> {
    let (stop,closing)=tokio::sync::watch::channel(false);
    serve_with_game(listener,acceptor,http,key,admissions,async move{shutdown.await;stop.send_replace(true);},move |mut read,mut write| {
        let mut closing=closing.clone();
        async move{
        let result=until_stop(&mut closing,game::serve(&mut read,&mut write,game)).await.unwrap_or(Ok(()));
        let _=timeout(Duration::from_secs(2),write.shutdown()).await;
        result
    }}).await
}

/// Dispatch the decoded GAME route directly when the realm owns the public
/// listener. The separate gateway executable supplies its backend TCP bridge.
pub async fn serve_with_game<F, Fut>(listener:TcpListener,acceptor:TlsAcceptor,http:SocketAddr,key:[u8;32],admissions:Arc<Admission>,shutdown:impl Future,game:F) -> io::Result<()>
where F: Fn(GameRead,GameWrite)->Fut + Clone + Send + 'static, Fut:Future<Output=io::Result<()>>+Send+'static {
    serve_with_routes(listener,acceptor,http,key,admissions,shutdown,move |read,write,deck|{
        let game=game.clone();
        async move{if deck {Ok(())} else {game(read,write).await}}
    }).await
}

/// The embedded realm can additionally accept a separately authenticated
/// training lane. Old, standalone gateways never forward it to native TCP.
pub async fn serve_with_routes<F, Fut>(listener:TcpListener,acceptor:TlsAcceptor,http:SocketAddr,key:[u8;32],admissions:Arc<Admission>,shutdown:impl Future,game:F) -> io::Result<()>
where F: Fn(GameRead,GameWrite,bool)->Fut + Clone + Send + 'static, Fut:Future<Output=io::Result<()>>+Send+'static {
    let accounts=Arc::new(account::Accounts::new(http,key,admissions.usage().0));
    let address = listener.local_addr()?;
    let mods = Arc::new(mod_public::PublicMods::configured(&[address.port(), http.port()]));
    println!("Gateway listening on {address}");
    tokio::pin!(shutdown);
    let mut clients = tokio::task::JoinSet::new();
    let (stop,drain)=tokio::sync::watch::channel(false);
    loop {
        let accepted = tokio::select! {
            biased;
            _ = &mut shutdown => break,
            Some(_) = clients.join_next(), if !clients.is_empty() => continue,
            incoming = listener.accept() => incoming,
        };
        let (socket, address) = match accepted {
            Ok(pair) => pair,
            Err(e) => {
                eprintln!("Gateway accept failed: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Some(permit) = admissions.tls() else {
            continue;
        };
        let tls = acceptor.clone();
        let accounts = accounts.clone();
        let mods = mods.clone();
        let game = game.clone();
        let drain=drain.clone();
        clients.spawn(async move {
            let _ = connection(socket, address, tls, accounts, mods, permit, game, drain).await;
        });
    }
    stop.send_replace(true);
    while clients.join_next().await.is_some() {}
    Ok(())
}

#[cfg(test)]
mod shutdown_tests{
    use super::*;
    #[tokio::test]
    async fn stopped_before_or_after_subscription_wins_over_buffered_input(){
        let (stop,old)=tokio::sync::watch::channel(false);
        stop.send_replace(true);
        for mut watch in [old,stop.subscribe()]{
            for _ in 0..10000{
                assert_eq!(until_stop(&mut watch,async{panic!("polled a new handshake after shutdown")}).await,None::<()>);
            }
        }
    }
}
