use super::{Error, Store};
use sha2::{Digest, Sha256};
use std::path::Path;
use tokio::io::AsyncReadExt;

impl Store {
    /// Worker for import_snapshot.py; load its fully checked TSV files into temporary
    /// tables before locking the destination. The entire bootstrap commits together.
    pub async fn snapshot(
        &self,
        folder: &Path,
        identity: &str,
        game: &str,
        projection: &str,
        verify: bool,
    ) -> Result<&'static str, Error> {
        for hash in [identity, game, projection] {
            if hash.len() != 64
                || !hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(Error::Snapshot("invalid SHA-256"));
            }
        }
        let mut tx = self.pool.begin().await?;
        if verify {
            // Compare one committed snapshot while gameplay continues writing.
            sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
                .execute(&mut *tx)
                .await?;
        }
        sqlx::raw_sql("CREATE TEMP TABLE src_role(uid bigint PRIMARY KEY CHECK (uid BETWEEN 1 AND 4294967294),
                player_id bigint UNIQUE NOT NULL CHECK(player_id BETWEEN 1 AND 4294967294),
                wire_uid bigint UNIQUE NOT NULL CHECK(wire_uid BETWEEN 1 AND 4294967294)) ON COMMIT DROP;
            CREATE TEMP TABLE src_stack(uid bigint REFERENCES src_role, item_id bigint CHECK(item_id BETWEEN 1 AND 4294967295),
                quantity bigint NOT NULL CHECK(quantity>=0), source_hex text NOT NULL, PRIMARY KEY(uid,item_id)) ON COMMIT DROP")
            .execute(&mut *tx).await?;
        let mut hash = Sha256::new();
        let mut buf = vec![0; 65536];
        for (file, stmt) in [
            ("roles.tsv", "COPY pg_temp.src_role FROM STDIN"),
            ("stacks.tsv", "COPY pg_temp.src_stack FROM STDIN"),
        ] {
            let mut input = tokio::fs::File::open(folder.join(file)).await?;
            let mut copy = tx.copy_in_raw(stmt).await?;
            hash.update(file.as_bytes());
            loop {
                let count = input.read(&mut buf).await?;
                if count == 0 {
                    break;
                }
                hash.update(&buf[..count]);
                copy.send(&buf[..count]).await?;
            }
            copy.finish().await?;
        }
        if format!("{:x}", hash.finalize()) != projection {
            return Err(Error::Snapshot("projection digest mismatch"));
        }
        // A writer either commits before the empty-target check or after bootstrap.
        if !verify {
            sqlx::query("LOCK TABLE ofsf_assets.player,ofsf_assets.stack,ofsf_assets.operation,ofsf_assets.campaign,
                            ofsf_assets.legacy_snapshot,ofsf_assets.legacy_uid,ofsf_assets.legacy_stack IN SHARE ROW EXCLUSIVE MODE")
            .execute(&mut *tx).await?;
        }
        let previous:Option<(String,String,String)>=sqlx::query_as(
            "SELECT identity_hash,game_hash,projection_hash FROM ofsf_assets.legacy_snapshot WHERE id=1")
            .fetch_optional(&mut *tx).await?;
        let outcome = match previous {
            Some((a, b, c)) if a != identity || b != game || c != projection => {
                return Err(Error::Snapshot(
                    "another snapshot already owns this projection",
                ))
            }
            Some(_) if !verify => "already_imported",
            Some(_) => {
                let matches:bool=sqlx::query_scalar("SELECT
                    NOT EXISTS (SELECT 1 FROM pg_temp.src_role s FULL JOIN ofsf_assets.legacy_uid u USING(uid)
                                WHERE s.player_id IS DISTINCT FROM u.player_id OR s.wire_uid IS DISTINCT FROM u.wire_uid)
                    AND NOT EXISTS (SELECT 1 FROM pg_temp.src_role s FULL JOIN ofsf_assets.player p USING(uid)
                                WHERE s.uid IS NULL OR p.uid IS NULL)
                    AND NOT EXISTS (SELECT 1 FROM pg_temp.src_stack s FULL JOIN ofsf_assets.legacy_stack t USING(uid,item_id)
                                WHERE decode(s.source_hex,'hex') IS DISTINCT FROM t.source_item)
                    AND NOT EXISTS (SELECT 1 FROM pg_temp.src_stack s FULL JOIN ofsf_assets.stack t USING(uid,item_id)
                                WHERE s.quantity IS DISTINCT FROM t.quantity)")
                    .fetch_one(&mut *tx).await?;
                if !matches {
                    return Err(Error::Snapshot(
                        "current destination differs from the opening balances or player mapping",
                    ));
                }
                "verified"
            }
            None if verify => return Err(Error::Snapshot("no imported snapshot")),
            None => {
                let empty: bool = sqlx::query_scalar(
                    "SELECT NOT EXISTS(SELECT 1 FROM ofsf_assets.player)
                    AND NOT EXISTS(SELECT 1 FROM ofsf_assets.campaign)",
                )
                .fetch_one(&mut *tx)
                .await?;
                if !empty {
                    return Err(Error::Snapshot("bootstrap requires an empty asset domain"));
                }
                sqlx::raw_sql("INSERT INTO ofsf_assets.player(uid) SELECT uid FROM pg_temp.src_role;
                    INSERT INTO ofsf_assets.legacy_uid(uid,player_id,wire_uid) SELECT uid,player_id,wire_uid FROM pg_temp.src_role;
                    INSERT INTO ofsf_assets.stack(uid,item_id,quantity) SELECT uid,item_id,quantity FROM pg_temp.src_stack;
                    INSERT INTO ofsf_assets.legacy_stack(uid,item_id,source_item) SELECT uid,item_id,decode(source_hex,'hex') FROM pg_temp.src_stack")
                    .execute(&mut *tx).await?;
                sqlx::query("INSERT INTO ofsf_assets.legacy_snapshot(id,identity_hash,game_hash,projection_hash) VALUES(1,$1,$2,$3)")
                    .bind(identity).bind(game).bind(projection).execute(&mut *tx).await?;
                "imported"
            }
        };
        tx.commit().await?;
        Ok(outcome)
    }
}
