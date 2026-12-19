//! Shared primitives for native gameplay operations within a caller-owned PG transaction.
pub(crate) use super::settle::Trade;
use super::Tx;
use crate::{proto as pb, wire::Packet};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(crate) async fn pay(
    tx: &mut Tx<'_>,
    uid: i64,
    costs: &BTreeMap<u32, i64>,
) -> Result<Result<pb::PackNotice, i32>, sqlx::Error> {
    let keys: Vec<_> = costs.keys().copied().map(i64::from).collect();
    let mut inventory = Trade::load(tx, uid, &keys).await?;
    for (&item, &quantity) in costs {
        if quantity < 0 {
            return Ok(Err(3));
        }
        if inventory.balance(item) < quantity {
            return Ok(Err(if item == 11 { 827 } else { 13 }));
        }
        if quantity > 0 {
            if let Err(status) = inventory.change(item, -quantity) {
                return Ok(Err(status));
            }
        }
    }
    inventory.save(tx, uid).await.map(Ok)
}

pub(crate) struct Receipt {
    uid: i64,
    session: i64,
    msg: i32,
    packet: i64,
    digest: Vec<u8>,
}
impl Receipt {
    pub fn new(uid: i64, session: i64, packet: &Packet) -> Self {
        Self {
            uid,
            session,
            msg: packet.msg_id as i32,
            packet: i64::from(packet.packet_id),
            digest: Sha256::digest(&packet.body).to_vec(),
        }
    }
    pub(crate) fn scoped(uid:i64,session:i64,p:&Packet,scope:&[u32])->Self{
        let mut r=Self::new(uid,session,p);let mut digest=Sha256::new();
        digest.update(b"field-scope/v1");for id in scope{digest.update(id.to_be_bytes());}
        digest.update(&r.digest);r.digest=digest.finalize().to_vec();r
    }
    pub async fn prior(&self, tx: &mut Tx<'_>) -> Result<Option<Vec<u8>>, sqlx::Error> {
        if self.packet == 0 {
            return Ok(None);
        }
        sqlx::query_scalar("SELECT result FROM of_native_mutation_receipts WHERE (uid,session,msg,packet,digest)=($1,$2,$3,$4,$5)")
            .bind(self.uid).bind(self.session).bind(self.msg).bind(self.packet).bind(&self.digest).fetch_optional(&mut **tx).await
    }
    pub async fn save(&self, tx: &mut Tx<'_>, response: &[u8]) -> Result<(), sqlx::Error> {
        if self.packet == 0 {
            return Ok(());
        }
        sqlx::query("INSERT INTO of_native_mutation_receipts(uid,session,msg,packet,digest,result) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(self.uid).bind(self.session).bind(self.msg).bind(self.packet).bind(&self.digest).bind(response).execute(&mut **tx).await?;
        Ok(())
    }
}

/// Logical sessions queued by a committed takeover are unreachable by a valid
/// credential. Drain them off the player's request path in bounded transactions.
pub(crate) async fn prune(pool:&sqlx::PgPool)->Result<(),sqlx::Error>{
    sqlx::query("WITH sessions AS MATERIALIZED (
        SELECT uid,session FROM of_native_retired_mutations ORDER BY uid,session LIMIT 16 FOR UPDATE SKIP LOCKED
    ), batch AS MATERIALIZED (
        SELECT s.uid,s.session,r.tid FROM sessions s CROSS JOIN LATERAL
        (SELECT ctid AS tid FROM of_native_mutation_receipts WHERE uid=s.uid AND session=s.session LIMIT 256) r
    ), removed AS (DELETE FROM of_native_mutation_receipts r USING batch b WHERE r.ctid=b.tid)
    DELETE FROM of_native_retired_mutations q USING sessions s WHERE q.uid=s.uid AND q.session=s.session
    AND (SELECT count(*) FROM batch b WHERE b.uid=s.uid AND b.session=s.session)<256")
        .execute(pool).await?;
    Ok(())
}
