//! The legacy economy stores local SQLite role IDs. The wire identity used by
//! PostgreSQL can be allocated in an entirely different order.
use anyhow::{Context, Result};
use serde_json::{json, Value};
use sqlx::{Postgres, Transaction};
use std::collections::HashMap;

type Tx<'a> = Transaction<'a, Postgres>;

pub(super) struct Restore {
    identities: HashMap<i64, i64>,
    staged: bool,
}

impl Restore {
    pub(super) async fn prepare(tx: &mut Tx<'_>, source: &str) -> Result<Option<Self>> {
        sqlx::query("ALTER TABLE of_native_imports ADD COLUMN IF NOT EXISTS wish_refs_mapped boolean NOT NULL DEFAULT false")
            .execute(&mut **tx).await?;
        let mapped: Option<bool> =
            sqlx::query_scalar("SELECT wish_refs_mapped FROM of_native_imports WHERE source=$1")
                .bind(source)
                .fetch_optional(&mut **tx)
                .await?;
        Ok((mapped != Some(true)).then(|| Self {
            identities: HashMap::new(),
            staged: false,
        }))
    }

    pub(super) async fn stage(
        &mut self,
        tx: &mut Tx<'_>,
        local: i64,
        uid: i64,
        economy: &mut Value,
    ) -> Result<()> {
        self.identities.insert(local, uid);
        let Some(fields) = economy.as_object_mut() else {
            return Ok(());
        };
        let friends = fields.remove("friend_since").unwrap_or_default();
        let orders = fields.remove("wish_orders").unwrap_or_default();
        if [&friends, &orders]
            .iter()
            .all(|v| v.as_array().is_none_or(Vec::is_empty))
        {
            return Ok(());
        }
        if !self.staged {
            sqlx::query("CREATE TEMP TABLE of_wish_ref_stage(owner bigint PRIMARY KEY, payload jsonb NOT NULL) ON COMMIT DROP")
                .execute(&mut **tx).await?;
            self.staged = true;
        }
        sqlx::query("INSERT INTO of_wish_ref_stage VALUES($1,$2)")
            .bind(uid)
            .bind(json!({"friend_since": friends, "wish_orders": orders}))
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    pub(super) async fn finish(self, tx: &mut Tx<'_>, replay: bool) -> Result<()> {
        if !self.staged {
            return Ok(());
        }
        if replay {
            sqlx::query("CREATE TEMP TABLE of_wish_edge_repair(owner bigint, raw bigint, peer bigint, since bigint, PRIMARY KEY(owner,raw)) ON COMMIT DROP")
                .execute(&mut **tx).await?;
        }
        let mut last = 0;
        loop {
            let rows: Vec<(i64, Value)> = sqlx::query_as(
                "SELECT owner,payload FROM of_wish_ref_stage WHERE owner>$1 ORDER BY owner LIMIT 8",
            )
            .bind(last)
            .fetch_all(&mut **tx)
            .await?;
            if rows.is_empty() {
                break;
            }
            for (owner, mut records) in rows {
                for edge in records["friend_since"].as_array_mut().into_iter().flatten() {
                    let raw = edge[0]
                        .as_i64()
                        .context("invalid archived friendship endpoint")?;
                    let other = *self
                        .identities
                        .get(&raw)
                        .context("archived friendship endpoint missing from roles")?;
                    edge[0] = Value::from(other);
                    if replay && raw != other {
                        // Only move an old receipt's unchanged observation. A player may
                        // have removed or renewed the friendship after the original import.
                        sqlx::query("INSERT INTO of_wish_edge_repair
                            SELECT a,b,$4,since FROM of_native_friend_since WHERE a=$1 AND b=$2 AND since=$3")
                            .bind(owner).bind(raw).bind(edge[1].as_i64().context("invalid friendship start")?).bind(other)
                            .execute(&mut **tx).await?;
                    }
                }
                for order in records["wish_orders"].as_array_mut().into_iter().flatten() {
                    let number =
                        |idx: usize| order[idx].as_i64().context("invalid archived gift order");
                    let raw = number(0)?;
                    let giver = *self
                        .identities
                        .get(&raw)
                        .context("archived wish giver missing from roles")?;
                    if replay && giver != raw {
                        sqlx::query("UPDATE of_native_wish_orders SET giver=$6 WHERE recipient=$1 AND shop=$2 AND grid=$3 AND created=$4 AND giver=$5
                            AND EXISTS(SELECT FROM of_native_players WHERE uid=$6)")
                            .bind(owner).bind(number(1)?).bind(number(2)?).bind(number(4)?).bind(raw).bind(giver)
                            .execute(&mut **tx).await?;
                    }
                    order[0] = Value::from(giver);
                }
                if !replay {
                    crate::economy::wishes::history(tx, owner, &records).await?;
                }
                last = owner;
            }
        }
        if replay {
            // Collect all original matches before moving any row. Alias chains can
            // place the destination of one old edge on top of another old edge.
            sqlx::query("DELETE FROM of_native_friend_since f USING of_wish_edge_repair r WHERE f.a=r.owner AND f.b=r.raw AND f.since=r.since")
                .execute(&mut **tx).await?;
            sqlx::query("INSERT INTO of_native_friend_since SELECT least(owner,peer),greatest(owner,peer),since
                FROM of_wish_edge_repair JOIN of_native_players p ON p.uid=peer ON CONFLICT DO NOTHING")
                .execute(&mut **tx).await?;
        }
        Ok(())
    }
}
