//! Optional operator services for mod packets. Nothing is requested from clients.
use crate::{message_ids,network::Peer,wire::Packet};
use std::{collections::HashMap,io,net::SocketAddr,path::Path,time::Duration};
use tokio::{io::{AsyncReadExt,AsyncWriteExt},net::TcpStream,sync::Semaphore,time::timeout};

struct Handler{target:SocketAddr,reply:u32,permits:Semaphore}
#[derive(Default)]
pub struct Mods(HashMap<u32,Handler>);
impl Mods{
    pub(crate) fn conflicts(&self, numbers: &[u32]) -> bool {
        self.0.iter().any(|(request, handler)| numbers.contains(request) || numbers.contains(&handler.reply))
    }
    pub fn load(path:Option<&Path>)->anyhow::Result<Self>{
        let mut handlers=Self::default();
        let Some(path)=path else{return Ok(handlers)};
        let manifest:serde_json::Value=serde_json::from_slice(&std::fs::read(path)?)?;
        for row in manifest.as_array().ok_or_else(||anyhow::anyhow!("expected an array of mod handlers"))?{
            let number=|k:&str|row[k].as_u64().and_then(|n|u32::try_from(n).ok()).ok_or_else(||anyhow::anyhow!("invalid mod {k}"));
            let id=number("request")?;let reply=number("response")?;
            let target:SocketAddr=row["listen"].as_str().ok_or_else(||anyhow::anyhow!("missing mod endpoint"))?.parse()?;
            anyhow::ensure!(id>0 && reply>0 && !message_ids::is_builtin(id) && !message_ids::is_builtin(reply),"mod id collides with native protocol");
            anyhow::ensure!(target.ip().is_loopback(),"local mod service expected");
            anyhow::ensure!(handlers.0.insert(id,Handler{target,reply,permits:Semaphore::new(16)}).is_none(),"duplicate mod handler {id}");
        }
        Ok(handlers)
    }
    pub async fn handle(&self,peer:&Peer,packet:&Packet)->io::Result<bool>{
        let Some(handler)=self.0.get(&packet.msg_id) else{return Ok(false)};
        // A slow mod can occupy only this handler's own slots. The game's workers stay free.
        let Ok(_permit)=handler.permits.try_acquire() else{return Ok(true)};
        let result=timeout(Duration::from_secs(2),async{
            let mut conn=TcpStream::connect(handler.target).await?;
            for n in [peer.player.uid,packet.msg_id,packet.packet_id,packet.body.len() as u32]{conn.write_u32(n).await?}
            conn.write_all(&packet.body).await?;
            let n=conn.read_u32().await? as usize;
            if n>crate::wire::MAX_BODY{return Err(io::ErrorKind::InvalidData.into())}
            let mut bytes=vec![0;n];conn.read_exact(&mut bytes).await?;
            Ok::<_,io::Error>(bytes)
        }).await;
        if let Ok(Ok(body))=result{peer.send(handler.reply,packet.packet_id,body.into())?;}
        Ok(true)
    }
}
