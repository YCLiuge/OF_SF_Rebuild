use std::io;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt,
};
use tokio::net::TcpStream;
use tokio::time::timeout;

pub async fn connect(address: SocketAddr) -> io::Result<TcpStream> {
    let stream = timeout(Duration::from_secs(6), TcpStream::connect(address)).await??;
    stream.set_nodelay(true)?;
    Ok(stream)
}

/// Bound memory before consuming a client-controlled, possibly unterminated line.
pub async fn read_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    limit: usize,
) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let newline = available.iter().position(|&b| b == b'\n');
        let size = newline.map_or(available.len(), |n| n + 1);
        if size > limit - line.len() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
        }
        line.extend_from_slice(&available[..size]);
        reader.consume(size);
        if newline.is_some() {
            return Ok(line);
        }
    }
}

pub async fn transfer<R, W>(reader: &mut R, writer: &mut W, idle: Duration) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buf = vec![0; 8192];
    loop {
        let count = timeout(idle, reader.read(&mut buf)).await??;
        if count == 0 {
            return Ok(());
        }
        timeout(idle, async {
            writer.write_all(&buf[..count]).await?;
            writer.flush().await
        })
        .await??;
    }
}
