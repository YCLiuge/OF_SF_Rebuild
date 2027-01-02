//! Listener admission and shutdown. A connection owns all subsequent protocol state.
use super::*;

#[cfg(test)]
pub async fn serve<R: GameRuntime>(
    listener: TcpListener,
    runtime: Arc<R>,
    max_connections: usize,
    shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    if max_connections == 0 || max_connections > Semaphore::MAX_PERMITS {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    serve_with_admission(
        listener,
        runtime,
        rebuild_gateway::Admission::new(max_connections, 0),
        shutdown,
    )
    .await
}
#[cfg(test)]
pub async fn serve_with_admission<R: GameRuntime>(
    listener: TcpListener,
    runtime: Arc<R>,
    admissions: Arc<rebuild_gateway::Admission>,
    shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    let server = Server::shared(&admissions);
    serve_tcp(listener, runtime, server, admissions, shutdown).await
}

pub(crate) async fn serve_tls<R: GameRuntime>(
    mut reader: rebuild_gateway::GameRead,
    writer: rebuild_gateway::GameWrite,
    runtime: Arc<R>,
    server: Arc<Server>,
    admissions: Arc<rebuild_gateway::Admission>,
    mut shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    let ticket = tokio::select! {
        biased;
        _=stopped(&mut shutdown)=>return Ok(()),
        result=rebuild_gateway::native_ticket(&mut reader)=>result?,
    };
    let Some(_slot) = admissions.game() else {
        FULL_ADMISSIONS.fetch_add(1, Ordering::Relaxed);
        return Ok(());
    };
    connection(
        reader,
        writer,
        Some(ticket),
        None,
        server,
        runtime,
        shutdown,
    )
    .await
}

pub(crate) async fn serve_tcp<R: GameRuntime>(
    listener: TcpListener,
    runtime: Arc<R>,
    server: Arc<Server>,
    admissions: Arc<rebuild_gateway::Admission>,
    mut shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = stopped(&mut shutdown) => break,
            Some(_) = tasks.join_next(), if !tasks.is_empty() => (),
            accepted = listener.accept() => {
                let (socket, _) = accepted?;
                let Some(permit) = admissions.game() else {
                    FULL_ADMISSIONS.fetch_add(1,Ordering::Relaxed);
                    continue;
                };
                let srv = server.clone();
                let rt = runtime.clone();
                let stop = shutdown.clone();
                tasks.spawn(async move {
                    let _permit = permit;
                    if socket.set_nodelay(true).is_ok(){
                        let endpoints=socket.peer_addr().ok().zip(socket.local_addr().ok());
                        let (r,w)=socket.into_split();
                        let _ = connection(BufReader::with_capacity(4096,r),w,None,endpoints,srv,rt,stop).await;
                    }
                });
            }
        }
    }
    drop(listener);
    while tasks.join_next().await.is_some() {}
    Ok(())
}
