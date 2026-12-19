//! Batch independent roles' ordinary settings queries without delaying an idle
//! request. Quota checks, contended keys and derived guides retain their own transaction.
use sqlx::PgPool;
use std::{io,time::Duration};
use tokio::sync::{mpsc,oneshot,Semaphore};

struct Job<T,R>{uid:i64,key:Vec<u8>,value:T,reply:oneshot::Sender<io::Result<R>>}
type Read=Job<(),Option<Vec<u8>>>;
type Write=Job<Vec<u8>,bool>;
pub(super) struct Store{
    readers:Vec<mpsc::Sender<Read>>,
    writers:Vec<mpsc::Sender<Write>>,
    fallback:Semaphore,
}
const BATCH:usize=64;
impl Store{
    pub fn new(pool:&PgPool)->Self{
        let lanes=(pool.options().get_max_connections() as usize/4).clamp(1,8);
        let mut readers=Vec::with_capacity(lanes);let mut writers=Vec::with_capacity(lanes);
        for _ in 0..lanes{
            let (send,recv)=mpsc::channel(128);readers.push(send);tokio::spawn(read_loop(pool.clone(),recv));
            let (send,recv)=mpsc::channel(128);writers.push(send);tokio::spawn(write_loop(pool.clone(),recv));
        }
        Self{readers,writers,fallback:Semaphore::new((pool.options().get_max_connections() as usize/2).max(1))}
    }
    pub async fn read(&self,uid:i64,key:&str)->io::Result<Option<Vec<u8>>>{
        let (reply,wait)=oneshot::channel();
        self.readers[uid as usize%self.readers.len()].send(Job{uid,key:key.as_bytes().to_vec(),value:(),reply})
            .await.map_err(|_|io::ErrorKind::BrokenPipe)?;
        wait.await.map_err(io::Error::other)?
    }
    pub async fn set(&self,pool:&PgPool,uid:i64,key:&str,value:&str)->io::Result<bool>{
        let (reply,wait)=oneshot::channel();
        self.writers[uid as usize%self.writers.len()].send(Job{uid,key:key.as_bytes().to_vec(),value:value.as_bytes().to_vec(),reply})
            .await.map_err(|_|io::ErrorKind::BrokenPipe)?;
        if wait.await.map_err(io::Error::other)??{return Ok(true)}
        // New keys require a quota reservation. Busy keys wait only in the
        // originating session, after every other committed batch member can reply.
        let mut delay=Duration::from_millis(10);
        let deadline=tokio::time::Instant::now()+Duration::from_secs(5);
        loop{
            if tokio::time::Instant::now()>=deadline{return Ok(false)}
            let Ok(permit)=tokio::time::timeout_at(deadline,self.fallback.acquire()).await else{return Ok(false)};
            let permit=permit.map_err(io::Error::other)?;
            let Ok(connection)=tokio::time::timeout_at(deadline,pool.acquire()).await else{return Ok(false)};
            let mut connection=connection.map_err(io::Error::other)?;
            let result=sqlx::query_scalar("SELECT of_native_set_preference($1,$2,$3)").bind(uid).bind(key.as_bytes()).bind(value.as_bytes())
                .fetch_one(&mut *connection).await;
            drop(connection);
            drop(permit);
            match result{
                Err(sqlx::Error::Database(e)) if e.code().as_deref()==Some("55P03")=>{
                    tokio::time::sleep_until((tokio::time::Instant::now()+delay).min(deadline)).await;
                    delay=(delay*2).min(Duration::from_millis(160));
                }
                result=>return result.map_err(io::Error::other),
            }
        }
    }
}
fn fail<T,R>(batch:&mut Vec<Job<T,R>>,e:sqlx::Error){
    let error=e.to_string();
    for job in batch.drain(..){let _=job.reply.send(Err(io::Error::other(error.clone())));}
}
async fn read_loop(pool:PgPool,mut queue:mpsc::Receiver<Read>){
    let mut batch=Vec::with_capacity(BATCH);
    while queue.recv_many(&mut batch,BATCH).await!=0{
        let ids:Vec<_>=batch.iter().map(|r|r.uid).collect();
        let keys:Vec<_>=batch.iter_mut().map(|r|std::mem::take(&mut r.key)).collect();
        let result:Result<Vec<Option<Vec<u8>>>,_>=sqlx::query_scalar(
            "SELECT a.value FROM unnest($1::bigint[],$2::bytea[]) WITH ORDINALITY r(uid,key,ord)
             LEFT JOIN of_native_archive a USING(uid,key) ORDER BY ord")
            .bind(ids).bind(keys).fetch_all(&pool).await;
        match result{Ok(rows)=>{for (job,row) in batch.drain(..).zip(rows){let _=job.reply.send(Ok(row));}},Err(e)=>fail(&mut batch,e)}
    }
}
async fn write_loop(pool:PgPool,mut queue:mpsc::Receiver<Write>){
    let mut batch=Vec::with_capacity(BATCH);
    while queue.recv_many(&mut batch,BATCH).await!=0{
        let ids:Vec<_>=batch.iter().map(|r|r.uid).collect();
        let keys:Vec<_>=batch.iter_mut().map(|r|std::mem::take(&mut r.key)).collect();
        let values:Vec<_>=batch.iter_mut().map(|r|std::mem::take(&mut r.value)).collect();
        // A single authenticated role can have only one dispatched operation.
        // SKIP LOCKED keeps an external writer on one key from stalling 63 peers.
        let result:Result<Vec<i64>,_>=sqlx::query_scalar(
            "WITH owned AS MATERIALIZED (
             SELECT a.ctid AS tid,r.value,r.ord FROM unnest($1::bigint[],$2::bytea[],$3::bytea[]) WITH ORDINALITY r(uid,key,value,ord)
             JOIN of_native_archive a USING(uid,key) FOR NO KEY UPDATE OF a SKIP LOCKED)
             UPDATE of_native_archive a SET value=o.value FROM owned o WHERE a.ctid=o.tid RETURNING o.ord")
            .bind(&ids).bind(&keys).bind(&values).fetch_all(&pool).await;
        match result{
            Ok(rows)=>{
                let mut done=[false;BATCH];for pos in rows{done[pos as usize-1]=true;}
                if done[..batch.len()].contains(&false){
                    match insert_missing(&pool,&ids,&keys,&values,&mut done).await{
                        Ok(())=>{},
                        Err(e)=>{
                            let message=e.to_string();
                            for (i,job) in batch.drain(..).enumerate(){
                                let result=if done[i]{Ok(true)}else{Err(io::Error::other(message.clone()))};
                                let _=job.reply.send(result);
                            }
                            continue;
                        }
                    }
                }
                for (i,job) in batch.drain(..).enumerate(){let _=job.reply.send(Ok(done[i]));}
            }
            Err(e)=>fail(&mut batch,e)
        }
    }
}

// Each dispatched player has one outstanding command. Reserve only roles
// with missing keys, in UID order, then recheck the count in a fresh snapshot.
// A role or key held by another transaction stays on its own fallback path.
async fn insert_missing(pool:&PgPool,ids:&[i64],keys:&[Vec<u8>],values:&[Vec<u8>],done:&mut [bool])->Result<(),sqlx::Error>{
    let misses:Vec<i64>=(0..ids.len()).filter(|&i|!done[i]).map(|i|i as i64+1).collect();
    let mut tx=pool.begin().await?;
    let held:Vec<i64>=sqlx::query_scalar(
        "SELECT r.ord FROM unnest($1::bigint[], $2::bytea[]) WITH ORDINALITY r(uid,key,ord)
         JOIN of_native_players p USING(uid)
         WHERE r.ord=ANY($3) AND NOT EXISTS(SELECT FROM of_native_archive a WHERE a.uid=r.uid AND a.key=r.key)
         ORDER BY r.uid FOR NO KEY UPDATE OF p SKIP LOCKED")
        .bind(ids).bind(keys).bind(&misses).fetch_all(&mut *tx).await?;
    if !held.is_empty(){
        let added:Vec<i64>=sqlx::query_scalar(
            "WITH input AS MATERIALIZED (
                SELECT * FROM unnest($1::bigint[],$2::bytea[],$3::bytea[]) WITH ORDINALITY r(uid,key,value,ord)
                WHERE r.ord=ANY($4)), made AS (
             INSERT INTO of_native_archive(uid,key,value) SELECT uid,key,value FROM input i
             WHERE (SELECT count(*) FROM of_native_archive a WHERE a.uid=i.uid)<1024
             ON CONFLICT DO NOTHING RETURNING uid,key)
             SELECT i.ord FROM made JOIN input i USING(uid,key)")
            .bind(ids).bind(keys).bind(values).bind(held).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        for ord in added{done[ord as usize-1]=true;}
    }else{tx.rollback().await?;}
    Ok(())
}
